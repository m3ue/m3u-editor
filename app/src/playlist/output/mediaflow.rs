//! `PlaylistService::getMediaFlowProxyUrls()`: a playlist's M3U, EPG and Xtream API login through
//! the MediaFlow Proxy that Settings > Integrations sets up.

use laravel::db::{self, col};
use laravel::time::Timestamp;

use super::auth::{self, Credentials};
use super::m3u::php_truthy;
use super::{Kind, Playlist};
use crate::support::settings::GeneralSettings;
use crate::support::url::urlencode;

/// A playlist's MediaFlow Proxy addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaFlowUrls {
    pub m3u: String,
    pub epg: String,
    /// The Xtream API server: the proxy itself.
    pub server: String,
    /// The default login, encoded for the proxy, or `None` while it's disabled.
    pub default: Option<Credentials>,
    /// Each Playlist Auth assigned to the playlist, by name, its login encoded for the proxy.
    pub auths: Vec<(String, Credentials)>,
}

/// `mediaFlowProxyEnabled()`: a proxy URL is set.
pub fn enabled(settings: &GeneralSettings) -> bool {
    settings.value("mediaflow_proxy_url").is_some()
}

/// The proxy's address, with its alternative port (`buildMediaFlowStreamUrl()`'s base).
pub fn proxy_base(settings: &GeneralSettings) -> String {
    let mut proxy = settings
        .string("mediaflow_proxy_url")
        .unwrap_or_default()
        .trim_end_matches('/')
        .to_owned();
    if let Some(port) = settings.string("mediaflow_proxy_port").filter(|port| php_truthy(port)) {
        proxy.push(':');
        proxy.push_str(&port);
    }
    proxy
}

/// The playlist's addresses through the proxy on `root` (the editor's own address), or `None`
/// while no proxy is set up.
pub async fn urls(
    playlist: &Playlist,
    root: &str,
    settings: &GeneralSettings,
    now: Timestamp,
) -> laravel::Result<Option<MediaFlowUrls>> {
    if !enabled(settings) {
        return Ok(None);
    }
    let root = root.trim_end_matches('/');
    let proxy = proxy_base(settings);
    let api_password = settings.string("mediaflow_proxy_password").unwrap_or_default();

    // The URL carries one login, as the playlist's own M3U URL does
    let login = auth::output_credentials(playlist, now)
        .await?
        .map_or_else(String::new, |used| {
            format!(
                "?username={}&password={}",
                urlencode(&used.username),
                urlencode(&used.password)
            )
        });
    let mut m3u = format!(
        "{proxy}/proxy/hls/manifest.m3u8?d={}",
        urlencode(&format!("{root}/{}/playlist.m3u{login}", playlist.uuid))
    );
    if settings.bool("mediaflow_proxy_playlist_user_agent", false) {
        m3u.push_str(&format!("&h_user-agent={}", urlencode(&user_agent(playlist).await?)));
    } else if let Some(agent) = settings
        .string("mediaflow_proxy_user_agent")
        .filter(|agent| php_truthy(agent))
    {
        m3u.push_str(&format!("&h_user-agent={}", urlencode(&agent)));
    }
    m3u.push_str(&format!("&api_password={api_password}"));
    let epg = format!(
        "{proxy}/proxy/epg?d={}&api_password={api_password}",
        urlencode(&format!("{root}/{}/epg.xml", playlist.uuid))
    );

    // The proxy's Xtream login: base64("{editor}:{username}:{api password}"), and the password
    let encode = |login: Credentials| Credentials {
        username: base64(&format!("{root}:{}:{api_password}", login.username)),
        password: login.password,
    };
    let default = alias_login(playlist)
        .or_else(|| auth::default_credentials(playlist))
        .map(encode);
    let auths = auth::assigned_auths(playlist)
        .await?
        .into_iter()
        .map(|assigned| {
            (
                assigned.name.unwrap_or_default(),
                encode(Credentials {
                    username: assigned.username,
                    password: assigned.password,
                }),
            )
        })
        .collect();

    Ok(Some(MediaFlowUrls {
        m3u,
        epg,
        server: proxy,
        default,
        auths,
    }))
}

/// `getXtreamInfo()`'s override: an alias's own login replaces the owner's.
fn alias_login(playlist: &Playlist) -> Option<Credentials> {
    let (username, password) = playlist.alias.as_ref()?.auth_object()?;
    Some(Credentials { username, password })
}

/// The source's own user agent (only standard playlists have one).
async fn user_agent(playlist: &Playlist) -> laravel::Result<String> {
    if playlist.kind != Kind::Standard {
        return Ok(String::new());
    }
    let agent: Option<String> = db::table("playlists")
        .filter(col("id").eq(playlist.id))
        .value("user_agent")
        .await?
        .flatten();
    Ok(agent.unwrap_or_default())
}

fn base64(value: &str) -> String {
    crate::support::hash::base64_encode(value.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_the_proxy_login_as_php_does() {
        assert_eq!(
            base64("http://editor.test:alice:secret"),
            "aHR0cDovL2VkaXRvci50ZXN0OmFsaWNlOnNlY3JldA=="
        );
    }
}
