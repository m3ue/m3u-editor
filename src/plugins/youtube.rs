//! `ctx.youtube.metadata()`: what yt-dlp knows about a YouTube video, live page or channel tab
//! (YouTubearr's `runYtDlpJson()` and `callProxyYtDlpJson()`). The host runs yt-dlp, never the
//! plugin: it asks the m3u-proxy's `/ytdlp/metadata` while the proxy integration is on (the
//! proxy has the stream profile's cookies file), else runs the local `yt-dlp` with fixed
//! arguments and no shell. The plugin only names the URL, which must be YouTube's.

use std::time::Duration;

use laravel::http::client;
use laravel::time::ToSpan;
use serde_json::{Value, json};

use super::host::{Answer, Host};

/// The hosts a URL may name.
const YOUTUBE_HOSTS: &[&str] = &["www.youtube.com", "youtube.com", "m.youtube.com", "youtu.be"];

/// A YouTube `https` URL, or `None`.
fn youtube_url(url: &str) -> Option<String> {
    let parsed = client::reqwest::Url::parse(url.trim()).ok()?;
    (parsed.scheme() == "https" && parsed.host_str().is_some_and(|host| YOUTUBE_HOSTS.contains(&host)))
        .then(|| parsed.to_string())
}

/// A yt-dlp format selector: only the characters selectors use (`bestvideo[height<=1080]+bestaudio/best`).
fn format_selector(format: &str) -> Option<String> {
    let format = format.trim();
    (!format.is_empty()
        && format.len() <= 200
        && format
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "[]<>=+/_.:-*".contains(c)))
    .then(|| format.to_owned())
}

impl Host {
    /// What yt-dlp answers for the URL, or `null` when it couldn't say (a failed or timed-out
    /// call, an error page): YouTubearr reads `null` as "inconclusive". A flat playlist (a
    /// channel's `/streams` tab) answers `{"entries": [...]}`, as the proxy does.
    pub(super) async fn youtube_metadata(&self, args: &Value) -> Answer {
        let Some(url) = args.get("url").and_then(Value::as_str).and_then(youtube_url) else {
            return Err("youtube.metadata only looks up https YouTube URLs.".to_owned());
        };
        let flat = args.get("flatPlaylist").and_then(Value::as_bool).unwrap_or(false);
        let format = match args.get("format").and_then(Value::as_str) {
            Some(format) => Some(format_selector(format).ok_or_else(|| format!("[{format}] isn't a yt-dlp format."))?),
            None => None,
        };
        let timeout = args.get("timeout").and_then(Value::as_i64).unwrap_or(45).clamp(5, 120);
        let cookies = match args.get("streamProfileId").and_then(Value::as_i64).filter(|id| *id > 0) {
            Some(id) => self.cookies_path(id).await?,
            None => None,
        };
        if crate::playlist::output::proxy_integration_enabled()
            && let Some(base) = crate::proxy::client::api_base_url()
        {
            return Ok(proxy_metadata(&base, &url, flat, format, cookies, timeout).await);
        }
        Ok(local_metadata(&url, flat, format, cookies, timeout).await)
    }

    /// The cookies file of one of the user's stream profiles, a path on the proxy's host.
    async fn cookies_path(&self, stream_profile_id: i64) -> Result<Option<String>, String> {
        let user = self.user()?;
        let path = laravel::db::table("stream_profiles")
            .filter(laravel::db::col("id").eq(stream_profile_id))
            .filter(laravel::db::col("user_id").eq(user))
            .value::<Option<String>>("cookies_path")
            .await
            .map_err(|error| error.to_string())?;
        Ok(path
            .flatten()
            .map(|path| path.trim().to_owned())
            .filter(|path| !path.is_empty()))
    }
}

/// `POST /ytdlp/metadata` on the m3u-proxy.
async fn proxy_metadata(
    base: &str,
    url: &str,
    flat: bool,
    format: Option<String>,
    cookies: Option<String>,
    timeout: i64,
) -> Value {
    let mut body = json!({"url": url, "flat_playlist": flat});
    if let Some(cookies) = cookies {
        body["cookies_path"] = Value::String(cookies);
    }
    if let Some(format) = format {
        body["format"] = Value::String(format);
    }
    let mut request = client::post(format!("{base}/ytdlp/metadata"))
        .timeout(timeout.seconds())
        .accept_json()
        .json(&body);
    if let Some(token) = crate::proxy::client::api_token() {
        request = request.header("X-API-Token", token);
    }
    match request.send().await {
        Ok(response) if response.successful() => response.json::<Value>().unwrap_or(Value::Null),
        Ok(response) => {
            tracing::warn!(
                "Plugin yt-dlp: the proxy answered HTTP {} for {url}: {}",
                response.status().as_u16(),
                response.text()
            );
            Value::Null
        }
        Err(error) => {
            tracing::warn!("Plugin yt-dlp: the proxy request for {url} failed: {error}");
            Value::Null
        }
    }
}

/// The local `yt-dlp --dump-json` (installed with the embedded proxy in the container, so it's
/// there even when the proxy integration is off). Its cookies file is passed when it's on this host.
async fn local_metadata(url: &str, flat: bool, format: Option<String>, cookies: Option<String>, timeout: i64) -> Value {
    let mut arguments = vec![
        "--dump-json".to_owned(),
        "--no-download".to_owned(),
        "--no-warnings".to_owned(),
    ];
    if flat {
        arguments.push("--flat-playlist".to_owned());
    }
    if let Some(format) = format {
        arguments.extend(["--format".to_owned(), format]);
    }
    if let Some(cookies) = cookies.filter(|path| std::path::Path::new(path).is_file()) {
        arguments.extend(["--cookies".to_owned(), cookies]);
    }
    arguments.extend(["--".to_owned(), url.to_owned()]);
    let child = tokio::process::Command::new("yt-dlp")
        .args(&arguments)
        .kill_on_drop(true)
        .output();
    let output = match laravel::task::timeout(Duration::from_secs(timeout as u64), child).await {
        Ok(Ok(output)) if output.status.success() => output,
        Ok(Ok(output)) => {
            tracing::warn!(
                "Plugin yt-dlp: exited {} for {url}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
            return Value::Null;
        }
        Ok(Err(error)) => {
            tracing::warn!("Plugin yt-dlp: couldn't run yt-dlp for {url}: {error}");
            return Value::Null;
        }
        Err(_) => {
            tracing::warn!("Plugin yt-dlp: timed out after {timeout}s for {url}");
            return Value::Null;
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    if flat {
        // One JSON object a line, one per entry
        let entries: Vec<Value> = stdout
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
            .filter(Value::is_object)
            .collect();
        return json!({"entries": entries});
    }
    serde_json::from_str::<Value>(stdout.trim())
        .ok()
        .filter(Value::is_object)
        .unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_only_https_youtube_urls() {
        assert!(youtube_url("https://www.youtube.com/@nasa/streams").is_some());
        assert!(youtube_url("https://youtu.be/abcdefghijk").is_some());
        assert!(youtube_url("http://www.youtube.com/watch?v=abcdefghijk").is_none());
        assert!(youtube_url("https://example.com/watch?v=abcdefghijk").is_none());
        assert!(youtube_url("https://www.youtube.com.evil.example/x").is_none());
        assert!(youtube_url("--exec=rm").is_none());
    }

    #[test]
    fn takes_only_format_selectors() {
        assert!(format_selector("bestvideo[height<=1080]+bestaudio/best[height<=1080]/best").is_some());
        assert!(format_selector("best").is_some());
        assert!(format_selector("best; rm -rf /").is_none());
        assert!(format_selector("").is_none());
    }
}
