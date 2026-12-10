//! The Playlists resource's actions (`App\Panel\Playlists\...`).

use laravel::db::{self, Values, col};
use laravel::model::update;
use laravel::prelude::*;
use laravel::str::Uuid;
use laravel::time::civil::DateTime;
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::{Boolean, Call, clear_playlist_epg_cache};
use crate::http::response::php_json;
use crate::jobs::{
    CopyAttributesToPlaylist, DuplicatePlaylist, ProcessSeriesMetadata, ProcessVodMetadata, StartMediaServerSync,
};
use crate::models::{
    Channel, MediaServerIntegration, Playlist, PlaylistPolicy, ProviderMigrationPlanRow, Series, SyncRun,
};
use crate::playlist::copy_attributes::{Mapping, Migration, Options as CopyOptions, Pair};
use crate::playlist::duplicate::Options as DuplicateOptions;
use crate::playlist::sync_pipeline::{self, Started};
use crate::playlist::sync_reset;
use crate::support::settings::GeneralSettings;

/// `LoadsPlaylists`: `ids`, `['required', 'array', 'min:1']` of
/// `['required', 'integer', 'distinct']`.
#[laravel::input]
#[validate(anyone)]
struct Selection {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
}

/// A selection and its `overwrite_existing` (`['sometimes', 'boolean']`).
#[laravel::input]
#[validate(anyone)]
struct MetadataFetch {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    #[serde(default)]
    #[validate(Boolean)]
    overwrite_existing: bool,
}

/// A selection and the copy's `name` (`required|string`).
#[laravel::input]
#[validate(anyone)]
struct Duplicate {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    #[validate(required)]
    name: String,
}

#[derive(Serialize)]
struct Reset {
    reset: Vec<i64>,
}

/// `LoadsPlaylists::playlists()`: the playlists `ids` names, in its order, each one the user
/// may update.
async fn playlists(call: &Call<'_>, ids: &[i64]) -> laravel::Result<Vec<Playlist>> {
    call.authorized(Playlist::query(), ids, PlaylistPolicy::update, "Playlist not found.")
        .await
}

/// `SyncPipelineService::cancelActiveRuns()`: the reset is recorded (so queued work stops),
/// and the playlist's running sync runs are cancelled.
async fn cancel_active_runs(call: &Call<'_>, playlist_id: i64) -> laravel::Result<()> {
    sync_reset::record_reset("Playlist", playlist_id).await?;
    let now = call.fresh_timestamp();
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

/// `POST /internal/panel/playlists/reset` (`ResetPlaylists`).
pub(super) async fn reset(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    let playlists = playlists(call, &ids).await?;
    let mut ids = Vec::with_capacity(playlists.len());
    for playlist in playlists {
        cancel_active_runs(call, playlist.id).await?;
        let now = call.fresh_timestamp();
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
        ids.push(playlist.id);
    }
    Ok(php_json(200, &Reset { reset: ids }))
}

/// `POST /internal/panel/playlists/reset-processing` (`ResetPlaylistProcessing`).
pub(super) async fn reset_processing(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    let playlists = playlists(call, &ids).await?;
    let mut ids = Vec::with_capacity(playlists.len());
    for playlist in playlists {
        cancel_active_runs(call, playlist.id).await?;
        let now = call.fresh_timestamp();
        update!(Playlist::query().filter(Playlist::id.eq(playlist.id)) {
            processing: Some(idle()),
            updated_at: Some(now),
        })
        .await?;
        ids.push(playlist.id);
    }
    Ok(php_json(200, &Reset { reset: ids }))
}

/// `ProcessPlaylists::MEDIA_SERVER_SOURCES`.
const MEDIA_SERVER_SOURCES: [&str; 4] = ["emby", "jellyfin", "plex", "aiostreams"];

/// `$playlist->update([...])` of the columns that changed (`status` to processing, each
/// listed progress column and `resync_attempt` to 0), touching `updated_at` only then. An
/// uncast progress column compares as PHP's float text, so only 0 is unchanged.
async fn start_processing(
    call: &Call<'_>,
    playlist: &Playlist,
    progress_columns: &[&str],
    resync_attempt: Option<i16>,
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
            .update_values(values.set("updated_at", call.fresh_timestamp()))
            .await?;
    }
    Ok(())
}

#[derive(Serialize)]
struct Processing {
    processing: Vec<i64>,
    media_server: Vec<i64>,
}

/// `POST /internal/panel/playlists/process` (`ProcessPlaylists`).
pub(super) async fn process(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    let playlists = playlists(call, &ids).await?;
    let mut answer = Processing {
        processing: Vec::new(),
        media_server: Vec::new(),
    };
    for playlist in playlists {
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
                answer.media_server.push(playlist.id);
                continue;
            }
        }

        start_processing(call, &playlist, &["progress", "vod_progress"], Some(resync_attempt)).await?;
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
            trigger: "filament_refresh",
        };
        let sync_run_id = sync_pipeline::start_import(&started, call.fresh_timestamp()).await?;
        crate::jobs::ProcessPlaylistImport {
            playlist_id: playlist.id,
            force: true,
            is_new: false,
            sync_run_id: Some(sync_run_id),
            queued_at: crate::support::app_time::instant().as_microsecond() as f64 / 1_000_000.0,
        }
        .dispatch()
        .await?;
        answer.processing.push(playlist.id);
    }
    Ok(php_json(200, &answer))
}

#[derive(Serialize)]
struct Fetching {
    processing: Vec<i64>,
}

/// A metadata fetch: the playlists set processing, then the run for each.
async fn fetch_metadata(call: &Call<'_>, progress_column: &str, series: bool) -> laravel::Result<Response> {
    let MetadataFetch {
        ids,
        overwrite_existing: overwrite,
    } = call.input().await?;
    let playlists = playlists(call, &ids).await?;
    let mut processing = Vec::with_capacity(playlists.len());
    for playlist in playlists {
        start_processing(call, &playlist, &[progress_column], None).await?;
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
        processing.push(playlist.id);
    }
    Ok(php_json(200, &Fetching { processing }))
}

/// `POST /internal/panel/playlists/process-series` (`ProcessPlaylistSeries`).
pub(super) async fn process_series(call: &Call<'_>) -> laravel::Result<Response> {
    fetch_metadata(call, "series_progress", true).await
}

/// `POST /internal/panel/playlists/process-vod` (`ProcessPlaylistVod`).
pub(super) async fn process_vod(call: &Call<'_>) -> laravel::Result<Response> {
    fetch_metadata(call, "progress", false).await
}

#[derive(Serialize)]
struct Duplicating {
    duplicating: i64,
}

/// `POST /internal/panel/playlists/duplicate` (`DuplicatePlaylists`): the Rust worker's copy
/// queued straight away, as the editor's `DuplicatePlaylist` job would queue it.
pub(super) async fn duplicate(call: &Call<'_>) -> laravel::Result<Response> {
    let Duplicate { ids, name } = call.input().await?;
    let Some(playlist) = playlists(call, &ids).await?.into_iter().next() else {
        return Err(super::hand_back());
    };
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
    Ok(php_json(
        200,
        &Duplicating {
            duplicating: playlist.id,
        },
    ))
}

/// A selection (the source) and what `CopyPlaylistChanges` validates.
#[laravel::input]
#[validate(anyone)]
struct CopyChanges {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    #[validate(required)]
    target_playlist_id: i64,
    #[serde(default)]
    channel_attributes: Vec<String>,
    #[serde(default = "url_match")]
    channel_match_attributes: Vec<String>,
    #[serde(default)]
    #[validate(Boolean)]
    create_missing_channels: bool,
    #[serde(default)]
    #[validate(Boolean)]
    all_attributes: bool,
    #[serde(default)]
    #[validate(Boolean)]
    overwrite: bool,
}

/// The match attributes when none are sent.
fn url_match() -> Vec<String> {
    vec!["url".to_owned()]
}

#[derive(Serialize)]
struct Copying {
    copying: i64,
    target: i64,
}

/// `POST /internal/panel/playlists/copy-changes` (`CopyPlaylistChanges`): the Rust worker's
/// copy queued straight away, as the editor's `CopyAttributesToPlaylist` job would queue it.
pub(super) async fn copy_changes(call: &Call<'_>) -> laravel::Result<Response> {
    let input: CopyChanges = call.input().await?;
    let Some(source) = playlists(call, &input.ids).await?.into_iter().next() else {
        return Err(super::hand_back());
    };
    let Some(target) = playlists(call, &[input.target_playlist_id]).await?.into_iter().next() else {
        return Err(super::hand_back());
    };
    let Some(target_user_id) = target.user_id else {
        return Err(super::hand_back());
    };
    let mapping = if input.all_attributes {
        attribute_mapping(ALL_ATTRIBUTES)
    } else {
        attribute_mapping(&input.channel_attributes)
    };
    CopyAttributesToPlaylist {
        options: CopyOptions {
            source_id: source.id,
            target_id: target.id,
            target_user_id,
            mapping,
            match_attributes: input.channel_match_attributes,
            create_if_missing: input.create_missing_channels,
            overwrite: input.overwrite,
            migration: None,
        },
        timezone: Some(GeneralSettings::load().await?.timezone_name()),
        context: json!({ "source_id": source.id, "target_id": target.id, "migration_mode": false }),
    }
    .dispatch()
    .await?;
    Ok(php_json(
        200,
        &Copying {
            copying: source.id,
            target: target.id,
        },
    ))
}

/// A selection (the source) and what `MigratePlaylistProvider` validates.
#[laravel::input]
#[validate(anyone)]
struct MigrateProvider {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    #[validate(required)]
    target_playlist_id: i64,
    session_key: Uuid,
    plan_fingerprint: Option<String>,
    #[serde(default)]
    fields: Vec<String>,
    #[serde(default = "yes")]
    #[validate(Boolean)]
    overwrite: bool,
    #[serde(default)]
    #[validate(Boolean)]
    preserve_epg: bool,
    #[serde(default)]
    #[validate(Boolean)]
    disable_target_only: bool,
    #[serde(default = "yes")]
    #[validate(Boolean)]
    migrate_custom_playlists: bool,
}

fn yes() -> bool {
    true
}

#[derive(Serialize)]
struct Migrating {
    migrating: usize,
    target: i64,
}

/// `POST /internal/panel/playlists/migrate-provider` (`MigratePlaylistProvider`): the
/// preview's pairs copied by the Rust worker, queued straight away as the editor's
/// `CopyAttributesToPlaylist` job would queue them. A preview that is out of date goes back to
/// the editor, whose job refuses it and notifies.
pub(super) async fn migrate_provider(call: &Call<'_>) -> laravel::Result<Response> {
    let input: MigrateProvider = call.input().await?;
    let Some(source) = playlists(call, &input.ids).await?.into_iter().next() else {
        return Err(super::hand_back());
    };
    let Some(target) = playlists(call, &[input.target_playlist_id]).await?.into_iter().next() else {
        return Err(super::hand_back());
    };
    let Some(target_user_id) = target.user_id else {
        return Err(super::hand_back());
    };

    // `resolvedMap()`: the cursor has no ORDER BY, and neither has this read
    let rows = ProviderMigrationPlanRow::query()
        .filter(ProviderMigrationPlanRow::session_key.eq(input.session_key))
        .filter(ProviderMigrationPlanRow::include.eq(true))
        .filter(ProviderMigrationPlanRow::matched_target_channel_id.is_not_null())
        .get()
        .await?;
    let pairs: Vec<Pair> = rows
        .into_iter()
        .filter_map(|row| {
            Some(Pair {
                source_id: row.source_channel_id,
                target_id: row.matched_target_channel_id?,
                epg_channel_id: row
                    .epg_channel_id
                    .filter(|epg_channel_id| input.preserve_epg && *epg_channel_id != 0),
                epg_confirmed: row.epg_confirmed,
            })
        })
        .collect();
    if pairs.is_empty() {
        return Ok(php_json(
            200,
            &Migrating {
                migrating: 0,
                target: target.id,
            },
        ));
    }
    if let Some(fingerprint) = &input.plan_fingerprint
        && *fingerprint != plan_fingerprint(source.id, target.id).await?
    {
        return Err(super::hand_back());
    }

    let migrating = pairs.len();
    CopyAttributesToPlaylist {
        options: CopyOptions {
            source_id: source.id,
            target_id: target.id,
            target_user_id,
            mapping: attribute_mapping(&input.fields),
            match_attributes: Vec::new(),
            create_if_missing: false,
            overwrite: input.overwrite,
            migration: Some(Migration {
                pairs,
                preserve_epg: input.preserve_epg,
                disable_target_only: input.disable_target_only,
                migrate_custom_playlists: input.migrate_custom_playlists,
            }),
        },
        timezone: Some(GeneralSettings::load().await?.timezone_name()),
        context: json!({ "source_id": source.id, "target_id": target.id, "migration_mode": true }),
    }
    .dispatch()
    .await?;
    ProviderMigrationPlanRow::query()
        .filter(ProviderMigrationPlanRow::session_key.eq(input.session_key))
        .delete()
        .await?;
    Ok(php_json(
        200,
        &Migrating {
            migrating,
            target: target.id,
        },
    ))
}

/// `ProviderMigrationPlanner::fingerprint()`: both playlists' live channels summarized (count,
/// newest `updated_at`, lowest and highest id), hashed.
async fn plan_fingerprint(source_id: i64, target_id: i64) -> laravel::Result<String> {
    async fn summarize(playlist_id: i64) -> laravel::Result<String> {
        let channels = Channel::query()
            .filter(Channel::is_aio_failover_clone.eq(false))
            .filter(Channel::playlist_id.eq(playlist_id))
            .filter(Channel::is_vod.eq(false));
        let newest = channels.max::<DateTime>("updated_at").await?;
        Ok(format!(
            "{}:{}:{}:{}",
            channels.count().await?,
            newest
                .map(|at| at.strftime("%Y-%m-%d %H:%M:%S").to_string())
                .unwrap_or_default(),
            channels.min::<i64>("id").await?.unwrap_or(0),
            channels.max::<i64>("id").await?.unwrap_or(0),
        ))
    }
    let text = format!(
        "{source_id}|{}||{target_id}|{}",
        summarize(source_id).await?,
        summarize(target_id).await?
    );
    Ok(hex::encode(Sha256::digest(text.as_bytes())))
}

#[derive(Serialize)]
struct Purged {
    purged: u64,
}

/// `POST /internal/panel/playlists/purge-series` (`PurgePlaylistSeries`): each playlist's
/// `series()->delete()`.
pub(super) async fn purge_series(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    let mut purged = 0;
    for playlist in playlists(call, &ids).await? {
        purged += Series::query()
            .filter(Series::playlist_id.eq(playlist.id))
            .delete()
            .await?;
    }
    Ok(php_json(200, &Purged { purged }))
}

/// What "All Attributes" copies, in `getAttributeMapping()`'s order.
const ALL_ATTRIBUTES: &[&str] = &[
    "logo_internal",
    "name",
    "title",
    "stream_id",
    "station_id",
    "enabled",
    "group",
    "shift",
    "channel",
    "sort",
];

/// `CopyAttributesToPlaylist::getAttributeMapping()` for the selected attributes, as its
/// `rustOptions()` sends it: each source field once, where it was first selected, and
/// unknown ones skipped.
fn attribute_mapping(attributes: &[impl AsRef<str>]) -> Vec<Mapping> {
    let mut mapping: Vec<Mapping> = Vec::new();
    for attribute in attributes {
        let (source, targets): (&str, &[&str]) = match attribute.as_ref() {
            "logo" | "logo_internal" => ("logo_internal", &["logo"]),
            "name" => ("name", &["name_custom", "name"]),
            "title" => ("title", &["title_custom", "title"]),
            "stream_id" => ("stream_id", &["stream_id_custom", "stream_id"]),
            direct @ ("enabled" | "station_id" | "group" | "shift" | "channel" | "sort") => (direct, &[]),
            _ => continue,
        };
        let entry = Mapping {
            source: source.to_owned(),
            targets: if targets.is_empty() {
                vec![source.to_owned()]
            } else {
                targets.iter().map(|target| (*target).to_owned()).collect()
            },
            fallback: targets.len() > 1,
        };
        match mapping.iter_mut().find(|existing| existing.source == source) {
            Some(existing) => *existing = entry,
            None => mapping.push(entry),
        }
    }
    mapping
}

/// `playlists/unmap-epg` (`UnmapPlaylistEpg`): every live channel of each playlist loses its EPG
/// channel, and the playlist's cached EPG file is removed.
pub(super) async fn unmap_epg(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Selection = call.input().await?;
    let now = call.fresh_timestamp();
    let mut unmapped = 0;
    for playlist in playlists(call, &input.ids).await? {
        // `$playlist->live_channels()`
        unmapped += Channel::query()
            .filter(
                Channel::is_aio_failover_clone.eq(false)
                    & Channel::playlist_id.eq(playlist.id)
                    & Channel::is_vod.eq(false),
            )
            .update_values(Values::new().set("epg_channel_id", None::<i64>).set("updated_at", now))
            .await?;
        clear_playlist_epg_cache("playlists", playlist.id).await?;
    }
    Ok(php_json(200, &json!({ "unmapped": unmapped })))
}

#[cfg(test)]
mod tests {
    use super::{ALL_ATTRIBUTES, attribute_mapping};

    fn summary(attributes: &[&str]) -> Vec<String> {
        attribute_mapping(attributes)
            .into_iter()
            .map(|entry| {
                format!(
                    "{}>{}{}",
                    entry.source,
                    entry.targets.join("|"),
                    if entry.fallback { "*" } else { "" }
                )
            })
            .collect()
    }

    #[test]
    fn maps_attributes_as_get_attribute_mapping_does() {
        assert_eq!(
            summary(ALL_ATTRIBUTES),
            [
                "logo_internal>logo",
                "name>name_custom|name*",
                "title>title_custom|title*",
                "stream_id>stream_id_custom|stream_id*",
                "station_id>station_id",
                "enabled>enabled",
                "group>group",
                "shift>shift",
                "channel>channel",
                "sort>sort",
            ]
        );
        // PHP's array keys: a repeat keeps its first position, an unknown one is skipped
        assert_eq!(
            summary(&["sort", "logo", "bogus", "name", "logo_internal"]),
            ["sort>sort", "logo_internal>logo", "name>name_custom|name*"]
        );
    }
}
