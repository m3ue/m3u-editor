//! The media libraries: Media Servers (`servers/`).

mod servers;

use laravel::prelude::*;

/// The domain's pages.
pub(super) fn routes(route: &mut Router) {
    route.get("/media-server-integrations", servers::index);
    route.post("/media-server-integrations/sync", servers::sync_selected);
    route.post("/media-server-integrations/reset", servers::reset_selected);
    route.delete("/media-server-integrations", servers::destroy_selected);
    route.delete("/media-server-integrations/{record}", servers::destroy);
    route.put("/media-server-integrations/{record}/flags", servers::flags);
    route.post("/media-server-integrations/{record}/sync", servers::sync);
    route.post("/media-server-integrations/{record}/reset", servers::reset);
    route.post("/media-server-integrations/{record}/flush", servers::flush);
    route.post("/media-server-integrations/{record}/test", servers::test);
    route.post(
        "/media-server-integrations/{record}/refresh-libraries",
        servers::refresh_libraries,
    );
    route.post(
        "/media-server-integrations/{record}/cleanup-duplicates",
        servers::cleanup_duplicates,
    );
    // make:resource adds routes above this line
}
