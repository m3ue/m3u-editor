//! The playlists' content: Groups and VOD Groups (`groups/`), Categories (`categories/`), Live
//! Channels (`channels/`), VOD (`vods/`), Series (`series/`) and their Dynamic Groups
//! (`dynamic_groups/`), with the Find & Replace forms, the "Add to" actions (custom playlist,
//! bouquet), Merge Same ID and the TMDB actions the content tables share (`find_replace`,
//! `add_to`, `merge`, `tmdb`).

pub(super) mod actor_filmography;
mod add_to;
pub(super) mod cached_downloads;
mod categories;
pub(super) mod channels;
pub(super) mod custom_playlist;
pub(super) mod detail;
pub(super) mod dynamic_groups;
mod easy_editor;
pub(super) mod find_replace;
mod groups;
mod import_export;
pub(super) mod merge;
pub(super) mod selection;
pub(super) mod series;
pub(crate) mod tmdb;
pub(super) mod vods;

use super::gate::{Section, any_user, gate};
use laravel::prelude::*;

use crate::http::access::OpenTo;

/// The content pages.
pub(super) fn routes(route: &mut Router) {
    route
        .open_to(gate(Section::CachedDownloads))
        .group(cached_downloads::routes);
    route.open_to(any_user()).group(any_users_routes);
    // make:resource adds routes above this line
}

fn any_users_routes(route: &mut Router) {
    actor_filmography::routes(route);
    detail::routes(route);
    dynamic_groups::routes(route);
    easy_editor::routes(route);
    route.get("/tmdb/search", tmdb::search);
    route.middleware(selection::timeout()).group(bulk_routes);
    route.get("/channels", channels::index);
    route.post("/channels/import", import_export::import_live);
    route.get("/channels/export", import_export::export_live);
    route.post("/channels/merge", channels::merge);
    route.post("/channels/unmerge", channels::unmerge);
    route.post("/channels/find-replace-reset", channels::find_replace_reset);
    route.get(
        "/channels/custom-playlist-categories",
        channels::actions::custom_playlist_categories,
    );
    route.get("/channels/move-groups", channels::actions::move_groups);
    route.get("/channels/failover-masters", channels::actions::failover_masters);
    route.get("/series", series::index);
    route.post("/series/add", series::add::add);
    route.get("/series/add/categories", series::add::categories);
    route.get("/series/add/series", series::add::series);
    route.post("/series/merge", series::merge);
    route.post("/series/unmerge", series::unmerge);
    route.post("/series/process-metadata", series::process_metadata);
    route.post("/series/fetch-tmdb", series::fetch_tmdb);
    route.post("/series/sync-strm", series::sync_strm);
    route.post("/series/sort-date", series::sort_date);
    route.post("/series/find-replace", series::find_replace);
    route.get("/series/search", series::search);
    route.get(
        "/series/custom-playlist-categories",
        categories::actions::custom_playlist_categories,
    );
    route.get("/series/move-targets", series::actions::move_targets);
    route.get("/series/{record}/move-targets", series::actions::series_move_targets);
    route.post("/series/{record}/move", series::actions::move_one);
    route.post("/series/{record}/fetch-tmdb", series::actions::fetch_tmdb);
    route.post("/series/{record}/process", series::actions::process);
    route.post("/series/{record}/sync-strm", series::actions::sync_strm);
    route.post("/series/{record}/probe", series::actions::probe);
    route.post("/series/{record}/cache-all", series::actions::cache_all);
    route.post("/series/{record}/manual-tmdb", series::actions::manual_tmdb);
    route.post("/series/{record}/cache-seasons", series::actions::cache_seasons);
    route.delete("/series/{record}", series::actions::destroy);
    route.get("/series/{record}/edit", series::form::edit);
    route.post("/episodes/enable", series::episodes::enable);
    route.post("/episodes/disable", series::episodes::disable);
    route.post("/episodes/enable-probing", series::episodes::enable_probing);
    route.post("/episodes/disable-probing", series::episodes::disable_probing);
    route.post("/episodes/probe", series::episodes::probe);
    route.post("/episodes/cache-now", series::episodes::cache_selected);
    route.post("/episodes/{record}/cache-now", series::episodes::cache_now);
    route.post("/episodes/{record}/rescan", series::episodes::rescan);
    route.get("/episodes/{record}/streams", series::episodes::streams);
    route.put("/episodes/{record}/flags", series::episodes::flags);
    route.put("/series/{record}", series::form::update);
    route.get("/series/{record}/failover-series", series::form::failover_series);
    route.post("/series/{record}/fetch-metadata", series::form::fetch_metadata);
    route.post("/series/{record}/enable-episodes", series::form::enable_episodes);
    route.post("/series/{record}/disable-episodes", series::form::disable_episodes);
    route.put("/series/{record}/cells", series::cells);
    route.put("/series/{record}/flags", series::flags);
    route.get("/vods", vods::index);
    route.post("/vods/import", import_export::import_vod);
    route.get("/vods/export", import_export::export_vod);
    route.post("/vods/merge", vods::merge);
    route.post("/vods/unmerge", vods::unmerge);
    route.post("/vods/process-metadata", vods::process_metadata);
    route.post("/vods/fetch-tmdb", vods::fetch_tmdb);
    route.post("/vods/sync-strm", vods::sync_strm);
    route.post("/vods/sort-release-date", vods::sort_release_date);
    route.get(
        "/vods/custom-playlist-categories",
        channels::actions::vod_custom_playlist_categories,
    );
    route.get("/vods/move-groups", channels::actions::vod_move_groups);
    route.get("/vods/failover-masters", channels::actions::failover_masters);
    route.post("/vods/find-replace-reset", channels::find_replace_reset);
    route.delete("/vods/{record}", vods::actions::destroy);
    route.post("/vods/{record}/fetch-tmdb", vods::actions::fetch_tmdb);
    route.post("/vods/{record}/process-metadata", vods::actions::process);
    route.post("/vods/{record}/sync-strm", vods::actions::sync);
    route.post("/vods/{record}/probe", vods::actions::probe);
    route.post("/vods/{record}/cache-now", vods::actions::cache_now);
    route.post("/vods/{record}/manual-tmdb", vods::actions::manual_tmdb);
    route.get("/vods/create", vods::form::create);
    route.post("/vods", vods::form::store);
    route.get("/vods/{record}/edit", vods::form::edit);
    route.put("/vods/{record}", vods::form::update);
    route.get("/vods/{record}/groups", vods::form::groups);
    route.get("/vods/{record}/epg-channels", channels::form::epg_channels);
    route.get("/vods/{record}/failover-channels", vods::form::failover_channels);
    route.put("/vods/{record}/cells", vods::cells);
    route.put("/vods/{record}/flags", vods::flags);
    route.put("/vods/{record}/logo-type", vods::logo_type);
    route.get("/channels/create", channels::form::create);
    route.post("/channels", channels::form::store);
    route.get("/channels/{record}", channels::view::show);
    route.post("/channels/{record}/probe", channels::view::probe);
    route.get("/channels/{record}/edit", channels::form::edit);
    route.put("/channels/{record}", channels::form::update);
    route.delete("/channels/{record}", channels::form::destroy);
    route.get("/channels/{record}/groups", channels::form::groups);
    route.get("/channels/{record}/epg-channels", channels::form::epg_channels);
    route.get("/channels/{record}/catchup-channels", channels::form::catchup_channels);
    route.get(
        "/channels/{record}/failover-channels",
        channels::form::failover_channels,
    );
    route.put("/channels/{record}/cells", channels::cells);
    route.put("/channels/{record}/flags", channels::flags);
    route.put("/channels/{record}/logo-type", channels::logo_type);
    route.get("/groups", groups::index);
    route.post("/groups", groups::store);
    route.post("/groups/merged", groups::store_merged);
    route.get("/groups/move-targets", groups::move_targets);
    route.post("/groups/move", groups::move_selected);
    route.post("/groups/reorder", groups::reorder);
    route.post("/groups/stream-profile", groups::stream_profile_selected);
    route.post("/groups/recount", groups::recount_selected);
    route.post("/groups/enable-channels", groups::enable_channels_selected);
    route.post("/groups/disable-channels", groups::disable_channels_selected);
    route.post("/groups/enable", groups::enable_selected);
    route.post("/groups/disable", groups::disable_selected);
    route.post("/groups/find-replace", groups::find_replace);
    route.post("/groups/find-replace-reset", groups::find_replace_reset);
    route.get(
        "/groups/custom-playlist-categories",
        groups::actions::custom_playlist_categories_live,
    );
    route.post(
        "/groups/custom-playlist",
        groups::actions::custom_playlist_selected_live,
    );
    route.post("/groups/bouquet", groups::actions::bouquet_selected_live);
    route.post("/groups/merged-group", groups::actions::add_to_merged_group_live);
    route.delete("/groups/{record}", groups::destroy);
    route.get("/groups/{record}/edit", groups::form::edit);
    route.put("/groups/{record}", groups::form::update);
    route.post("/groups/detach", groups::form::detach_selected_live);
    route.post("/groups/{record}/detach", groups::form::detach_live);
    route.put("/groups/{record}/cells", groups::cells);
    route.put("/groups/{record}/flags", groups::flags);
    route.get("/groups/{record}/move-targets", groups::group_move_targets);
    route.post("/groups/{record}/move", groups::move_group);
    route.post("/groups/{record}/stream-profile", groups::stream_profile);
    route.post("/groups/{record}/recount", groups::recount);
    route.post("/groups/{record}/sort", groups::sort);
    route.post("/groups/{record}/reorder", groups::form::reorder);
    route.post("/groups/{record}/enable-channels", groups::enable_channels);
    route.post("/groups/{record}/disable-channels", groups::disable_channels);
    route.post(
        "/groups/{record}/custom-playlist",
        groups::actions::custom_playlist_live,
    );
    route.post("/groups/{record}/bouquet", groups::actions::bouquet_live);
    route.post("/groups/{record}/children", groups::actions::manage_children_live);
    route.post("/groups/{record}/children-table", groups::actions::children_table_live);
    route.post("/groups/{record}/merge", groups::actions::merge_group);
    route.post("/groups/{record}/unmerge", groups::actions::unmerge_group);
    route.get("/vod-groups", groups::vod_index);
    route.post("/vod-groups", groups::vod_store);
    route.post("/vod-groups/merged", groups::vod_store_merged);
    route.get("/vod-groups/move-targets", groups::vod_move_targets);
    route.post("/vod-groups/move", groups::vod_move_selected);
    route.post("/vod-groups/reorder", groups::vod_reorder);
    route.post("/vod-groups/stream-profile", groups::vod_stream_profile_selected);
    route.post("/vod-groups/recount", groups::vod_recount_selected);
    route.post("/vod-groups/sort-release-date", groups::vod_sort_release_date_selected);
    route.post("/vod-groups/enable-channels", groups::vod_enable_channels_selected);
    route.post("/vod-groups/disable-channels", groups::vod_disable_channels_selected);
    route.post("/vod-groups/enable", groups::vod_enable_selected);
    route.post("/vod-groups/disable", groups::vod_disable_selected);
    route.post("/vod-groups/find-replace", groups::vod_find_replace);
    route.post("/vod-groups/find-replace-reset", groups::vod_find_replace_reset);
    route.get(
        "/vod-groups/custom-playlist-categories",
        groups::actions::custom_playlist_categories_vod,
    );
    route.post(
        "/vod-groups/custom-playlist",
        groups::actions::custom_playlist_selected_vod,
    );
    route.post("/vod-groups/bouquet", groups::actions::bouquet_selected_vod);
    route.post("/vod-groups/merged-group", groups::actions::add_to_merged_group_vod);
    route.delete("/vod-groups/{record}", groups::vod_destroy);
    route.get("/vod-groups/{record}/edit", groups::form::vod_edit);
    route.put("/vod-groups/{record}", groups::form::vod_update);
    route.post("/vod-groups/detach", groups::form::vod_detach_selected);
    route.post("/vod-groups/{record}/detach", groups::form::vod_detach);
    route.put("/vod-groups/{record}/cells", groups::vod_cells);
    route.put("/vod-groups/{record}/flags", groups::vod_flags);
    route.get("/vod-groups/{record}/move-targets", groups::vod_group_move_targets);
    route.post("/vod-groups/{record}/move", groups::vod_move_group);
    route.post("/vod-groups/{record}/stream-profile", groups::vod_stream_profile);
    route.post("/vod-groups/{record}/recount", groups::vod_recount);
    route.post("/vod-groups/{record}/sort", groups::vod_sort);
    route.post("/vod-groups/{record}/reorder", groups::form::vod_reorder);
    route.post("/vod-groups/{record}/sort-release-date", groups::vod_sort_release_date);
    route.post("/vod-groups/{record}/enable-channels", groups::vod_enable_channels);
    route.post("/vod-groups/{record}/disable-channels", groups::vod_disable_channels);
    route.post(
        "/vod-groups/{record}/custom-playlist",
        groups::actions::custom_playlist_vod,
    );
    route.post("/vod-groups/{record}/bouquet", groups::actions::bouquet_vod);
    route.post("/vod-groups/{record}/children", groups::actions::manage_children_vod);
    route.post(
        "/vod-groups/{record}/children-table",
        groups::actions::children_table_vod,
    );
    route.post("/vod-groups/process-metadata", groups::vod::process_selected);
    route.post("/vod-groups/fetch-tmdb", groups::vod::fetch_tmdb_selected);
    route.post("/vod-groups/reclassify", groups::vod::reclassify_selected);
    route.post("/vod-groups/sync-strm", groups::vod::sync_strm_selected);
    route.post("/vod-groups/{record}/process-metadata", groups::vod::process_one);
    route.post("/vod-groups/{record}/fetch-tmdb", groups::vod::fetch_tmdb_one);
    route.post("/vod-groups/{record}/reclassify", groups::vod::reclassify_one);
    route.post("/vod-groups/{record}/sync-strm", groups::vod::sync_strm_one);
    route.get("/categories", categories::index);
    route.post("/categories/merged", categories::store_merged);
    route.get("/categories/move-targets", categories::actions::move_targets);
    route.post("/categories/move", categories::actions::move_selected);
    route.post("/categories/reorder", categories::reorder);
    route.post(
        "/categories/merged-category",
        categories::actions::add_to_merged_category,
    );
    route.post("/categories/sort-date", categories::actions::sort_date_selected);
    route.post("/categories/reclassify", categories::actions::reclassify_selected);
    route.post("/categories/process", categories::actions::process_selected);
    route.post("/categories/fetch-tmdb", categories::actions::fetch_tmdb_selected);
    route.post("/categories/sync-strm", categories::actions::sync_strm_selected);
    route.post("/categories/enable-series", categories::actions::enable_series_selected);
    route.post(
        "/categories/disable-series",
        categories::actions::disable_series_selected,
    );
    route.post("/categories/enable", categories::enable_selected);
    route.post("/categories/disable", categories::disable_selected);
    route.post("/categories/find-replace", categories::find_replace);
    route.post("/categories/find-replace-reset", categories::find_replace_reset);
    route.get(
        "/categories/custom-playlist-categories",
        categories::actions::custom_playlist_categories,
    );
    route.post(
        "/categories/custom-playlist",
        categories::actions::custom_playlist_selected,
    );
    route.post("/categories/bouquet", categories::actions::bouquet_selected);
    route.post("/categories/detach", categories::form::detach_selected);
    route.get("/categories/{record}/edit", categories::form::edit);
    route.put("/categories/{record}", categories::form::update);
    route.post("/categories/{record}/detach", categories::form::detach_one);
    route.post("/categories/{record}/reorder", categories::form::reorder);
    route.put("/categories/{record}/cells", categories::cells);
    route.put("/categories/{record}/flags", categories::flags);
    route.get(
        "/categories/{record}/move-targets",
        categories::actions::category_move_targets,
    );
    route.post("/categories/{record}/move", categories::actions::move_one);
    route.post("/categories/{record}/sort-date", categories::actions::sort_date_one);
    route.post("/categories/{record}/reclassify", categories::actions::reclassify_one);
    route.post("/categories/{record}/process", categories::actions::process_one);
    route.post("/categories/{record}/fetch-tmdb", categories::actions::fetch_tmdb_one);
    route.post("/categories/{record}/sync-strm", categories::actions::sync_strm_one);
    route.post(
        "/categories/{record}/enable-series",
        categories::actions::enable_series_one,
    );
    route.post(
        "/categories/{record}/disable-series",
        categories::actions::disable_series_one,
    );
    route.post(
        "/categories/{record}/custom-playlist",
        categories::actions::custom_playlist_one,
    );
    route.post("/categories/{record}/bouquet", categories::actions::bouquet_one);
    route.post("/categories/{record}/children", categories::actions::manage_children);
    route.post(
        "/categories/{record}/children-table",
        categories::actions::children_table,
    );
}

/// The Live Channels', VOD's and Series' bulk actions, which a Select all may send a provider's
/// every row.
fn bulk_routes(route: &mut Router) {
    route.post("/channels/find-replace", channels::find_replace);
    route.post("/channels/custom-playlist", channels::actions::custom_playlist);
    route.post("/channels/move", channels::actions::move_selected);
    route.post("/channels/recount", channels::actions::recount);
    route.post("/channels/preferred-logo", channels::actions::preferred_logo);
    route.post("/channels/logo-override", channels::actions::logo_override);
    route.post("/channels/refresh-logo-cache", channels::actions::refresh_logo_cache);
    route.post("/channels/map", channels::actions::map);
    route.post("/channels/unmap", channels::actions::unmap);
    route.post("/channels/enable-epg-mapping", channels::actions::enable_epg_mapping);
    route.post("/channels/disable-epg-mapping", channels::actions::disable_epg_mapping);
    route.post("/channels/aed-profile", channels::actions::aed_profile);
    route.post("/channels/remove-aed-profile", channels::actions::remove_aed_profile);
    route.post("/channels/timeshift", channels::actions::timeshift);
    route.post("/channels/epg-shift", channels::actions::epg_shift);
    route.post("/channels/tvg-id", channels::actions::tvg_id);
    route.post("/channels/stream-profile", channels::actions::stream_profile);
    route.post("/channels/tvg-type", channels::actions::tvg_type);
    route.post("/channels/enable-merge", channels::actions::enable_merge);
    route.post("/channels/disable-merge", channels::actions::disable_merge);
    route.post("/channels/failover", channels::actions::failover);
    route.post("/channels/enable-probing", channels::actions::enable_probing);
    route.post("/channels/disable-probing", channels::actions::disable_probing);
    route.post("/channels/probe", channels::actions::probe);
    route.post("/channels/enable", channels::actions::enable);
    route.post("/channels/disable", channels::actions::disable);
    route.post("/series/custom-playlist", series::actions::custom_playlist);
    route.post("/series/move", series::actions::move_selected);
    route.post("/series/poster", series::actions::poster);
    route.post("/series/refresh-poster-cache", series::actions::refresh_poster_cache);
    route.post("/series/process", series::actions::process_selected);
    route.post("/series/fetch-tmdb-selected", series::actions::fetch_tmdb_selected);
    route.post("/series/sync-strm-selected", series::actions::sync_strm_selected);
    route.post("/series/find-replace-selected", series::actions::find_replace_selected);
    route.post("/series/enable-probing", series::actions::enable_probing);
    route.post("/series/disable-probing", series::actions::disable_probing);
    route.post("/series/probe", series::actions::probe_selected);
    route.post("/series/cache-all", series::actions::cache_all_selected);
    route.post("/series/enable", series::actions::enable);
    route.post("/series/disable", series::actions::disable);
    route.delete("/series", series::actions::destroy_selected);
    route.post("/vods/cache-now", vods::actions::cache_now_selected);
    route.post("/vods/custom-playlist", channels::actions::custom_playlist);
    route.post("/vods/move", channels::actions::move_selected);
    route.post("/vods/recount", channels::actions::recount);
    route.post("/vods/preferred-logo", channels::actions::preferred_logo);
    route.post("/vods/logo-override", channels::actions::logo_override);
    route.post("/vods/refresh-logo-cache", channels::actions::refresh_logo_cache);
    route.post("/vods/stream-profile", channels::actions::stream_profile);
    route.post("/vods/enable-merge", channels::actions::enable_merge);
    route.post("/vods/disable-merge", channels::actions::disable_merge);
    route.post("/vods/failover", channels::actions::failover);
    route.post("/vods/enable-probing", channels::actions::enable_probing);
    route.post("/vods/disable-probing", channels::actions::disable_probing);
    route.post("/vods/probe", channels::actions::probe);
    route.post("/vods/enable", channels::actions::enable);
    route.post("/vods/disable", channels::actions::disable);
    route.post("/vods/find-replace", channels::find_replace);
    route.post("/vods/process-metadata-selected", vods::actions::process_selected);
    route.post("/vods/fetch-tmdb-selected", vods::actions::fetch_tmdb_selected);
    route.post("/vods/sync-strm-selected", vods::actions::sync_selected);
    route.delete("/vods", vods::actions::destroy_selected);
}
