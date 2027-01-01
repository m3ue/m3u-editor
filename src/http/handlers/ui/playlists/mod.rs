//! The playlists' pages: Sources (`sources`, with their form, its tabs and Migrate Provider), Stream
//! File Settings (`stream_file_settings`), and what the playlist forms share (`default_auth`,
//! `tabs`).

pub(crate) mod aliases;
pub(crate) mod auths;
pub(crate) mod combined;
pub(in crate::http::handlers::ui) mod custom;
pub(crate) mod default_auth;
mod merged;
pub(in crate::http::handlers::ui) mod sources;
pub(super) mod sports;
pub(super) mod stream_file_settings;
mod tabs;
mod view;
mod viewers;

use super::gate::{Section, any_user, gate};
use super::uploads;
use laravel::http::middleware::LimitUploads;
use laravel::prelude::*;

use crate::http::access::OpenTo;

/// The playlists' pages.
pub(super) fn routes(route: &mut Router, upload_limit: LimitUploads) {
    route.open_to(gate(Section::Sports)).group(sports::routes);
    route
        .open_to(gate(Section::StreamFileSettings))
        .group(stream_file_settings::routes);
    route
        .open_to(any_user())
        .group(|route| any_users_routes(route, upload_limit));
    // make:resource adds routes above this line
}

fn any_users_routes(route: &mut Router, upload_limit: LimitUploads) {
    route.get("/playlists", sources::index);
    route.post("/playlists/process", sources::process_selected);
    route.post("/playlists/reset", sources::reset_selected);
    route.delete("/playlists", sources::destroy_selected);
    route.delete("/playlists/{record}", sources::destroy);
    route.put("/playlists/{record}/flags", sources::flags);
    route.post("/playlists/{record}/process", sources::process);
    route.post("/playlists/{record}/reset", sources::reset);
    route.post("/playlists/{record}/reset-processing", sources::reset_processing);
    route.post("/playlists/{record}/process-series", sources::process_series);
    route.post("/playlists/{record}/process-vod", sources::process_vod);
    route.post("/playlists/{record}/fetch-tmdb-series", sources::fetch_tmdb_series);
    route.post("/playlists/{record}/fetch-tmdb-vod", sources::fetch_tmdb_vod);
    route.post(
        "/playlists/{record}/merge-with-local-media",
        sources::merge_with_local_media,
    );
    route.post("/playlists/{record}/duplicate", sources::duplicate);
    route.post("/playlists/{record}/copy-changes", sources::copy_changes);
    route.post("/playlists/{record}/purge-series", sources::purge_series);
    route.get("/playlists/{record}/links/{kind}", sources::link);
    route.get("/playlists/{record}/migrate-provider", sources::migrate_provider::show);
    route.post(
        "/playlists/{record}/migrate-provider/preview",
        sources::migrate_provider::preview,
    );
    route.post(
        "/playlists/{record}/migrate-provider/apply",
        sources::migrate_provider::apply,
    );
    route.post(
        "/playlists/{record}/migrate-provider/include",
        sources::migrate_provider::include,
    );
    route.post(
        "/playlists/{record}/migrate-provider/exclude",
        sources::migrate_provider::exclude,
    );
    route.get(
        "/playlists/{record}/migrate-provider/target-channels",
        sources::migrate_provider::target_channel_search,
    );
    route.put(
        "/playlists/{record}/migrate-provider/rows/{row}",
        sources::migrate_provider::update_row,
    );
    route.post(
        "/playlists/{record}/migrate-provider/rows/{row}/match",
        sources::migrate_provider::change_match,
    );
    route.get("/playlists/create", sources::form::create);
    route
        .post("/playlists", sources::form::store)
        .middleware(upload_limit)
        .middleware(uploads::timeout())
        .precognitive();
    sources::syncs::routes(route);
    sources::failover_review::routes(route);
    route.get("/playlists/{record}", sources::show);
    route.get("/playlists/{record}/streaming", sources::streaming);
    route.get("/playlists/{record}/edit", sources::form::edit);
    route
        .put("/playlists/{record}", sources::form::update)
        .middleware(upload_limit)
        .middleware(uploads::timeout());
    route.post("/playlists/{record}/test-xtream", sources::form::test_xtream);
    route.post(
        "/playlists/{record}/test-fallback-url",
        sources::form::test_fallback_url,
    );
    route.post(
        "/playlists/{record}/test-primary-profile",
        sources::form::test_primary_profile,
    );
    route.post("/playlists/{record}/test-profile", sources::form::test_profile);
    route.get(
        "/playlists/{record}/auto-add-channels",
        sources::processing::auto_add_channels,
    );
    route.post(
        "/playlists/{record}/source-groups/{kind}",
        sources::processing::source_groups,
    );
    route.post(
        "/playlists/{record}/source-categories",
        sources::processing::source_categories,
    );
    route.post(
        "/playlists/{record}/provider-timezone",
        sources::output::provider_timezone,
    );
    route.get(
        "/playlists/{record}/dynamic-groups/genres",
        sources::dynamic_groups::genres,
    );
    route.get(
        "/playlists/{record}/dynamic-groups/preview",
        sources::dynamic_groups::preview,
    );
    route.get(
        "/playlists/{record}/dynamic-groups/providers",
        sources::dynamic_groups::providers,
    );
    aliases::routes(route);
    auths::routes(route);
    custom::routes(route);
    merged::routes(route);
    viewers::routes(route);
}
