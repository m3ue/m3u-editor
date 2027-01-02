//! A playlist's actions (`App\Panel\Playlists\...`), on a playlist the caller has already
//! authorized: Sources' buttons and the panel API both run them. `now` is the request's
//! `freshTimestamp()`, as a `timestamp(0)` column stores it.

use laravel::db::{self, Values, col};
use laravel::model::update;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::json;

use crate::jobs::{DuplicatePlaylist, ProcessSeriesMetadata, ProcessVodMetadata, StartMediaServerSync};
use crate::models::{EpgMap, MediaServerIntegration, Playlist, Series, SyncRun};
use crate::playlist::duplicate::Options as DuplicateOptions;
use crate::playlist::sync_pipeline::{self, Started};
use crate::playlist::{copy_attributes, short_urls, sync_reset};
use crate::post_process;
use crate::support::app_time;
use crate::support::settings::GeneralSettings;

/// `ProcessPlaylists::MEDIA_SERVER_SOURCES`.
pub const MEDIA_SERVER_SOURCES: [&str; 4] = ["emby", "jellyfin", "plex", "aiostreams"];

/// Default sync schedule used when creating or saving a playlist without one.
pub const DEFAULT_SYNC_INTERVAL: &str = "0 0 * * *";

/// Remove a trailing slash from `xtream_config.url`, if present.
pub fn trim_xtream_url(config: &mut serde_json::Value) {
    if let Some(url) = config.get("url").and_then(serde_json::Value::as_str)
        && url.ends_with('/')
    {
        let trimmed = url.trim_end_matches('/').to_owned();
        config["url"] = json!(trimmed);
    }
}

/// What "Sync and Process" started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Processing {
    /// The playlist's import.
    Import,
    /// Its media server's sync.
    MediaServer,
}

/// `SyncPipelineService::cancelActiveRuns()`: the reset is recorded (so queued work stops),
/// and the playlist's running sync runs are cancelled.
async fn cancel_active_runs(playlist_id: i64, now: Timestamp) -> laravel::Result<()> {
    sync_reset::record_reset("Playlist", playlist_id).await?;
    update!(SyncRun::query().filter(col("playlist_id").eq(playlist_id) & col("status").eq("running")) {
        status: "cancelled".to_owned(),
        finished_at: Some(now),
        updated_at: Some(now),
    })
    .await?;
    Ok(())
}

/// The processing flags, all off. The array cast never finds them equal to what's stored
/// (jsonb orders keys by length), so Eloquent always writes them and touches `updated_at`.
fn idle() -> serde_json::Value {
    json!({"live_processing": false, "vod_processing": false, "series_processing": false})
}

/// "Reset status" (`ResetPlaylists`).
pub async fn reset(playlist: &Playlist, now: Timestamp) -> laravel::Result<()> {
    cancel_active_runs(playlist.id, now).await?;
    update!(Playlist::query().filter(Playlist::id.eq(playlist.id)) {
        status: "pending".to_owned(),
        processing: Some(idle()),
        progress: 0.0,
        series_progress: 0.0,
        vod_progress: 0.0,
        channels: 0,
        synced: None,
        errors: None,
        updated_at: Some(now),
    })
    .await?;
    Ok(())
}

/// "Reset Processing State" (`ResetPlaylistProcessing`).
pub async fn reset_processing(playlist: &Playlist, now: Timestamp) -> laravel::Result<()> {
    cancel_active_runs(playlist.id, now).await?;
    update!(Playlist::query().filter(Playlist::id.eq(playlist.id)) {
        processing: Some(idle()),
        updated_at: Some(now),
    })
    .await?;
    Ok(())
}

/// `$playlist->update([...])` of the columns that changed (`status` to processing, each
/// listed progress column and `resync_attempt` to 0), touching `updated_at` only then. An
/// uncast progress column compares as PHP's float text, so only 0 is unchanged.
async fn start_processing(
    playlist: &Playlist,
    progress_columns: &[&str],
    resync_attempt: Option<i16>,
    now: Timestamp,
) -> laravel::Result<()> {
    let mut values = Values::new();
    let mut dirty = false;
    if playlist.status != "processing" {
        values = values.set("status", "processing");
        dirty = true;
    }
    for column in progress_columns {
        let current = match *column {
            "progress" => playlist.progress,
            "vod_progress" => playlist.vod_progress,
            _ => playlist.series_progress,
        };
        if current != 0.0 {
            values = values.set(*column, 0.0);
            dirty = true;
        }
    }
    if resync_attempt.is_some_and(|attempt| attempt != 0) {
        values = values.set("resync_attempt", 0);
        dirty = true;
    }
    if dirty {
        Playlist::query()
            .filter(Playlist::id.eq(playlist.id))
            .update_values(values.set("updated_at", now))
            .await?;
    }
    Ok(())
}

/// "Sync and Process" (`ProcessPlaylists`): a media server playlist's library sync, else the
/// playlist's import.
pub async fn process(playlist: &Playlist, now: Timestamp) -> laravel::Result<Processing> {
    process_as(playlist, true, "manual_refresh", now).await
}

/// [`process`], with the import's `force` and the sync run's `trigger` (the API's sync).
pub async fn process_as(
    playlist: &Playlist,
    force: bool,
    trigger: &str,
    now: Timestamp,
) -> laravel::Result<Processing> {
    let (source_type, resync_attempt) = db::table("playlists")
        .select(["source_type", "resync_attempt"])
        .filter(col("id").eq(playlist.id))
        .first::<(Option<String>, i16)>()
        .await?
        .unwrap_or((None, 0));
    if source_type
        .as_deref()
        .is_some_and(|source| MEDIA_SERVER_SOURCES.contains(&source))
    {
        let integration = MediaServerIntegration::query()
            .filter(col("playlist_id").eq(playlist.id))
            .first()
            .await?;
        if let Some(integration) = integration {
            StartMediaServerSync {
                integration_id: integration.id,
            }
            .dispatch()
            .await?;
            return Ok(Processing::MediaServer);
        }
    }

    start_processing(playlist, &["progress", "vod_progress"], Some(resync_attempt), now).await?;
    // `$playlist->updated_at` after the update above
    let updated_at = Playlist::query()
        .filter(Playlist::id.eq(playlist.id))
        .value(Playlist::updated_at)
        .await?
        .flatten();
    let started = Started {
        playlist_id: playlist.id,
        user_id: playlist.user_id,
        updated_at,
        trigger,
    };
    let sync_run_id = sync_pipeline::start_import(&started, now).await?;
    crate::jobs::ProcessPlaylistImport {
        playlist_id: playlist.id,
        force,
        is_new: false,
        sync_run_id: Some(sync_run_id),
        queued_at: crate::support::app_time::instant().as_microsecond() as f64 / 1_000_000.0,
    }
    .dispatch()
    .await?;
    Ok(Processing::Import)
}

/// "Fetch Provider Series Metadata" (`ProcessPlaylistSeries`), or with `series` off, "Fetch
/// Provider VOD Metadata" (`ProcessPlaylistVod`): the playlist set processing, then the run.
pub async fn fetch_metadata(playlist: &Playlist, series: bool, overwrite: bool, now: Timestamp) -> laravel::Result<()> {
    let progress_column = if series { "series_progress" } else { "progress" };
    start_processing(playlist, &[progress_column], None, now).await?;
    if series {
        // `ProcessM3uImportSeries($playlist, force: true, overwriteExisting: ...)`
        ProcessSeriesMetadata {
            series_ids: None,
            playlist_id: Some(playlist.id),
            all_playlists: false,
            user_id: playlist.user_id,
            notify: true,
            overwrite_existing: overwrite,
            sync_stream_files: None,
            import: true,
        }
        .dispatch()
        .await?;
    } else {
        ProcessVodMetadata {
            channel_ids: None,
            playlist_id: Some(playlist.id),
            force: overwrite,
        }
        .dispatch()
        .await?;
    }
    Ok(())
}

/// "Duplicate" (`DuplicatePlaylists`): the copy queued, as the editor's `DuplicatePlaylist`
/// job would queue it.
pub async fn duplicate(playlist: &Playlist, name: String) -> laravel::Result<()> {
    DuplicatePlaylist {
        options: DuplicateOptions {
            playlist_id: playlist.id,
            name,
        },
        timezone: Some(GeneralSettings::load().await?.timezone_name()),
        context: json!({ "playlist_id": playlist.id }),
    }
    .dispatch()
    .await?;
    Ok(())
}

/// "Purge Series" (`PurgePlaylistSeries`): the playlist's `series()->delete()`, counted.
pub async fn purge_series(playlist: &Playlist) -> laravel::Result<u64> {
    Series::query()
        .filter(Series::playlist_id.eq(playlist.id))
        .delete()
        .await
}

/// The columns a list's switches change (`ToggleColumn`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flag {
    EnableProxy,
    AutoSync,
}

/// A switch flipped: `$playlist->update([$column => $value])`, as [`save`] saves it.
pub async fn set_flag(playlist: &Playlist, flag: Flag, value: bool, now: Timestamp) -> laravel::Result<()> {
    let mut after = playlist.clone();
    match flag {
        Flag::EnableProxy => after.enable_proxy = value,
        Flag::AutoSync => after.auto_sync = value,
    }
    save(playlist, &after, None, now).await
}

/// The columns the source form saves, passed to `$macro!($playlist, ...)`.
macro_rules! saved_columns {
    ($macro:ident, $playlist:expr) => {
        $macro!(
            $playlist,
            name,
            uuid,
            enable_proxy,
            url,
            uploads,
            xtream,
            xtream_fallback_urls,
            user_agent,
            disable_ssl_verification,
            profiles_enabled,
            bypass_provider_limits,
            enable_provider_affinity,
            profiles_redirect,
            profiles_redirect_poll_provider,
            profiles_redirect_cache_seconds,
            profiles_redirect_hold_seconds,
            auto_sync,
            sync_interval,
            xtream_config,
            short_urls_enabled,
            short_urls,
            backup_before_sync,
            auto_resync_on_failure,
            auto_resync_retries,
            default_auth_mode,
            default_auth_password,
            internal_auth_secret,
            import_prefs,
            auto_merge_config,
            auto_sync_to_custom_config,
            auto_merge_channels_enabled,
            auto_merge_deactivate_failover,
            url_find_replace_rules,
            find_replace_rules,
            channel_enable_rules,
            sort_alpha_config,
            enable_channels,
            enable_vod_channels,
            enable_series,
            auto_probe_streams,
            auto_probe_streams_only_unprobed,
            auto_probe_streams_include_disabled,
            auto_probe_vod_streams,
            auto_probe_vod_streams_only_unprobed,
            auto_probe_vod_streams_include_disabled,
            auto_probe_vod_streams_retry_failed_days,
            auto_probe_vod_streams_failure_threshold,
            auto_probe_series_scope,
            probe_use_batching,
            probe_timeout,
            auto_fetch_series_metadata,
            auto_sync_series_stream_files,
            include_series_in_m3u,
            preserve_series_metadata,
            auto_fetch_vod_metadata,
            auto_sync_vod_stream_files,
            include_vod_in_m3u,
            preserve_vod_metadata,
            prefer_media_server_sources,
            reclassify_vod_groups_to_tmdb_genres,
            reclassify_series_categories_to_tmdb_genres,
            dynamic_groups_config,
            aiostreams_integration_id,
            hdhr_enabled,
            m3u_enabled,
            xapi_enabled,
            xmltv_enabled,
            sync_logs_enabled,
            auto_sort,
            auto_sort_groups,
            auto_sort_categories,
            disable_catchup,
            disable_m3u_xtream_format,
            output_tvg_type,
            auto_channel_increment,
            force_channel_numbering,
            channel_start,
            sort_by_channel_number,
            enable_logo_proxy,
            streams,
            server_timezone,
            strict_live_ts,
            use_sticky_session,
            stream_profile_id,
            vod_stream_profile_id,
            custom_headers,
            share_cache_across_playlists,
            cache_retention_mode,
            cache_prefetch_episodes,
            cache_prefetch_keep_days,
            dummy_epg,
            id_channel_by,
            dummy_epg_category,
            dummy_epg_length,
            dummy_epg_days,
            dummy_epg_fallback_order,
            available_streams,
        )
    };
}

/// `$playlist->update(...)`: the columns `after` changes, saved with the model's `updating`
/// fixes (an empty interval becomes midnight, the Xtream URL loses a trailing slash, and the
/// short URLs are made or removed as their switch or the UUID changes, and a new default login
/// rotates the internal token), then its `updated` hooks (generated EPG map names follow a
/// rename, stored links follow the default login, then
/// `PlaylistListener::handlePlaylistUpdated()`). Nothing happens when nothing changed. New
/// short URLs point at `root` (the request's, as `route()` builds them), else `APP_URL`.
pub async fn save(before: &Playlist, after: &Playlist, root: Option<&str>, now: Timestamp) -> laravel::Result<()> {
    macro_rules! changed {
        ($after:expr, $($column:ident),* $(,)?) => {{
            let mut values = Values::new();
            let mut changed = Vec::new();
            $(
                if before.$column != $after.$column {
                    values = values.set(stringify!($column), $after.$column.clone());
                    changed.push(stringify!($column));
                }
            )*
            (values, changed)
        }};
    }
    macro_rules! columns {
        ($after:expr) => {
            saved_columns!(changed, $after)
        };
    }
    if columns!(after).1.is_empty() {
        return Ok(());
    }

    // `Playlist::updating`
    let mut after = after.clone();
    if after.sync_interval.is_empty() {
        after.sync_interval = DEFAULT_SYNC_INTERVAL.to_owned();
    }
    if let Some(config) = after.xtream_config.as_mut()
        && let Some(url) = config.get("url").and_then(serde_json::Value::as_str)
        && url.ends_with('/')
    {
        let trimmed = url.trim_end_matches('/').to_owned();
        config["url"] = json!(trimmed);
    }
    // `HasDefaultAuth`'s `saving`: a new default login rotates the internal token, so links
    // issued with the old one stop working
    if before.default_auth_mode != after.default_auth_mode
        || before.default_auth_password != after.default_auth_password
    {
        after.internal_auth_secret = Some(laravel::str::random(40));
    }
    let uuid_changed = before.uuid != after.uuid;
    if before.short_urls_enabled != after.short_urls_enabled || (uuid_changed && after.short_urls_enabled) {
        // `generateShortUrl()`. The hook removed the new UUID's short URLs on a new UUID,
        // which left the old UUID's behind; those are the ones to remove.
        if uuid_changed || !after.short_urls_enabled {
            short_urls::remove(&before.uuid).await?;
        }
        after.short_urls = if after.short_urls_enabled {
            let root = root.map_or_else(short_urls::app_url, str::to_owned);
            Some(short_urls::generate(&after.uuid, &root, app_time::column(now, &TimeZone::UTC)).await?)
        } else {
            None
        };
    }

    let (values, changed) = columns!(after);
    db::table("playlists")
        .filter(col("id").eq(before.id))
        .update(values.set("updated_at", now))
        .await?;

    crate::playlist::output::epg::clear_cache_for_output_change(
        "playlists",
        "playlist_id",
        before.id,
        &changed,
        &after.id_channel_by,
        after.force_channel_numbering,
    )
    .await?;
    // `Playlist::updated`: auto-generated EPG map names follow a rename
    if changed.contains(&"name") {
        let maps = EpgMap::query().filter(EpgMap::playlist_id.eq(before.id)).get().await?;
        for map in maps {
            // Only the EPG's name (`with('epg:id,name')`): an old EPG may have no UUID
            let Some(epg) = db::table("epgs")
                .filter(col("id").eq(map.epg_id))
                .value::<String>("name")
                .await?
            else {
                continue;
            };
            // `EpgMap::syncGeneratedName()`: only a name it generated itself (or none)
            let previous = format!("{epg} -> {} mapping", before.name);
            let renamed = format!("{epg} -> {} mapping", after.name);
            if (map.name.is_empty() || map.name == previous) && map.name != renamed {
                let mut map = map;
                update!(map {
                    name: renamed,
                    updated_at: Some(now)
                })
                .await?;
            }
        }
    }
    // `Playlist::updated`: media source matches are rebuilt (or cleared) when the toggle flips
    if changed.contains(&"prefer_media_server_sources") {
        crate::jobs::RunFollowUps {
            steps: vec![crate::playlist::follow_ups::FollowUp::MatchSources { playlist_id: before.id }],
        }
        .dispatch()
        .await?;
    }
    // `Playlist::updated`: stored links follow the default login (DVR VOD URLs re-signed,
    // STRM files rewritten with the new internal password)
    if changed.contains(&"default_auth_mode") || changed.contains(&"internal_auth_secret") {
        crate::dvr::library::refresh_stream_urls(before.id, now).await?;
        crate::playlist::follow_ups::strm_refresh(before.id).await?;
    }
    crate::playlist::profiles::playlist_updated(before.id).await
}

/// `Playlist::create(...)` from the source form: every saved column inserted, with the
/// model's `creating` fixes (an empty interval becomes midnight, the Xtream URL loses a
/// trailing slash). The `created` hooks are the caller's. Returns the new id.
pub async fn create(playlist: &Playlist, now: Timestamp) -> laravel::Result<i64> {
    let mut playlist = playlist.clone();
    if playlist.sync_interval.is_empty() {
        playlist.sync_interval = DEFAULT_SYNC_INTERVAL.to_owned();
    }
    if let Some(config) = playlist.xtream_config.as_mut() {
        trim_xtream_url(config);
    }
    macro_rules! every {
        ($playlist:expr, $($column:ident),* $(,)?) => {{
            let mut values = Values::new();
            $(values = values.set(stringify!($column), $playlist.$column.clone());)*
            values
        }};
    }
    let values = saved_columns!(every, playlist)
        .set("user_id", playlist.user_id)
        .set("status", playlist.status.as_str())
        .set("created_at", now)
        .set("updated_at", now);
    db::table("playlists").insert_get_id(values, "id").await
}

/// `Playlist::created`: the admin viewer (`$autoCreateAdminViewer`), then
/// `PlaylistListener::handlePlaylistCreated()`: a network's source is done (its content comes
/// from its networks); any other gets its primary profile when profiles are on, the first
/// import, then the `created` post processes.
pub async fn created(playlist_id: i64, now: Timestamp) -> laravel::Result<()> {
    let Some(playlist) = Playlist::query().find(playlist_id).await? else {
        return Ok(());
    };
    crate::models::PlaylistViewer::create_admin("playlist", playlist_id, now).await?;
    if playlist.is_network_playlist {
        db::table("playlists")
            .filter(col("id").eq(playlist_id))
            .update(Values::new().set("status", "completed").set("updated_at", now))
            .await?;
        return Ok(());
    }
    if playlist.profiles_enabled {
        crate::playlist::profiles::ensure_primary_profile(playlist_id).await?;
    }
    let started = Started {
        playlist_id,
        user_id: playlist.user_id,
        updated_at: playlist.updated_at,
        trigger: "playlist_created",
    };
    let sync_run_id = sync_pipeline::start_import(&started, now).await?;
    crate::jobs::ProcessPlaylistImport {
        playlist_id,
        force: false,
        is_new: true,
        sync_run_id: Some(sync_run_id),
        queued_at: app_time::instant().as_microsecond() as f64 / 1_000_000.0,
    }
    .dispatch()
    .await?;
    post_process::dispatch(
        post_process::Target {
            kind: post_process::Kind::Playlist,
            id: playlist_id,
            attributes: None,
        },
        "created",
        None,
    )
    .await
}

/// "Copy Changes"' choices.
pub struct CopyChoices {
    pub attributes: Vec<String>,
    pub all_attributes: bool,
    pub match_attributes: Vec<String>,
    pub create_missing_channels: bool,
    pub overwrite: bool,
}

/// "Copy Changes" (`CopyPlaylistChanges`): the source's channel attributes copied onto the
/// target's matching channels, queued as the editor's `CopyAttributesToPlaylist` job queued
/// it. False for a target without an owner.
pub async fn copy_changes(source: &Playlist, target: &Playlist, choices: &CopyChoices) -> laravel::Result<bool> {
    let Some(target_user_id) = target.user_id else {
        return Ok(false);
    };
    let mapping = if choices.all_attributes {
        copy_attributes::attribute_mapping(copy_attributes::ALL_ATTRIBUTES)
    } else {
        copy_attributes::attribute_mapping(&choices.attributes)
    };
    crate::jobs::CopyAttributesToPlaylist {
        options: copy_attributes::Options {
            source_id: source.id,
            target_id: target.id,
            target_user_id,
            mapping,
            match_attributes: choices.match_attributes.clone(),
            create_if_missing: choices.create_missing_channels,
            overwrite: choices.overwrite,
            migration: None,
        },
        timezone: Some(GeneralSettings::load().await?.timezone_name()),
        context: json!({ "source_id": source.id, "target_id": target.id, "migration_mode": false }),
    }
    .dispatch()
    .await?;
    Ok(true)
}

/// "Assigned Auths" saved (`afterStateUpdated()`): the auths no longer picked are unassigned
/// (`clearAssignment()`), and the newly picked are assigned here (`assignTo()`), leaving
/// any other playlist they had.
pub async fn assign_auths(playlist_id: i64, current: &[i64], picked: &[i64], now: Timestamp) -> laravel::Result<()> {
    assign_auths_to("playlist", playlist_id, current, picked, now).await
}

/// `assign_auths()` for a playlist of any kind, by its morph alias (`playlist`,
/// `custom_playlist`, `merged_playlist`).
pub async fn assign_auths_to(
    morph: &str,
    id: i64,
    current: &[i64],
    picked: &[i64],
    now: Timestamp,
) -> laravel::Result<()> {
    for auth in current.iter().filter(|auth| !picked.contains(auth)) {
        db::table("authenticatables")
            .filter(col("playlist_auth_id").eq(*auth))
            .delete()
            .await?;
    }
    for auth in picked.iter().filter(|auth| !current.contains(auth)) {
        db::table("authenticatables")
            .filter(col("playlist_auth_id").eq(*auth))
            .delete()
            .await?;
        db::table("authenticatables")
            .insert(
                Values::new()
                    .set("playlist_auth_id", *auth)
                    .set("authenticatable_type", morph)
                    .set("authenticatable_id", id)
                    .set("created_at", now)
                    .set("updated_at", now),
            )
            .await?;
    }
    Ok(())
}

/// The DVR recordings of the playlist's `dvr_settings` row (by its owner column), each through
/// its own delete so its files go too, not just the foreign key's cascade
/// (`$playlist->dvrSetting?->recordings->each->delete()`).
pub async fn delete_dvr_recordings(owner_column: &str, id: i64) -> laravel::Result<()> {
    let dvr_setting = db::table("dvr_settings")
        .filter(col(owner_column).eq(id))
        .value::<i64>("id")
        .await?;
    let Some(dvr_setting) = dvr_setting else {
        return Ok(());
    };
    let settings = GeneralSettings::load().await?;
    let clock = crate::dvr::actions::Clock {
        now: crate::support::app_time::instant(),
        timezone: settings.timezone(),
        settings: &settings,
    };
    let recordings: Vec<crate::dvr::actions::Target> = crate::dvr::actions::Target::query()
        .filter(col("dvr_setting_id").eq(dvr_setting))
        .get()
        .await?;
    for mut recording in recordings {
        // The model's delete releases nothing on the proxy (`releaseProxyResources()`
        // is the DVR actions' own step)
        recording.proxy_network_id = None;
        crate::dvr::actions::delete(&clock, &recording).await?;
    }
    Ok(())
}

/// "Delete" (`$playlist->delete()`): the `deleting` hook (its folder and upload, its DVR
/// recordings through their own delete, its viewers, short URLs and cached EPG files), then
/// `PlaylistListener::handlePlaylistDeleted()` (the `deleted` post processes, its auths and
/// post processes detached, its EPG maps deleted), then the row, whose foreign keys cascade.
pub async fn delete(playlist: &Playlist) -> laravel::Result<()> {
    let disk = laravel::storage::disk("local")?;
    // Storage returns false rather than failing, as the hook expects
    let _ = disk.delete_directory(&format!("playlist/{}", playlist.uuid)).await;
    if let Some(uploads) = playlist.upload_path() {
        let _ = disk.delete(&uploads).await;
    }

    delete_dvr_recordings("playlist_id", playlist.id).await?;

    db::table("playlist_viewers")
        .filter(col("viewerable_type").eq("playlist") & col("viewerable_id").eq(playlist.id))
        .delete()
        .await?;
    short_urls::remove(&playlist.uuid).await?;
    crate::playlist::output::epg::bulk_delete_cache_files(&[("playlists", &[playlist.id])]).await?;

    post_process::dispatch(
        post_process::Target {
            kind: post_process::Kind::Playlist,
            id: playlist.id,
            attributes: Some(post_process::Attributes {
                id: playlist.id,
                uuid: playlist.uuid.clone(),
                name: playlist.name.clone(),
                url: playlist.url.clone(),
                status: playlist.status.clone(),
                sync_time: playlist.sync_time,
                user_id: playlist.user_id,
            }),
        },
        "deleted",
        None,
    )
    .await?;
    // The morph alias, and the class name assignments saved before it (which `detach()`,
    // naming only the alias, left behind)
    let morphs = vec!["playlist", "App\\Models\\Playlist"];
    db::table("authenticatables")
        .filter(col("authenticatable_type").is_in(morphs.clone()) & col("authenticatable_id").eq(playlist.id))
        .delete()
        .await?;
    db::table("processables")
        .filter(col("processable_type").is_in(morphs) & col("processable_id").eq(playlist.id))
        .delete()
        .await?;
    db::table("epg_maps")
        .filter(col("playlist_id").eq(playlist.id))
        .delete()
        .await?;

    Playlist::query().filter(Playlist::id.eq(playlist.id)).delete().await?;
    Ok(())
}
