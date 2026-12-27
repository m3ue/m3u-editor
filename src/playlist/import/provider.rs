//! Requests to the playlist's provider, as the editor's `ProviderRequestDelay` trait sends
//! them: an optional delay and a shared limit on concurrent provider requests (when the
//! "provider request delay" setting is on), and up to three attempts on 429/5xx.

use std::path::Path;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use laravel::http::client::{self, Error, Response};
use laravel::redis;
use laravel::time::ToSpan;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::AsyncWriteExt;

use crate::support::network_guard;

/// The General Settings that throttle provider requests, read by the editor at hand-off.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Throttle {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub delay_ms: u64,
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent: i64,
}

fn default_max_concurrent() -> i64 {
    2
}

const SLOT_TTL_SECONDS: i64 = 300;

/// The counter of a provider's requests in flight: one per hostname, whatever the scheme, port or
/// account, as a stream's path doesn't reliably tell an account from a folder. A request without
/// a web address shares one with the others like it.
fn counter_key(url: Option<&str>) -> String {
    let url = url.and_then(|url| Url::parse(url).ok());
    match url
        .as_ref()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .and_then(Url::host_str)
    {
        Some(host) => format!("provider_concurrent_requests:{host}:count"),
        None => "provider_concurrent_requests:count".to_owned(),
    }
}

pub struct Provider {
    pub user_agent: String,
    pub verify_tls: bool,
    pub throttle: Throttle,
    /// Whether `get()` and `download()` may reach private addresses
    /// (`network_guard::sources_reach_private()`). Otherwise each redirect is checked too.
    pub reach_private: bool,
}

/// The redirects a guarded request follows, as many as the client's own.
const MAX_REDIRECTS: usize = 10;

/// A failed provider request, with the message PHP's exception would carry.
#[derive(Debug)]
pub struct RequestFailed {
    pub message: String,
    pub status: Option<u16>,
    /// The network guard refused the URL or a redirect, so trying again can't help.
    pub refused: bool,
}

impl std::fmt::Display for RequestFailed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl Provider {
    /// `Http::withUserAgent()->withOptions(['verify' => …])->timeout(…)->throw()->get($url)`.
    pub async fn get(&self, url: &str, timeout_seconds: i64) -> Result<Response, RequestFailed> {
        self.throttled(url, || async {
            ensure_successful(self.fetch(url, timeout_seconds).await?)
        })
        .await
    }

    /// One request, without the throttle or retries, whatever status it's answered with.
    pub async fn fetch(&self, url: &str, timeout_seconds: i64) -> Result<Response, RequestFailed> {
        self.follow(url, timeout_seconds, client::PendingRequest::send, |response| {
            response
                .header("Location")
                .filter(|_| response.redirect())
                .map(str::to_owned)
        })
        .await
    }

    /// The same request with `->sink($path)`: the body streams to `path`, which is left with
    /// the error body when the provider answers outside 2xx.
    pub async fn download(&self, url: &str, path: &Path, timeout_seconds: i64) -> Result<u16, RequestFailed> {
        self.throttled(url, || async {
            let response = self
                .follow(url, timeout_seconds, client::PendingRequest::stream, |response| {
                    response
                        .header("Location")
                        .filter(|_| response.redirect())
                        .map(str::to_owned)
                })
                .await?;
            let status = response.status().as_u16();
            let mut file = tokio::fs::File::create(path).await.map_err(io_failed)?;
            let mut body = Vec::new();
            let mut chunks = response.chunks();
            while let Some(chunk) = chunks.next().await {
                let chunk = chunk.map_err(connection_failed)?;
                if !(200..300).contains(&status) && body.len() < 4096 {
                    body.extend_from_slice(&chunk);
                }
                file.write_all(&chunk).await.map_err(io_failed)?;
            }
            file.flush().await.map_err(io_failed)?;

            if (200..300).contains(&status) {
                Ok(status)
            } else {
                Err(status_failed(status, &body))
            }
        })
        .await
    }

    /// The response at the end of `url`'s redirects. Unless the source may reach private
    /// addresses, each hop is checked, and pinned to the address that passed.
    async fn follow<R, F, Fut>(
        &self,
        url: &str,
        timeout_seconds: i64,
        send: F,
        location: fn(&R) -> Option<String>,
    ) -> Result<R, RequestFailed>
    where
        F: Fn(client::PendingRequest) -> Fut,
        Fut: Future<Output = Result<R, Error>>,
    {
        if self.reach_private {
            return send(self.request(url, timeout_seconds))
                .await
                .map_err(connection_failed);
        }
        let mut current = url.to_owned();
        for _ in 0..=MAX_REDIRECTS {
            let (host, address) = network_guard::pin_source(&current)
                .await
                .map_err(|failed| RequestFailed {
                    message: failed.message,
                    status: None,
                    refused: failed.refused,
                })?;
            let request = self
                .request(&current, timeout_seconds)
                .configure_transport(move |transport| {
                    transport
                        .redirect(reqwest::redirect::Policy::none())
                        .resolve(&host, address)
                });
            let response = send(request).await.map_err(connection_failed)?;
            let Some(location) = location(&response).filter(|location| !location.is_empty()) else {
                return Ok(response);
            };
            current = next_hop(&current, &location).map_err(refused)?;
        }
        Err(refused(format!("Will not follow more than {MAX_REDIRECTS} redirects")))
    }

    fn request(&self, url: &str, timeout_seconds: i64) -> client::PendingRequest {
        let verify = self.verify_tls;
        client::get(url)
            .user_agent(&self.user_agent)
            .timeout(timeout_seconds.seconds())
            .configure_transport(move |transport| transport.tls_danger_accept_invalid_certs(!verify))
    }

    /// Hold one slot across the delay and all retries. Only release the key
    /// we acquired, including when the operation returned an error.
    pub async fn throttled_task<T, F, Fut>(&self, url: Option<&str>, task: F) -> T
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        if !self.throttle.enabled {
            return task().await;
        }
        let key = counter_key(url);
        let acquired = self.acquire_slot(&key).await;
        if self.throttle.delay_ms > 0 {
            laravel::task::sleep(Duration::from_millis(self.throttle.delay_ms)).await;
        }
        let result = task().await;
        if acquired {
            Self::release_slot(&key).await;
        }
        result
    }

    /// `callWithHttpRetry()` makes up to three attempts on 429/500/502/503/504.
    async fn throttled<T, F, Fut>(&self, url: &str, send: F) -> Result<T, RequestFailed>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<T, RequestFailed>>,
    {
        self.throttled_task(Some(url), || async {
            let mut attempt = 1;
            loop {
                match send().await {
                    Err(failed) if attempt < 3 && matches!(failed.status, Some(429 | 500 | 502 | 503 | 504)) => {
                        let wait = 1000 * 2u64.pow(attempt - 1);
                        tracing::info!("HTTP {:?} on attempt {attempt}/3, retrying in {wait}ms", failed.status);
                        laravel::task::sleep(Duration::from_millis(wait)).await;
                        attempt += 1;
                    }
                    result => break result,
                }
            }
        })
        .await
    }

    /// Wait up to 60s for one of the provider's slots, then proceed without a slot as PHP does.
    async fn acquire_slot(&self, key: &str) -> bool {
        let started = Instant::now();
        loop {
            let acquired: Result<i64, _> = async {
                redis::default_connection()?
                    .eval(
                        "local count = tonumber(redis.call('get', KEYS[1]) or '0') \
                         if count < tonumber(ARGV[1]) then \
                           redis.call('set', KEYS[1], count + 1, 'EX', ARGV[2]) return 1 \
                         end return 0",
                    )
                    .key(key)
                    .arg(self.throttle.max_concurrent)
                    .arg(SLOT_TTL_SECONDS)
                    .await
            }
            .await;

            match acquired {
                Ok(1) => return true,
                Ok(_) => {}
                Err(error) => {
                    let error: laravel::Error = error;
                    tracing::warn!("provider request slot unavailable: {error}");
                    return false;
                }
            }
            if started.elapsed() >= Duration::from_secs(60) {
                tracing::warn!("Provider request slot acquisition timed out after 60s. Proceeding anyway.");
                return false;
            }
            laravel::task::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn release_slot(key: &str) {
        let released: laravel::Result<i64> = async {
            redis::default_connection()?
                .eval(
                    "local count = tonumber(redis.call('get', KEYS[1]) or '0') - 1 \
                     if count < 0 then count = 0 end \
                     redis.call('set', KEYS[1], count, 'EX', ARGV[1]) return count",
                )
                .key(key)
                .arg(SLOT_TTL_SECONDS)
                .await
        }
        .await;
        if let Err(error) = released {
            tracing::warn!("failed to release provider request slot: {error}");
        }
    }
}

/// `->throw()`: Laravel's `RequestException` for a response outside 2xx.
fn ensure_successful(response: Response) -> Result<Response, RequestFailed> {
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        Ok(response)
    } else {
        Err(status_failed(status, response.bytes()))
    }
}

/// `RequestException::prepareMessage()` with Guzzle's 120-byte `bodySummary()`.
fn status_failed(status: u16, body: &[u8]) -> RequestFailed {
    let mut message = format!("HTTP request returned status code {status}");
    if let Some(summary) = body_summary(body, 120) {
        message.push_str(&format!(":\n{summary}\n"));
    }
    RequestFailed {
        message,
        status: Some(status),
        refused: false,
    }
}

/// Guzzle's `Message::bodySummary()`: the first bytes when they're printable UTF-8.
fn body_summary(body: &[u8], truncate_at: usize) -> Option<String> {
    if body.is_empty() {
        return None;
    }
    let summary = std::str::from_utf8(&body[..body.len().min(truncate_at)]).ok()?;
    let printable = summary
        .chars()
        .all(|character| matches!(character, '\n' | '\r' | '\t') || !character.is_control());
    if !printable {
        return None;
    }
    let mut summary = summary.to_string();
    if body.len() > truncate_at {
        summary.push_str(" (truncated...)");
    }
    Some(summary)
}

/// Where a redirect leads. The URL's own login is kept on the same origin, as the client does.
fn next_hop(current: &str, location: &str) -> Result<String, String> {
    let from = Url::parse(current).map_err(|error| error.to_string())?;
    let mut next = from.join(location).map_err(|error| error.to_string())?;
    if next.origin() == from.origin() && next.username().is_empty() && next.password().is_none() {
        let _ = next.set_username(from.username());
        let _ = next.set_password(from.password());
    }
    Ok(next.to_string())
}

fn refused(message: String) -> RequestFailed {
    RequestFailed {
        message,
        status: None,
        refused: true,
    }
}

fn connection_failed(error: Error) -> RequestFailed {
    match error {
        Error::Status(response) => status_failed(response.status().as_u16(), response.bytes()),
        error => RequestFailed {
            message: error.to_string(),
            status: None,
            refused: false,
        },
    }
}

fn io_failed(error: std::io::Error) -> RequestFailed {
    RequestFailed {
        message: error.to_string(),
        status: None,
        refused: false,
    }
}

/// `$response->json()`: the decoded body, or `null` when it isn't JSON.
pub fn json(response: &Response) -> Value {
    serde_json::from_slice(response.bytes()).unwrap_or(Value::Null)
}

/// Calls `on_item` for each element of a JSON file's top-level array (or each value of a
/// top-level object), as json-machine's `Items::fromFile()` iterates, without loading the
/// whole document. The callback's error stops the iteration and is returned.
pub fn for_each_item(path: &Path, mut on_item: impl FnMut(Value) -> Result<(), String>) -> Result<(), String> {
    use serde::de::{DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};

    struct Items<'a, F>(&'a mut F, &'a mut Option<String>);

    impl<'de, F: FnMut(Value) -> Result<(), String>> Visitor<'de> for Items<'_, F> {
        type Value = ();

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a JSON array or object")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
            while let Some(item) = seq.next_element::<Value>()? {
                if let Err(error) = (self.0)(item) {
                    *self.1 = Some(error);
                    return Err(serde::de::Error::custom("stopped"));
                }
            }
            Ok(())
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some((_, item)) = map.next_entry::<serde::de::IgnoredAny, Value>()? {
                if let Err(error) = (self.0)(item) {
                    *self.1 = Some(error);
                    return Err(serde::de::Error::custom("stopped"));
                }
            }
            Ok(())
        }
    }

    impl<'de, F: FnMut(Value) -> Result<(), String>> DeserializeSeed<'de> for Items<'_, F> {
        type Value = ();

        fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
            deserializer.deserialize_any(self)
        }
    }

    let file = std::fs::File::open(path).map_err(|error| error.to_string())?;
    let mut deserializer = serde_json::Deserializer::from_reader(std::io::BufReader::with_capacity(1 << 20, file));
    let mut stopped = None;
    let result = Items(&mut on_item, &mut stopped).deserialize(&mut deserializer);
    if let Some(error) = stopped {
        return Err(error);
    }
    result.map_err(|error| format!("Syntax error: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarizes_bodies_like_guzzle() {
        assert_eq!(body_summary(b"", 120), None);
        assert_eq!(body_summary(b"Forbidden", 120).as_deref(), Some("Forbidden"));
        assert_eq!(body_summary(&[0xff, 0xfe], 120), None);
        assert_eq!(body_summary(b"\x01bin", 120), None);
        assert_eq!(
            body_summary("x".repeat(130).as_bytes(), 120).unwrap(),
            format!("{} (truncated...)", "x".repeat(120))
        );
    }

    #[test]
    fn iterates_arrays_and_objects() {
        let dir = std::env::temp_dir().join(format!("m3ue-items-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("items.json");

        std::fs::write(&path, r#"[{"a":1},{"a":2}]"#).unwrap();
        let mut seen = Vec::new();
        for_each_item(&path, |item| {
            seen.push(item["a"].clone());
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, vec![Value::from(1), Value::from(2)]);

        std::fs::write(&path, r#"{"x":{"a":3}}"#).unwrap();
        let mut count = 0;
        for_each_item(&path, |_| {
            count += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 1);

        std::fs::write(&path, r#"[1,2,3]"#).unwrap();
        let stopped = for_each_item(&path, |_| Err("boom".into()));
        assert_eq!(stopped, Err("boom".into()));

        std::fs::write(&path, "not json").unwrap();
        assert!(for_each_item(&path, |_| Ok(())).is_err());
    }

    #[test]
    fn a_hostname_has_one_counter() {
        let expected = "provider_concurrent_requests:provider.test:count";
        for url in [
            "https://provider.test/player_api.php?username=one&password=pass",
            "http://PROVIDER.TEST:8080/live/two/pass/1.ts",
            "https://user:pass@provider.test/guide.xml",
            // Public streams, whose folders look like an account
            "https://provider.test/espn/720p/playlist.m3u8",
            "https://provider.test/cnn/720p/1.ts",
        ] {
            assert_eq!(super::counter_key(Some(url)), expected, "{url}");
        }
        assert_ne!(super::counter_key(Some("https://other.test/guide.xml")), expected);
    }

    #[test]
    fn a_redirect_keeps_the_login_on_its_own_origin_only() {
        let hop = |location| super::next_hop("http://me:secret@provider.test/a/list.m3u", location).unwrap();
        assert_eq!(hop("b.m3u"), "http://me:secret@provider.test/a/b.m3u");
        assert_eq!(hop("https://provider.test/b"), "https://provider.test/b");
        assert_eq!(hop("http://other.test/b"), "http://other.test/b");
    }

    #[test]
    fn requests_without_a_web_address_share_a_counter() {
        for url in [
            None,
            Some(""),
            Some("/tmp/list.m3u"),
            Some("file:///tmp/list.m3u"),
            Some("http://host:invalid"),
        ] {
            assert_eq!(super::counter_key(url), "provider_concurrent_requests:count");
        }
    }
}
