//! Account identity for provider requests. Match the PHP ProviderRequestScope
//! key format so different workers share one counter for the same account.

use hmac::{Hmac, KeyInit, Mac};
use reqwest::Url;
use serde_json::json;
use sha2::Sha256;

use crate::http::input::parse_str;
use crate::proxy::{profiles::PlaylistProfile, source::parse_stream_credentials};
use crate::support::{php_serialize, url::rawurldecode};

const SHARED: &str = "provider_concurrent_requests:count";

pub(super) fn counter_key(url: Option<&str>, app_key: Option<&str>) -> String {
    let Some(url) = url.and_then(|url| Url::parse(url).ok()) else {
        return SHARED.to_owned();
    };
    let Some(key) = app_key.filter(|key| !key.is_empty()) else {
        return SHARED.to_owned();
    };
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return SHARED.to_owned();
    }

    // The origin excludes userinfo, paths and default ports. Public feeds and
    // unknown tokens on that origin share the same pair of null credentials.
    let origin = url.origin().ascii_serialization();
    let (user, password) = credentials(&url).unzip();
    let account = php_serialize::serialize(&json!([origin, user, password]));
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("HMAC takes any key length");
    mac.update(account.as_bytes());
    let digest = hex::encode(mac.finalize().into_bytes());
    format!("provider_concurrent_requests:{digest}:count")
}

fn credentials(url: &Url) -> Option<(String, String)> {
    if let Some(query) = url.query() {
        let fields = parse_str(query);
        // Query values are already decoded. A partial or malformed account
        // must not fall through to a different account in the path.
        if fields.contains_key("username") || fields.contains_key("password") {
            return Some((
                fields.get("username")?.as_str()?.to_owned(),
                fields.get("password")?.as_str()?.to_owned(),
            ));
        }
    }

    if let Some(password) = url.password() {
        return Some((rawurldecode(url.username()), rawurldecode(password)));
    }
    let (_, user, password) = parse_stream_credentials(url.as_str()).or_else(|| {
        let account = PlaylistProfile::parse_m3u_url_credentials(Some(url.as_str()))?;
        Some((account.url, account.username, account.password))
    })?;
    Some((rawurldecode(&user), rawurldecode(&password)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(url: &str) -> String {
        counter_key(Some(url), Some("example-app-key"))
    }

    #[test]
    fn matches_php_for_one_account_across_request_types() {
        // PHP hash_hmac('sha256', serialize([$origin, $username, $password]), $appKey).
        let expected =
            "provider_concurrent_requests:abbbad99c48d97b105b9250a1607e6f3d906dd225dd956587e4783e5286fe7ae:count";
        for url in [
            "https://provider.test/player_api.php?username=user%2Bname&password=pass%25word&action=get_series",
            "https://provider.test/get.php?password=pass%25word&username=user%2Bname&type=m3u_plus",
            "https://provider.test/xmltv.php?username=user%2Bname&password=pass%25word",
            "HTTPS://PROVIDER.TEST:443/live/user%2Bname/pass%25word/123.ts",
            "https://provider.test/movie/user+name/pass%25word/456.mp4",
            "https://provider.test/series/user%2Bname/pass%25word/789.mkv",
            "https://provider.test/user%2Bname/pass%25word/123.ts",
            "https://provider.test/playlist/user%2Bname/pass%25word/m3u_plus",
            "https://provider.test/user+name/pass%25word/playlist.m3u8",
            "https://user%2Bname:pass%25word@provider.test/guide.xml",
        ] {
            assert_eq!(key(url), expected);
        }
    }

    #[test]
    fn keeps_origins_and_credentials_distinct_and_decodes_once() {
        let url = "http://provider.test/live/a/b/1.ts";
        let account = key(url);
        assert_eq!(account, key("http://PROVIDER.TEST:80/live/a/b/2.ts"));
        assert_ne!(account, counter_key(Some(url), Some("another-app-key")));
        for other in [
            "https://provider.test/live/a/b/1.ts",
            "http://other.test/live/a/b/1.ts",
            "http://provider.test:8080/live/a/b/1.ts",
            "http://provider.test/live/A/b/1.ts",
            "http://provider.test/live/a/B/1.ts",
            "http://provider.test/player_api.php?username=%2561&password=b",
        ] {
            assert_ne!(account, key(other));
        }
    }

    #[test]
    fn public_and_malformed_feeds_share_only_their_origin() {
        let public =
            "provider_concurrent_requests:9a68bcfb44b44a834215aba157b097949f0a6e8b5c6e717426cd1853c67600b6:count";
        for url in [
            "https://provider.test/feed.xml?token=one",
            "https://provider.test/other.m3u?token=two",
            "https://provider.test/get.php?username[]=user&password=p",
            "https://provider.test/live/user/pass/1.ts?username=other",
        ] {
            assert_eq!(key(url), public);
        }
        assert_ne!(key("https://other.test/guide.xml"), public);
    }

    #[test]
    fn missing_account_context_retains_the_shared_counter() {
        for url in [None, Some(""), Some("/tmp/list.m3u"), Some("http://host:invalid")] {
            assert_eq!(counter_key(url, Some("example-app-key")), SHARED);
        }
        assert_eq!(counter_key(Some("https://example.test"), None), SHARED);
    }
}
