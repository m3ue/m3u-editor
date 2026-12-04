//! The HDHomeRun emulation a playlist offers (`PlaylistGenerateController::hdhr*`).

use laravel::http::Response;
use laravel::routing::Router;
use serde::Serialize;

use super::response::php_json;

pub(super) fn routes(router: &mut Router) {
    router.get("/{uuid}/hdhr/lineup_status.json", lineup_status);
    router.get("/{uuid}/hdhr/{username}/{password}/lineup_status.json", lineup_status);
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct LineupStatus {
    scan_in_progress: u8,
    scan_possible: u8,
    source: &'static str,
    source_list: [&'static str; 1],
}

/// `hdhrLineupStatus()`: the same answer for every playlist (it isn't even looked up).
async fn lineup_status() -> Response {
    php_json(
        200,
        &LineupStatus {
            scan_in_progress: 0,
            scan_possible: 1,
            source: "Cable",
            source_list: ["Cable"],
        },
    )
}
