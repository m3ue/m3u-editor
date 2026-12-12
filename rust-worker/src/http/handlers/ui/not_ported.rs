//! The editor's pages the UI doesn't have yet: their paths (the old Filament panel's) show
//! that the page isn't available yet, rather than falling through to the Xtream stream route
//! (`/{username}/{password}/{id}`), which would answer a page like `/networks/5/edit`.

use laravel::auth::Auth;
use laravel::prelude::*;
use laravel_rust_wayfinder::Page;

use crate::http::response;
use crate::models::User;

/// The paths whose list page the UI serves (`make:resource` adds them). Their other pages
/// (create, edit, view) and the editor's routes under them stay here.
const PORTED: &[&str] = &[
    "actor-filmography",
    "aed-profiles",
    "aliases",
    "assets",
    "browse-shows",
    "cached-downloads",
    "categories",
    "channel-scrubbers",
    "channels",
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
    "post-processes",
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

/// The ported paths whose record page (`/{path}/{record}`, Filament's view page) the UI serves too.
const RECORD_PORTED: &[&str] = &[
    "channel-scrubbers",
    "custom-playlists",
    "dvr-recordings",
    "dynamic-groups",
    "epg-maps",
    "epgs",
    "merged-epgs",
    "merged-playlists",
    "playlist-viewers",
    "playlists",
    "series",
    "vods",
    "watch-history",
];

/// The first path segment of every page of the editor's Filament panel (`php artisan
/// route:list`, `filament.admin.*`), less the ones the UI serves in full.
const PANEL_PATHS: &[&str] = &[
    "actor-filmography",
    "aed-profiles",
    "aliases",
    "assets",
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

/// The pages not ported yet, and the editor's own routes under their paths. A record's pages
/// are `{record}` routes, the parameter `make:resource`'s routes use too, so a resource's
/// `/{path}/{record}` routes and these share their paths.
pub fn routes(route: &mut Router) {
    for path in PANEL_PATHS {
        if !PORTED.contains(path) {
            route.get(&format!("/{path}"), show);
        }
        if !RECORD_PORTED.contains(path) {
            route.get(&format!("/{path}/{{record}}"), show);
        }
        if *path == "series" {
            // `/series/{username}/{password}/{stream}` is the Xtream series stream: the panel's
            // series pages are at most two segments deeper
            route.get("/series/{record}/{page}", show);
        } else {
            route.get(&format!("/{path}/{{record}}/{{*rest}}"), show);
        }
    }
}

/// A page the UI doesn't have yet.
#[derive(Page)]
#[page("NotPorted")]
pub struct NotPorted {}

/// Shows a signed-in user that the page isn't available yet; guests sign in first. The editor's
/// own routes under these paths (a preview, EPG and network files), open to anyone, go back to
/// PHP as they are.
async fn show(auth: Auth<User>, request: Request) -> laravel::Result<Response> {
    let path = request.uri().path();
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let editor_route = matches!(
        segments.as_slice(),
        ["epgs", _, "epg.xml"] | ["networks", _, "epg.xml" | "playlist.m3u"]
    );
    if editor_route {
        return Ok(response::editor(&request));
    }
    if auth.user().await?.is_none() {
        if !crate::config::redirect_guest_to_login() {
            return Ok(Redirect::to("/not-found").into_response());
        }
        let page = match request.uri().query() {
            Some(query) if !query.is_empty() => format!("{path}?{query}"),
            _ => path.to_owned(),
        };
        // What `Authenticate` does (its error isn't public): sign in, then come back here
        request.session()?.put("url.intended", &page);
        return Ok(Redirect::to(format!("/{}", crate::config::login_path())).into_response());
    }
    Ok(NotPorted {}.render().into_response())
}
