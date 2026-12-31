//! The media libraries: Media Servers (`servers/`) and the Download Queue (`download_queue`).

pub(super) mod aio_profiles;
pub(super) mod arr;
pub(super) mod download_queue;
pub(super) mod request_content;
pub(crate) mod servers;

use super::gate::{Section, gate};
use laravel::prelude::*;

use crate::http::access::OpenTo;

/// The domain's pages.
pub(super) fn routes(route: &mut Router) {
    route
        .open_to(gate(Section::DownloadQueue))
        .group(download_queue::routes);
    route.open_to(gate(Section::AioProfiles)).group(aio_profiles::routes);
    route.open_to(gate(Section::Arr)).group(arr::routes);
    route
        .open_to(gate(Section::RequestContent))
        .group(request_content::routes);
    route.open_to(gate(Section::MediaServers)).group(servers_routes);
    // make:resource adds routes above this line
}

/// The Media Servers' own pages.
fn servers_routes(route: &mut Router) {
    route.get("/media-server-integrations", servers::index);
    servers::aio::routes(route);
    servers::emby::routes(route);
    servers::browse::routes(route);
    route
        .post("/media-server-integrations", servers::form::store)
        .precognitive();
    route.get("/media-server-integrations/create", servers::form::create);
    route.get("/media-server-integrations/{record}/edit", servers::form::edit);
    route.put("/media-server-integrations/{record}", servers::form::update);
    route.post(
        "/media-server-integrations/{record}/test-discover",
        servers::form::test_discover,
    );
    route.post(
        "/media-server-integrations/{record}/test-webdav",
        servers::form::test_webdav,
    );
    route.post(
        "/media-server-integrations/{record}/scan-local",
        servers::form::scan_local,
    );
    route.post(
        "/media-server-integrations/{record}/test-aiostreams",
        servers::form::test_aiostreams,
    );
    route.post(
        "/media-server-integrations/{record}/plex/add-tuner",
        servers::plex::add_tuner,
    );
    route.post(
        "/media-server-integrations/{record}/plex/remove-tuner",
        servers::plex::remove_tuner,
    );
    route.post(
        "/media-server-integrations/{record}/plex/remove-dvr",
        servers::plex::remove_dvr,
    );
    route.post(
        "/media-server-integrations/{record}/plex/refresh-guide",
        servers::plex::refresh_guide,
    );
    route.post(
        "/media-server-integrations/{record}/plex/force-sync",
        servers::plex::force_sync,
    );
    route.post(
        "/media-server-integrations/{record}/plex/scan-libraries",
        servers::plex::scan_libraries,
    );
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
}
