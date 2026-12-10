//! The panel's pages not ported yet: their paths redirect to the same page under `/prev`, so
//! bookmarks and links keep working while pages move over. The redirect passes through a
//! one-time hand-off, so the user is signed in to the panel too.

use laravel::auth::Auth;
use laravel::prelude::*;

use crate::http::response;
use crate::models::User;

/// The first path segment of every page of the editor's Filament panel (`php artisan
/// route:list`, `filament.admin.*`), less the ones the UI serves.
const PANEL_PATHS: &[&str] = &[
    "actor-filmography",
    "aed-profiles",
    "aliases",
    "assets",
    "backups",
    "browse-shows",
    "cached-downloads",
    "categories",
    "channel-scrubbers",
    "channels",
    "create-plugin",
    "custom-playlists",
    "devices",
    "download-queue",
    "dvr-recording-rules",
    "dvr-recordings",
    "dynamic-groups",
    "easy-editor",
    "epg-channels",
    "epg-maps",
    "epgs",
    "filament-spatie-backup",
    "groups",
    "log-viewer",
    "m3u-proxy-stream-monitor",
    "media-server-integrations",
    "merged-epgs",
    "merged-playlists",
    "networks",
    "personal-access-tokens",
    "playlist-auths",
    "playlist-viewers",
    "playlists",
    "plugin-install-reviews",
    "plugins",
    "plugins-dashboard",
    "post-processes",
    "profile",
    "queue-monitor",
    "release-logs",
    "series",
    "series-dynamic-groups",
    "settings",
    "sports-games",
    "stream-file-settings",
    "stream-profiles",
    "system-health",
    "users",
    "vod-dynamic-groups",
    "vod-groups",
    "vods",
    "watch-history",
    "watch-history-integrations",
];

/// The panel's pages, and the editor's own routes under their paths.
pub fn routes(route: &mut Router) {
    for path in PANEL_PATHS {
        route.get(&format!("/{path}"), to_panel);
        if *path == "series" {
            // `/series/{username}/{password}/{stream}` is the Xtream series stream: the panel's
            // series pages are at most two segments deeper
            route.get("/series/{record}", to_panel);
            route.get("/series/{record}/{page}", to_panel);
        } else {
            route.get(&format!("/{path}/{{*rest}}"), to_panel);
        }
    }
}

/// Redirects a signed-in user to the page in the panel, through a hand-off that signs them in
/// there too; guests sign in first. The editor's own routes under these paths (a preview, EPG
/// and network files), open to anyone, go back to PHP as they are.
async fn to_panel(auth: Auth<User>, request: Request) -> laravel::Result<Response> {
    let path = request.uri().path();
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let editor_route = matches!(
        segments.as_slice(),
        ["assets", _, "preview"] | ["epgs", _, "epg.xml"] | ["networks", _, "epg.xml" | "playlist.m3u"]
    );
    if editor_route {
        return Ok(response::editor(&request));
    }
    let page = match request.uri().query() {
        Some(query) if !query.is_empty() => format!("{path}?{query}"),
        _ => path.to_owned(),
    };
    let Some(user) = auth.user().await? else {
        if !crate::config::redirect_guest_to_login() {
            return Ok(Redirect::to("/not-found").into_response());
        }
        // What `Authenticate` does (its error isn't public): sign in, then come back here
        request.session()?.put("url.intended", &page);
        return Ok(Redirect::to(format!("/{}", crate::config::login_path())).into_response());
    };
    let target = format!("/prev{page}");
    let token = super::auth::handoff_token(user.id).await;
    Ok(Redirect::to(format!(
        "/prev/handoff/{token}?to={}",
        crate::support::url::rawurlencode(&target)
    ))
    .into_response())
}
