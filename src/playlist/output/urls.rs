//! `PlaylistService::getUrls()`: the addresses a playlist's outputs are shared at.

use laravel::db::{self, col};
use laravel::time::Timestamp;
use serde_json::Value;

use super::{Playlist, auth};
use crate::support::url::{rawurlencode, urlencode};

/// A playlist's `m3u`, `hdhr`, `epg` and `epg_zip` URLs. With short URLs on, each is its short
/// URL, or `None` when the playlist has none of that type (the zipped EPG falls back to its
/// route, since its short URL came later).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Urls {
    pub m3u: Option<String>,
    pub hdhr: Option<String>,
    pub epg: Option<String>,
    pub epg_zip: String,
}

/// `getUrls()` on `root` (the request's root, or `support::url::console_root()` off one). The
/// M3U URL carries the output login as a query string, the HDHR one in its path, the EPG one
/// none. `None` when a short URL's key would make PHP fail (an array or a float, say).
pub async fn urls(playlist: &Playlist, root: &str, now: Timestamp) -> laravel::Result<Option<Urls>> {
    urls_for(playlist, root, auth::output_credentials(playlist, now).await?.as_ref()).await
}

/// `getUrlsFor()`: the playlist's URLs with these credentials in them (none when `None`).
pub async fn urls_for(
    playlist: &Playlist,
    root: &str,
    credentials: Option<&auth::Credentials>,
) -> laravel::Result<Option<Urls>> {
    let query_auth = credentials.map(|used| {
        format!(
            "?username={}&password={}",
            urlencode(&used.username),
            urlencode(&used.password)
        )
    });
    let auth_path = credentials
        .map(|used| format!("/{}/{}", rawurlencode(&used.username), rawurlencode(&used.password)))
        .unwrap_or_default();
    let with_auth = |url: Option<String>| url.map(|url| format!("{url}{}", query_auth.as_deref().unwrap_or_default()));

    let (enabled, short_urls) = db::table(playlist.kind.table())
        .select(["short_urls_enabled", "short_urls"])
        .filter(col("id").eq(playlist.id))
        .first::<(Option<bool>, Option<Value>)>()
        .await?
        .unwrap_or_default();

    if enabled == Some(true) {
        // `collect($playlist->short_urls)->keyBy('type')`: the last of each type
        let items = super::items(short_urls.as_ref());
        let short = |kind: &str, tail: &str| -> Option<Option<String>> {
            let Some(item) = items
                .iter()
                .rev()
                .find(|item| item.get("type").and_then(Value::as_str) == Some(kind))
            else {
                return Some(None);
            };
            let key = match item.get("key") {
                Some(Value::String(key)) => key.clone(),
                Some(Value::Number(key)) if key.is_i64() || key.is_u64() => key.to_string(),
                Some(Value::Bool(true)) => "1".into(),
                Some(Value::Bool(false) | Value::Null) => String::new(),
                _ => return None,
            };
            Some(Some(url_to(root, &format!("/s/{key}{tail}"))))
        };
        // The zipped EPG key is read too, so it can fail PHP as well
        let (Some(m3u), Some(hdhr), Some(epg), Some(epg_zip)) = (
            short("m3u", ""),
            short("hdhr", &auth_path),
            short("epg", ""),
            short("epg_zip", ""),
        ) else {
            return Ok(None);
        };
        return Ok(Some(Urls {
            m3u: with_auth(m3u),
            hdhr,
            epg,
            epg_zip: epg_zip.unwrap_or_else(|| format!("{root}/{}/epg.xml.gz", playlist.uuid)),
        }));
    }

    let uuid = &playlist.uuid;
    Ok(Some(Urls {
        m3u: with_auth(Some(format!("{root}/{uuid}/playlist.m3u"))),
        hdhr: Some(format!("{root}/{uuid}/hdhr{auth_path}")),
        epg: Some(format!("{root}/{uuid}/epg.xml")),
        epg_zip: format!("{root}/{uuid}/epg.xml.gz"),
    }))
}

/// Laravel's `url($path)` for a relative path: its query string kept apart, slashes trimmed
/// from both ends, and joined to the root.
pub fn url_to(root: &str, path: &str) -> String {
    let (path, query) = path.find('?').map_or((path, ""), |at| path.split_at(at));
    let joined = format!("{root}/{}", path.trim_matches('/'));
    format!("{}{query}", joined.trim_matches('/'))
}

#[cfg(test)]
mod tests {
    use super::url_to;

    #[test]
    fn joins_paths_like_laravels_url() {
        let root = "http://editor.test:36400";
        assert_eq!(
            url_to(root, "/s/abc/user/pass"),
            "http://editor.test:36400/s/abc/user/pass"
        );
        assert_eq!(url_to(root, "/s/abc//"), "http://editor.test:36400/s/abc");
        assert_eq!(url_to(root, "/s/a?b/c"), "http://editor.test:36400/s/a?b/c");
        assert_eq!(url_to(root, "/s/"), "http://editor.test:36400/s");
    }
}
