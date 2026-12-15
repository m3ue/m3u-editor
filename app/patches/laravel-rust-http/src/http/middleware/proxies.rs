//! Which proxies' forwarded headers the kernel trusts.

use std::net::{IpAddr, SocketAddr};
use std::str::FromStr;

use axum::extract::ConnectInfo;
use http::HeaderName;
use ipnet::IpNet;

/// Which proxies' `X-Forwarded-*` headers to believe.
///
/// Behind a load balancer, the client's IP address, scheme, and host arrive in the
/// `X-Forwarded-For`, `X-Forwarded-Proto`, and `X-Forwarded-Host` headers. Any client can send
/// those headers, so the kernel trusts them only from the configured proxies and removes them from
/// every other request.
///
/// You configure the trusted proxies with
/// [`MiddlewareConfig::trust_proxies`](super::MiddlewareConfig::trust_proxies). The kernel applies
/// them first, before any middleware runs.
#[derive(Debug, Clone, Default)]
pub enum TrustProxies {
    #[default]
    Unset,
    All,
    Networks(Vec<IpNet>),
}

/// The client's IP address, as a trusted proxy reports it.
#[derive(Debug, Clone, Copy)]
pub struct TrustedClient(pub(crate) IpAddr);

const FORWARDED_HEADERS: [&str; 6] = [
    "forwarded",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-port",
    "x-forwarded-prefix",
    "x-forwarded-proto",
];

/// The error returned when a proxy given to
/// [`MiddlewareConfig::try_trust_proxies`](super::pipeline::MiddlewareConfig::try_trust_proxies)
/// isn't an IP address, a network such as `10.0.0.0/8`, or `*`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` isn't an IP address or network, such as `10.0.0.0/8`")]
pub struct InvalidProxy(String);

impl TrustProxies {
    #[track_caller]
    pub(crate) fn at<I, S>(proxies: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        match Self::try_at(proxies) {
            Ok(trusted) => trusted,
            Err(error) => panic!("{error}"),
        }
    }

    pub(crate) fn try_at<I, S>(proxies: I) -> Result<Self, InvalidProxy>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut networks = Vec::new();

        for proxy in proxies {
            let proxy = proxy.as_ref().trim();

            if proxy == "*" {
                return Ok(Self::All);
            }

            let network = IpNet::from_str(proxy)
                .or_else(|_| IpAddr::from_str(proxy).map(IpNet::from))
                .map_err(|_| InvalidProxy(proxy.to_owned()))?;
            networks.push(network);
        }

        Ok(Self::Networks(networks))
    }

    /// On Laravel Cloud, an application that doesn't say which proxies to trust trusts the proxy
    /// that calls it, as `*` does, because it can't know the addresses of Laravel Cloud's load
    /// balancers.
    #[must_use]
    pub fn on_laravel_cloud(self, laravel_cloud: bool) -> Self {
        match self {
            Self::Unset if laravel_cloud => Self::All,
            proxies => proxies,
        }
    }

    pub fn apply<B>(&self, request: &mut http::Request<B>) {
        let peer = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|info| info.0.ip().to_canonical());

        if !peer.is_some_and(|peer| self.trust(peer)) {
            for header in FORWARDED_HEADERS {
                request.headers_mut().remove(HeaderName::from_static(header));
            }
            return;
        }

        let forwarded: Vec<IpAddr> = request
            .headers()
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .filter_map(forwarded_address)
            .collect();

        let proxy = |address: IpAddr| match self {
            Self::All => Some(address) == peer,
            _ => self.trust(address),
        };
        let client = forwarded
            .iter()
            .rev()
            .find(|address| !proxy(**address))
            .or_else(|| forwarded.first())
            .copied();

        if let Some(client) = client {
            request.extensions_mut().insert(TrustedClient(client));
        }
    }

    fn trust(&self, ip: IpAddr) -> bool {
        match self {
            Self::Unset => false,
            Self::All => true,
            Self::Networks(networks) => networks.iter().any(|network| network.contains(&ip)),
        }
    }
}

/// The address in an `X-Forwarded-For` entry. Proxies such as Azure's Application Gateway add the
/// client's port, as in `203.0.113.5:54321` or `[2001:db8::1]:443`, so this function removes it.
/// An IPv4 address written as IPv6, such as `::ffff:203.0.113.5`, is read as IPv4, so it matches
/// IPv4 networks. A server listening on `::` sees IPv4 clients written that way.
///
/// Returns `None` for an entry that isn't an address, so the caller skips it.
fn forwarded_address(entry: &str) -> Option<IpAddr> {
    let entry = entry.trim();

    let address = IpAddr::from_str(entry)
        .or_else(|_| SocketAddr::from_str(entry).map(|address| address.ip()))
        .or_else(|_| {
            let bracketed = entry.strip_prefix('[').and_then(|entry| entry.strip_suffix(']'));
            IpAddr::from_str(bracketed.unwrap_or_default())
        })
        .ok()?;

    Some(address.to_canonical())
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use rstest::rstest;

    use super::*;

    fn request(peer: &str) -> http::Request<Body> {
        let mut request = http::Request::get("/")
            .header("x-forwarded-proto", "https")
            .header("x-forwarded-for", "203.0.113.7, 10.0.0.2")
            .body(Body::empty())
            .unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(peer.parse().unwrap(), 4000)));
        request
    }

    #[test]
    fn untrusted_peers_lose_their_forwarded_headers_and_dont_report_the_client() {
        let mut untrusted = request("198.51.100.1");
        TrustProxies::at(["10.0.0.0/8"]).apply(&mut untrusted);

        assert!(untrusted.headers().get("x-forwarded-proto").is_none());
        assert!(reported_client(&untrusted).is_none());
    }

    #[test]
    fn nothing_is_trusted_by_default() {
        let mut request = request("10.0.0.1");
        TrustProxies::default().apply(&mut request);

        assert!(request.headers().get("x-forwarded-for").is_none());
    }

    #[test]
    fn trusted_peers_report_the_client() {
        let mut trusted = request("10.0.0.1");
        TrustProxies::at(["10.0.0.0/8"]).apply(&mut trusted);

        assert_eq!(trusted.headers()["x-forwarded-proto"], "https");
        assert_eq!(reported_client(&trusted).as_deref(), Some("203.0.113.7"));
    }

    fn reported_client(request: &http::Request<Body>) -> Option<String> {
        request
            .extensions()
            .get::<TrustedClient>()
            .map(|client| client.0.to_string())
    }

    fn client(proxies: &[&str], peer: &str, forwarded_for: &str) -> Option<String> {
        let mut request = request(peer);
        request
            .headers_mut()
            .insert("x-forwarded-for", forwarded_for.parse().unwrap());
        TrustProxies::at(proxies).apply(&mut request);

        reported_client(&request)
    }

    #[rstest]
    #[case::any_proxy_one_hop(&["*"], "10.0.0.1", "203.0.113.7", "203.0.113.7")]
    #[case::any_proxy_trusts_only_the_caller(&["*"], "10.0.0.1", "198.51.100.9, 203.0.113.7", "203.0.113.7")]
    #[case::any_proxy_skips_the_caller(&["*"], "10.0.0.1", "198.51.100.9, 203.0.113.7, 10.0.0.1", "203.0.113.7")]
    #[case::trusted_hops_are_skipped(
        &["10.0.0.0/8"],
        "10.0.0.1",
        "198.51.100.9, 203.0.113.7, 10.0.0.3, 10.0.0.2",
        "203.0.113.7"
    )]
    #[case::every_hop_trusted(&["10.0.0.0/8"], "10.0.0.1", "10.0.0.9, 10.0.0.2", "10.0.0.9")]
    #[case::ipv4_port(&["10.0.0.0/8"], "10.0.0.1", "198.51.100.9, 203.0.113.7:54321", "203.0.113.7")]
    #[case::ipv6_port(&["10.0.0.0/8"], "10.0.0.1", "[2001:db8::1]:443", "2001:db8::1")]
    #[case::bracketed_ipv6(&["10.0.0.0/8"], "10.0.0.1", "[2001:db8::1]", "2001:db8::1")]
    #[case::ipv4_written_as_ipv6(&["10.0.0.0/8"], "::ffff:10.0.0.1", "::ffff:203.0.113.7, 10.0.0.2", "203.0.113.7")]
    fn the_client_is_the_nearest_untrusted_hop(
        #[case] proxies: &[&str],
        #[case] peer: &str,
        #[case] forwarded_for: &str,
        #[case] expected: &str,
    ) {
        assert_eq!(client(proxies, peer, forwarded_for).as_deref(), Some(expected));
    }

    #[test]
    fn the_calling_proxy_is_trusted_on_laravel_cloud() {
        let mut request = request("10.0.0.1");
        request
            .headers_mut()
            .insert("x-forwarded-for", "198.51.100.9, 203.0.113.7".parse().unwrap());
        TrustProxies::default().on_laravel_cloud(true).apply(&mut request);

        assert_eq!(reported_client(&request).as_deref(), Some("203.0.113.7"));
        assert_eq!(request.headers()["x-forwarded-proto"], "https");
    }

    #[test]
    fn the_applications_proxies_win_on_laravel_cloud() {
        let mut request = request("10.0.0.1");
        TrustProxies::at(["192.168.0.0/16"])
            .on_laravel_cloud(true)
            .apply(&mut request);

        assert!(reported_client(&request).is_none());
        assert!(request.headers().get("x-forwarded-proto").is_none());
    }

    #[test]
    #[should_panic(expected = "isn't an IP address or network")]
    fn invalid_proxies_are_rejected() {
        let _ = TrustProxies::at(["not-an-ip"]);
    }
}
