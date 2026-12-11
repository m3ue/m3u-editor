//! The playlists' content: Groups and VOD Groups (`groups/`), with the Find & Replace forms, the
//! "Add to" actions (custom playlist, bouquet), Merge Same ID and the TMDB actions the content
//! tables share (`find_replace`, `add_to`, `merge`, `tmdb`).

mod add_to;
pub(super) mod find_replace;
mod groups;
pub(super) mod merge;
mod tmdb;

use laravel::prelude::*;

/// The content pages.
pub(super) fn routes(route: &mut Router) {
    route.get("/groups", groups::index);
    route.post("/groups", groups::store);
    route.post("/groups/merged", groups::store_merged);
    route.get("/groups/move-targets", groups::move_targets);
    route.post("/groups/move", groups::move_selected);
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
    route.put("/groups/{record}/cells", groups::cells);
    route.put("/groups/{record}/flags", groups::flags);
    route.get("/groups/{record}/move-targets", groups::group_move_targets);
    route.post("/groups/{record}/move", groups::move_group);
    route.post("/groups/{record}/stream-profile", groups::stream_profile);
    route.post("/groups/{record}/recount", groups::recount);
    route.post("/groups/{record}/sort", groups::sort);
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
    route.put("/vod-groups/{record}/cells", groups::vod_cells);
    route.put("/vod-groups/{record}/flags", groups::vod_flags);
    route.get("/vod-groups/{record}/move-targets", groups::vod_group_move_targets);
    route.post("/vod-groups/{record}/move", groups::vod_move_group);
    route.post("/vod-groups/{record}/stream-profile", groups::vod_stream_profile);
    route.post("/vod-groups/{record}/recount", groups::vod_recount);
    route.post("/vod-groups/{record}/sort", groups::vod_sort);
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
    // make:resource adds routes above this line
}
