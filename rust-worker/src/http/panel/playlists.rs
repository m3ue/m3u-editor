//! The Playlists resource's actions (`App\Panel\Playlists\...`).

use laravel::db::Values;
use laravel::prelude::*;
use laravel::str::Uuid;
use serde::Serialize;
use serde_json::json;

use super::{Boolean, Call, clear_playlist_epg_cache};
use crate::http::response::php_json;
use crate::models::{Channel, Playlist, PlaylistPolicy};
use crate::playlist::actions;
use crate::playlist::provider_migration::{self, Applied, MigrationOptions};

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

/// `POST /internal/panel/playlists/reset` (`ResetPlaylists`).
pub(super) async fn reset(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    let playlists = playlists(call, &ids).await?;
    let mut ids = Vec::with_capacity(playlists.len());
    for playlist in playlists {
        actions::reset(&playlist, call.fresh_timestamp()).await?;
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
        actions::reset_processing(&playlist, call.fresh_timestamp()).await?;
        ids.push(playlist.id);
    }
    Ok(php_json(200, &Reset { reset: ids }))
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
        match actions::process(&playlist, call.fresh_timestamp()).await? {
            actions::Processing::MediaServer => answer.media_server.push(playlist.id),
            actions::Processing::Import => answer.processing.push(playlist.id),
        }
    }
    Ok(php_json(200, &answer))
}

#[derive(Serialize)]
struct Fetching {
    processing: Vec<i64>,
}

/// A metadata fetch: the playlists set processing, then the run for each.
async fn fetch_metadata(call: &Call<'_>, series: bool) -> laravel::Result<Response> {
    let MetadataFetch {
        ids,
        overwrite_existing: overwrite,
    } = call.input().await?;
    let playlists = playlists(call, &ids).await?;
    let mut processing = Vec::with_capacity(playlists.len());
    for playlist in playlists {
        actions::fetch_metadata(&playlist, series, overwrite, call.fresh_timestamp()).await?;
        processing.push(playlist.id);
    }
    Ok(php_json(200, &Fetching { processing }))
}

/// `POST /internal/panel/playlists/process-series` (`ProcessPlaylistSeries`).
pub(super) async fn process_series(call: &Call<'_>) -> laravel::Result<Response> {
    fetch_metadata(call, true).await
}

/// `POST /internal/panel/playlists/process-vod` (`ProcessPlaylistVod`).
pub(super) async fn process_vod(call: &Call<'_>) -> laravel::Result<Response> {
    fetch_metadata(call, false).await
}

#[derive(Serialize)]
struct Duplicating {
    duplicating: i64,
}

/// `POST /internal/panel/playlists/duplicate` (`DuplicatePlaylists`).
pub(super) async fn duplicate(call: &Call<'_>) -> laravel::Result<Response> {
    let Duplicate { ids, name } = call.input().await?;
    let Some(playlist) = playlists(call, &ids).await?.into_iter().next() else {
        return Err(super::hand_back());
    };
    actions::duplicate(&playlist, name).await?;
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
    let queued = actions::copy_changes(
        &source,
        &target,
        &actions::CopyChoices {
            attributes: input.channel_attributes,
            all_attributes: input.all_attributes,
            match_attributes: input.channel_match_attributes,
            create_missing_channels: input.create_missing_channels,
            overwrite: input.overwrite,
        },
    )
    .await?;
    if !queued {
        return Err(super::hand_back());
    }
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
    let options = MigrationOptions {
        fields: input.fields,
        overwrite: input.overwrite,
        preserve_epg: input.preserve_epg,
        disable_target_only: input.disable_target_only,
        migrate_custom_playlists: input.migrate_custom_playlists,
    };
    let migrating = match provider_migration::apply(
        &source,
        &target,
        input.session_key,
        input.plan_fingerprint.as_deref(),
        &options,
    )
    .await?
    {
        Applied::Migrating(migrating) => migrating,
        // The editor's job refuses it and notifies
        Applied::Stale => return Err(super::hand_back()),
    };
    Ok(php_json(
        200,
        &Migrating {
            migrating,
            target: target.id,
        },
    ))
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
        purged += actions::purge_series(&playlist).await?;
    }
    Ok(php_json(200, &Purged { purged }))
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
    use crate::playlist::copy_attributes::{ALL_ATTRIBUTES, attribute_mapping};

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
