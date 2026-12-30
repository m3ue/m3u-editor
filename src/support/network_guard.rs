//! The editor's `PrivateNetworkGuard`: outbound requests to operator-controlled URLs may only
//! reach public http(s) destinations, and each redirect hop is held to the same rule.

use std::net::{IpAddr, Ipv4Addr};

use futures_util::StreamExt;
use laravel::http::client;
use laravel::http::client::reqwest::Url;
use laravel::time::ToSpan;

/// `PrivateNetworkGuard::ipIsPrivate()`: what PHP's `FILTER_FLAG_NO_PRIV_RANGE |
/// FILTER_FLAG_NO_RES_RANGE` rejects, plus the multicast blocks. CGNAT (100.64.0.0/10) stays
/// public, as in the editor.
pub fn ip_is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [first, second, ..] = ip.octets();
            first == 0
                || first == 10
                || first == 127
                || (first == 169 && second == 254)
                || (first == 172 && (16..=31).contains(&second))
                || (first == 192 && second == 168)
                // Multicast 224.0.0.0/4 and the reserved 240.0.0.0/4 (broadcast included)
                || first >= 224
        }
        IpAddr::V6(ip) => {
            let segments = ip.segments();
            ip.is_unspecified()
                || ip.is_loopback()
                // IPv4-mapped ::ffff:0:0/96
                || segments[..6] == [0, 0, 0, 0, 0, 0xffff]
                // Unique local fc00::/7, link-local fe80::/10, multicast ff00::/8
                || (segments[0] & 0xfe00) == 0xfc00
                || (segments[0] & 0xffc0) == 0xfe80
                || (segments[0] & 0xff00) == 0xff00
                // NAT64 64:ff9b::/96, which its gateway passes on to the IPv4 address it ends in
                || (segments[..6] == [0x64, 0xff9b, 0, 0, 0, 0]
                    && ip_is_private(Ipv4Addr::from_bits(ip.to_bits() as u32).into()))
        }
    }
}

/// `PrivateNetworkGuard::assertUrlSafe()`: the address the URL's host resolves to (the IP
/// itself for a literal one), or an error message that never names that address. `exempt` lists addresses treated
/// as public anyway (a test's local server; the app never sends any).
pub async fn assert_url_safe(url: &str, exempt: &[IpAddr]) -> Result<IpAddr, String> {
    match verdict(url, exempt).await {
        Verdict::Public(ip) => Ok(ip),
        Verdict::Unresolved(message) | Verdict::Refused(message) => Err(message),
    }
}

/// What the guard makes of a URL.
enum Verdict {
    /// A public address, the one its host resolves to.
    Public(IpAddr),
    /// A host that doesn't resolve, which reaches nothing.
    Unresolved(String),
    /// A private or reserved address, or a URL that isn't http(s).
    Refused(String),
}

async fn verdict(url: &str, exempt: &[IpAddr]) -> Verdict {
    let parsed = Url::parse(url).ok();
    let host = parsed.as_ref().and_then(Url::host_str).filter(|host| !host.is_empty());
    let (Some(parsed), Some(host)) = (parsed.as_ref(), host) else {
        return Verdict::Refused(format!("URL is missing scheme or host: {url}"));
    };

    let scheme = parsed.scheme().to_lowercase();
    if scheme != "http" && scheme != "https" {
        return Verdict::Refused(format!("URL scheme '{scheme}' is not allowed (only http and https)."));
    }

    let private = |ip: IpAddr| ip_is_private(ip) && !exempt.contains(&ip);
    let bare_host = host.trim_matches(|character| character == '[' || character == ']');
    if let Ok(ip) = bare_host.parse::<IpAddr>() {
        if private(ip) {
            return Verdict::Refused(format!("URL host {host} resolves to a private/reserved IP."));
        }
        return Verdict::Public(ip);
    }

    // gethostbyname(): the first IPv4 address, else (which PHP doesn't do) the first IPv6 one, so
    // an IPv6-only host is reached, and held to the guard, too
    let addresses: Vec<IpAddr> = tokio::net::lookup_host((bare_host, 0))
        .await
        .map(|addresses| addresses.map(|address| address.ip()).collect())
        .unwrap_or_default();
    let ip = addresses
        .iter()
        .find(|ip| ip.is_ipv4())
        .or_else(|| addresses.first())
        .copied();
    let Some(ip) = ip else {
        return Verdict::Unresolved(format!("Could not resolve URL host: {host}"));
    };
    if private(ip) {
        // Without the address: a source's owner or a stream check's caller can read this
        return Verdict::Refused(format!("URL host {host} resolves to a private/reserved IP."));
    }

    Verdict::Public(ip)
}

/// A file [`get`] read whole.
pub struct Fetched {
    pub content_type: Option<String>,
    pub bytes: Vec<u8>,
}

/// `PrivateNetworkGuard::get($url, fn () => Http::timeout(10))`: a file within ten seconds, each
/// hop checked as [`stream`] does, with the given user agent (the logo proxy's) or the client's
/// own. `None` when a hop is refused or fails, the answer isn't a success, or the file is over
/// `max_bytes`: anyone can name the URL the logo proxy fetches, so a larger one is never held.
pub async fn get(url: &str, user_agent: Option<&str>, max_bytes: usize) -> Option<Fetched> {
    let headers = user_agent.map(|user_agent| ("User-Agent", user_agent));
    let read = async {
        let Stream::Response(response) = stream(url, headers.as_slice(), false).await else {
            return None;
        };
        if !response.successful() {
            return None;
        }
        let content_type = response.header("Content-Type").map(str::to_owned);
        let mut bytes = Vec::new();
        let mut chunks = response.chunks();
        while let Some(chunk) = chunks.next().await {
            bytes.extend_from_slice(&chunk.ok()?);
            if bytes.len() > max_bytes {
                return None;
            }
        }
        Some(Fetched { content_type, bytes })
    };
    laravel::task::timeout(10.seconds(), read).await.ok().flatten()
}

/// How a guarded streamed GET ended.
pub enum Stream {
    /// The final response, its body not read yet.
    Response(Box<client::StreamedResponse>),
    /// A hop the guard refused, with its message.
    Refused(String),
    /// The request failed without a response, or redirected too often.
    Failed,
}

/// A streamed GET for a media relay, held to the guard (each hop checked and pinned to the
/// address that passed) unless `reach_private`, with `headers` on every hop and no timeout on
/// the body.
pub async fn stream(url: &str, headers: &[(&str, &str)], reach_private: bool) -> Stream {
    let mut current = url.to_owned();
    for _ in 0..=5 {
        let Ok(parsed) = Url::parse(&current) else {
            return Stream::Refused(format!("URL is missing scheme or host: {current}"));
        };
        let pinned = if reach_private {
            None
        } else {
            match assert_url_safe(&current, &[]).await {
                Ok(ip) => Some(std::net::SocketAddr::new(
                    ip,
                    parsed.port_or_known_default().unwrap_or(80),
                )),
                Err(message) => return Stream::Refused(message),
            }
        };
        let host = parsed
            .host_str()
            .unwrap_or_default()
            .trim_matches(['[', ']'])
            .to_owned();
        let mut request = client::get(current.clone());
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let response = request
            .configure_transport(move |transport| {
                let transport = transport.redirect(client::reqwest::redirect::Policy::none());
                match pinned {
                    Some(pinned) => transport.resolve(&host, pinned),
                    None => transport,
                }
            })
            .stream()
            .await;
        let Ok(response) = response else {
            return Stream::Failed;
        };
        match response.header("Location").map(str::to_owned) {
            Some(location) if response.redirect() && !location.is_empty() => {
                let Ok(next) = parsed.join(&location) else {
                    return Stream::Failed;
                };
                current = next.to_string();
            }
            _ => return Stream::Response(Box::new(response)),
        }
    }
    Stream::Failed
}

/// Whether stream checks on an owner's channels (availability, stability, probes, scrubbers)
/// and the AIOStreams relay of an owner's resolved URLs may reach private and reserved
/// addresses: where the owner's servers may ([`servers_reach_private`]), as tuners and addons on
/// the local network need, or with `ALLOW_PRIVATE_STREAM_CHECKS` on. Otherwise a check is an
/// oracle for the server's own network (GHSA-6r5g-cm2r-vp39) and the relay reads it back
/// (GHSA-mgc8-w788-hqxf).
pub async fn stream_checks_reach_private(owner: Option<i64>) -> bool {
    crate::config::editor().private_stream_checks_allowed() || servers_reach_private(owner).await
}

/// The origins an owner's streams may reach on private addresses, all others being refused: the
/// editor's own, which serve its recordings and media. `None` is no limit, for an owner whose
/// stream checks or sources may reach private addresses, as a tuner's playlist lists its streams
/// on the local network. The proxy takes the same list, to hold each redirect to.
pub async fn stream_origins(owner: Option<i64>) -> Option<Vec<String>> {
    if private_sources_allowed().await || stream_checks_reach_private(owner).await {
        return None;
    }
    Some(own_origins().await)
}

/// Where the editor itself answers: `APP_URL`, the Proxy URL Override its network channels and
/// tuners are written with, and `DVR_STREAM_BASE_URL`.
async fn own_origins() -> Vec<String> {
    let settings = crate::support::settings::GeneralSettings::load()
        .await
        .unwrap_or_default();
    let recordings = crate::config::editor()
        .dvr_stream_base_url
        .filter(|base| !base.is_empty());
    let mut origins = vec![crate::support::url::console_root()];
    origins.extend(crate::playlist::output::m3u::url_override(&settings));
    origins.extend(recordings);
    origins
}

/// Whether two URLs share a scheme, host and port.
pub fn same_origin(one: &str, other: &str) -> bool {
    Url::parse(other).is_ok_and(|other| is_origin_of(&[one.to_owned()], &other))
}

fn is_origin_of(origins: &[String], url: &Url) -> bool {
    origins
        .iter()
        .filter_map(|origin| Url::parse(origin).ok())
        .any(|origin| origin.origin() == url.origin())
}

/// A URL about to be streamed, held to its owner's [`stream_origins`]: the refusal, or `Ok`.
pub async fn check_stream_source(url: &str, origins: Option<&[String]>) -> Result<(), String> {
    let Some(origins) = origins else {
        return Ok(());
    };
    if let Ok(parsed) = Url::parse(url)
        && is_origin_of(origins, &parsed)
    {
        return Ok(());
    }
    check_server_url(url, false).await
}

/// Whether every user's sources may be on private addresses: `ALLOW_PRIVATE_SOURCE_URLS`, or the
/// setting an admin turns on (Settings > General) when that's unset.
pub async fn private_sources_allowed() -> bool {
    match crate::config::editor().private_source_urls_allowed() {
        Some(allowed) => allowed,
        None => crate::support::settings::GeneralSettings::load()
            .await
            .is_ok_and(|settings| settings.bool("allow_private_sources", false)),
    }
}

/// Whether an owner's EPG and playlist sources, and their Xtream accounts, may be on private and
/// reserved addresses: an admin's may, as Threadfin and tuners on the local network need, and other users'
/// only with [`private_sources_allowed`]. Otherwise an import reads the server's own network
/// back to its owner (GHSA-qx63-c4gw-jr24).
pub async fn sources_reach_private(owner: i64) -> laravel::Result<bool> {
    if private_sources_allowed().await {
        return Ok(true);
    }
    let is_admin: Option<bool> = laravel::db::table("users")
        .filter(laravel::db::col("id").eq(owner))
        .value("is_admin")
        .await?;
    Ok(is_admin.unwrap_or(false))
}

/// Whether an owner's servers (Emby, Jellyfin, Plex, WebDAV, AIOStreams, Radarr and Sonarr) may be on
/// private and reserved addresses: an admin's may, and other users' only once an admin allows it
/// (Settings > General). Otherwise one reads the server's own network back to its owner.
pub async fn servers_reach_private(owner: Option<i64>) -> bool {
    let is_admin = match owner {
        Some(owner) => laravel::db::table("users")
            .filter(laravel::db::col("id").eq(owner))
            .value::<bool>("is_admin")
            .await
            .ok()
            .flatten()
            .unwrap_or(false),
        None => false,
    };
    is_admin
        || crate::support::settings::GeneralSettings::load()
            .await
            .is_ok_and(|settings| settings.bool("allow_private_addresses", false))
}

/// A server's URL: the refusal its owner reads when it must stay public and doesn't. A
/// host that doesn't resolve isn't refused, so the request itself reports it.
pub async fn check_server_url(url: &str, reach_private: bool) -> Result<(), String> {
    if reach_private {
        return Ok(());
    }
    match verdict(url, &[]).await {
        Verdict::Public(_) | Verdict::Unresolved(_) => Ok(()),
        Verdict::Refused(message) => {
            tracing::warn!("Private URL refused: {message}");
            Err(laravel::lang::get!(
                "Only admins can use private addresses. An admin can allow them for everyone in Settings > General."
            ))
        }
    }
}

/// A request to an owner's server, held to [`check_server_url`] and [`public_only`].
/// One that is refused fails unsent. Guard a request before configuring its redirects.
pub async fn server_request(request: client::PendingRequest, owner: Option<i64>) -> client::PendingRequest {
    if servers_reach_private(owner).await {
        return request;
    }
    // A URL that isn't valid fails on its own
    let Ok(url) = request.url() else {
        return request;
    };
    match check_server_url(url.as_str(), false).await {
        Ok(()) => public_only(request),
        Err(message) => request.query(Refusal(message)),
    }
}

/// [`server_request`] for a tuner a Plex server's owner registered: usually this editor's own, so
/// one on the editor's address is reached too. It isn't followed from there, as a stream's link
/// redirects wherever its channel points.
pub async fn tuner_request(request: client::PendingRequest, owner: Option<i64>) -> client::PendingRequest {
    if let Ok(url) = request.url()
        && !servers_reach_private(owner).await
        && is_origin_of(&own_origins().await, &url)
    {
        return request.configure_transport(|transport| transport.redirect(client::reqwest::redirect::Policy::none()));
    }
    server_request(request, owner).await
}

/// A query that can't be encoded: the client's only way to fail a request without sending it.
struct Refusal(String);

impl serde::Serialize for Refusal {
    fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
        Err(serde::ser::Error::custom(&self.0))
    }
}

/// Keeps a request to public addresses as it connects, whatever its host resolves to by then and
/// wherever it redirects. The first URL's own literal address is the caller's to check, as no
/// resolver sees it.
pub fn public_only(request: client::PendingRequest) -> client::PendingRequest {
    use client::reqwest::redirect::Policy;

    request.configure_transport(|transport| {
        transport
            .dns_resolver(std::sync::Arc::new(PublicResolver))
            .redirect(Policy::custom(|attempt| {
                let literal = attempt
                    .url()
                    .host_str()
                    .and_then(|host| host.trim_matches(['[', ']']).parse::<IpAddr>().ok());
                if literal.is_some_and(ip_is_private) {
                    return attempt.error("redirected to a private/reserved IP");
                }
                if attempt.previous().len() > 5 {
                    return attempt.error("too many redirects");
                }
                attempt.follow()
            }))
    })
}

/// Resolves a host to its public addresses alone.
struct PublicResolver;

impl client::reqwest::dns::Resolve for PublicResolver {
    fn resolve(&self, name: client::reqwest::dns::Name) -> client::reqwest::dns::Resolving {
        Box::pin(async move {
            let addresses: Vec<std::net::SocketAddr> = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|address| !ip_is_private(address.ip()))
                .collect();
            if addresses.is_empty() {
                return Err("the host has no public address".into());
            }
            Ok(Box::new(addresses.into_iter()) as client::reqwest::dns::Addrs)
        })
    }
}

/// Why a source's hop has no address to pin.
pub struct Unpinned {
    pub message: String,
    /// The guard refused it, so trying again can't help. Otherwise its host didn't resolve.
    pub refused: bool,
}

/// A source request's hop held to the guard: the host, and the address that passed to pin it to.
pub async fn pin_source(url: &str) -> Result<(String, std::net::SocketAddr), Unpinned> {
    let ip = match verdict(url, &[]).await {
        Verdict::Public(ip) => ip,
        Verdict::Unresolved(message) => {
            return Err(Unpinned {
                message,
                refused: false,
            });
        }
        Verdict::Refused(message) => {
            return Err(Unpinned {
                message: format!(
                    "{message} Only an admin's sources may use private addresses, unless an admin allows them for everyone in Settings > General."
                ),
                refused: true,
            });
        }
    };
    let parsed = Url::parse(url).map_err(|error| Unpinned {
        message: error.to_string(),
        refused: true,
    })?;
    let host = parsed
        .host_str()
        .unwrap_or_default()
        .trim_matches(['[', ']'])
        .to_owned();
    let port = parsed.port_or_known_default().unwrap_or(80);
    Ok((host, std::net::SocketAddr::new(ip, port)))
}

/// A stream check's URL: the guard's refusal when the check must stay public and the URL
/// doesn't. A host that doesn't resolve isn't refused, so the check finds the stream dead.
/// ffprobe opens the URL itself, held to the same rule by [`super::ffprobe`].
pub async fn check_stream_url(url: &str, reach_private: bool) -> Result<(), String> {
    if reach_private {
        return Ok(());
    }
    match verdict(url, &[]).await {
        Verdict::Refused(message) => Err(message),
        Verdict::Public(_) | Verdict::Unresolved(_) => Ok(()),
    }
}

/// [`check_stream_url`] for a check on one owner's channel: whether it may reach private
/// addresses, or the refusal.
pub async fn check_owned_stream_url(url: &str, owner: Option<i64>) -> Result<bool, String> {
    let reach_private = stream_checks_reach_private(owner).await;
    check_stream_url(url, reach_private).await?;
    Ok(reach_private)
}

/// How a guarded stream check's HEAD request ended.
pub enum Head {
    /// The final response's status.
    Status(u16),
    /// More redirects than allowed: the last redirect's status.
    TooManyRedirects(u16),
    /// A hop the guard refused, with its message.
    Refused(String),
    /// The request failed without a response.
    Failed(client::Error),
}

/// A stream check's HEAD request held to the guard: each hop checked and pinned to the address
/// that passed, following at most `max_redirects`.
pub async fn head(url: &str, user_agent: &str, timeout: laravel::time::Span, max_redirects: usize) -> Head {
    let mut current = url.to_owned();
    let mut redirects = 0;
    loop {
        let ip = match assert_url_safe(&current, &[]).await {
            Ok(ip) => ip,
            Err(message) => return Head::Refused(message),
        };
        let Ok(parsed) = Url::parse(&current) else {
            return Head::Refused(format!("URL is missing scheme or host: {current}"));
        };
        let host = parsed
            .host_str()
            .unwrap_or_default()
            .trim_matches(['[', ']'])
            .to_owned();
        let pinned = std::net::SocketAddr::new(ip, parsed.port_or_known_default().unwrap_or(80));
        let response = client::head(current.clone())
            .header("User-Agent", user_agent)
            .timeout(timeout)
            .configure_transport(move |transport| {
                transport
                    .redirect(client::reqwest::redirect::Policy::none())
                    .resolve(&host, pinned)
            })
            .send()
            .await;
        let response = match response {
            Ok(response) => response,
            Err(error) => return Head::Failed(error),
        };
        let status = response.status().as_u16();
        let location = response
            .header("Location")
            .filter(|location| response.redirect() && !location.is_empty());
        let Some(location) = location else {
            return Head::Status(status);
        };
        if redirects == max_redirects {
            return Head::TooManyRedirects(status);
        }
        let Ok(next) = parsed.join(location) else {
            return Head::Status(status);
        };
        redirects += 1;
        current = next.to_string();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `PrivateNetworkGuard::ipIsPrivate()`'s answers on PHP 8.4.
    const PHP_VERDICTS: &[(&str, bool)] = &[
        ("0.0.0.0", true),
        ("0.1.2.3", true),
        ("1.1.1.1", false),
        ("8.8.8.8", false),
        ("9.255.255.255", false),
        ("10.0.0.1", true),
        ("10.255.255.255", true),
        ("11.0.0.1", false),
        ("100.64.0.1", false),
        ("100.127.255.255", false),
        ("126.255.255.255", false),
        ("127.0.0.1", true),
        ("127.255.255.255", true),
        ("169.254.169.254", true),
        ("169.253.1.1", false),
        ("172.15.255.255", false),
        ("172.16.0.1", true),
        ("172.31.255.255", true),
        ("172.32.0.1", false),
        ("192.0.0.1", false),
        ("192.0.2.1", false),
        ("192.88.99.1", false),
        ("192.167.255.255", false),
        ("192.168.0.1", true),
        ("192.169.0.1", false),
        ("198.18.0.1", false),
        ("198.51.100.1", false),
        ("203.0.113.1", false),
        ("223.255.255.255", false),
        ("224.0.0.1", true),
        ("239.255.255.255", true),
        ("240.0.0.1", true),
        ("255.255.255.255", true),
        ("::", true),
        ("::1", true),
        ("::ffff:127.0.0.1", true),
        ("::ffff:8.8.8.8", true),
        ("64:ff9b::808:808", false),
        ("100::1", false),
        ("2001::1", false),
        ("2001:db8::1", false),
        ("2001:10::1", false),
        ("2002::1", false),
        ("2606:4700:4700::1111", false),
        ("fc00::1", true),
        ("fd12:3456::1", true),
        ("fe80::1", true),
        ("febf::1", true),
        ("fec0::1", false),
        ("ff02::1", true),
        ("2001:4860:4860::8888", false),
    ];

    #[test]
    fn classifies_addresses_like_php() {
        for (ip, private) in PHP_VERDICTS {
            assert_eq!(ip_is_private(ip.parse().unwrap()), *private, "{ip}");
        }
    }

    /// Not one of PHP's: a NAT64 gateway passes these on to the IPv4 address they end in.
    #[test]
    fn a_nat64_address_is_as_private_as_the_ipv4_one_in_it() {
        for (ip, private) in [
            ("64:ff9b::127.0.0.1", true),
            ("64:ff9b::192.168.1.10", true),
            ("64:ff9b::a9fe:a9fe", true),
            ("64:ff9b::8.8.8.8", false),
            ("64:ff9b:1::7f00:1", false),
        ] {
            assert_eq!(ip_is_private(ip.parse().unwrap()), private, "{ip}");
        }
    }

    #[tokio::test]
    async fn rejects_like_the_editor() {
        async fn rejected(url: &str) -> String {
            assert_url_safe(url, &[]).await.unwrap_err()
        }
        assert_eq!(
            rejected("file:///etc/passwd").await,
            "URL is missing scheme or host: file:///etc/passwd"
        );
        assert_eq!(rejected("not a url").await, "URL is missing scheme or host: not a url");
        assert_eq!(
            rejected("ftp://example.com/a").await,
            "URL scheme 'ftp' is not allowed (only http and https)."
        );
        assert_eq!(
            rejected("http://127.0.0.1:8080/a").await,
            "URL host 127.0.0.1 resolves to a private/reserved IP."
        );
        assert_eq!(
            rejected("http://[::1]/a").await,
            "URL host [::1] resolves to a private/reserved IP."
        );
        // The address a name resolved to stays out of the message
        assert_eq!(
            rejected("http://localhost/a").await,
            "URL host localhost resolves to a private/reserved IP."
        );
        assert_eq!(
            assert_url_safe("http://8.8.8.8/a", &[]).await,
            Ok("8.8.8.8".parse().unwrap())
        );
        let local: IpAddr = "127.0.0.1".parse().unwrap();
        assert_eq!(assert_url_safe("http://127.0.0.1/a", &[local]).await, Ok(local));
    }
}
