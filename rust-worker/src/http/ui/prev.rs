//! The panel's pages not ported yet: their paths redirect to the same page under `/prev`, so
//! bookmarks and links keep working while pages move over.

use laravel::prelude::*;

use crate::http::response;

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

/// Redirects to the page in the panel. The editor's own routes under these paths (a preview,
/// EPG and network files, series streams) go back to PHP as they are.
async fn to_panel(request: Request) -> Response {
    let path = request.uri().path();
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let editor_route = matches!(
        segments.as_slice(),
        ["assets", _, "preview"] | ["epgs", _, "epg.xml"] | ["networks", _, "epg.xml" | "playlist.m3u"]
    );
    if editor_route {
        return response::editor(&request);
    }
    let target = match request.uri().query() {
        Some(query) if !query.is_empty() => format!("/prev{path}?{query}"),
        _ => format!("/prev{path}"),
    };
    Redirect::to(target).into_response()
}
