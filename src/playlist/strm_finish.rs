//! The rest of `SyncVodStrmFiles` and `SyncSeriesStrmFiles` once the worker synced a
//! playlist's STRM files (`finishSync()`): the media server library refreshes, the
//! notifications, the playlist's `*_stream_files_synced` post processes and the pipeline phase.
//! Outside the pipeline a playlist's sync is followed by its auto-probe.

use laravel::db::{self, col};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::jobs::ProbeVodStreams;
use crate::jobs::{CompleteSyncPhase, RefreshMediaServerLibrary};
use crate::models::SyncRunPhase;
use crate::notifications::{Notification, existing_user};
use crate::playlist::strm_sync::{Blocked, SyncError};
use crate::playlist::sync_pipeline;
use crate::post_process;
use crate::support::settings::GeneralSettings;

/// What the sync's context carries back (`SyncPipelineService` or the PHP jobs set it).
#[derive(Debug, Default, Deserialize)]
pub struct Context {
    #[serde(default)]
    sync_run_id: Option<i64>,
    #[serde(default)]
    completion_phase: Option<String>,
    #[serde(default)]
    notify: Option<bool>,
    #[serde(default)]
    channel_ids: Option<Vec<i64>>,
    #[serde(default)]
    series_ids: Option<Vec<i64>>,
}

impl Context {
    pub fn from_value(context: &Value) -> Self {
        serde_json::from_value(context.clone()).unwrap_or_default()
    }

    /// The phase to complete; a sync queued outside the pipeline has neither.
    fn pipeline(&self) -> Option<(i64, SyncRunPhase)> {
        let phase = self.completion_phase.as_deref().and_then(SyncRunPhase::from_value)?;
        Some((self.sync_run_id?, phase))
    }

    fn notify(&self) -> bool {
        self.notify.unwrap_or(true)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Vod,
    Series,
}

impl Kind {
    fn post_process_event(self) -> &'static str {
        match self {
            Self::Vod => "vod_stream_files_synced",
            Self::Series => "series_stream_files_synced",
        }
    }

    fn failed_body(self, message: &str) -> String {
        let files = match self {
            Self::Vod => "VOD",
            Self::Series => "series",
        };
        format!("The {files} STRM files weren't all synced: {message}")
    }

    fn completed_body(self) -> &'static str {
        match self {
            Self::Vod => "All VOD STRM files have been synced.",
            Self::Series => "All series STRM files have been synced.",
        }
    }

    /// "1 movie", "2 movies".
    fn count(self, count: usize) -> String {
        match self {
            Self::Vod if count == 1 => format!("{count} movie"),
            Self::Vod => format!("{count} movies"),
            Self::Series => format!("{count} series"),
        }
    }

    /// Up to five of the items that failed, each with its error.
    fn errors_body(self, errors: &[SyncError]) -> String {
        const NAMED: usize = 5;
        let named: Vec<String> = errors
            .iter()
            .take(NAMED)
            .map(|error| format!("{} ({})", error.name, error.message))
            .collect();
        let more = match errors.len().saturating_sub(NAMED) {
            0 => String::new(),
            more => format!(" and {more} more"),
        };
        format!(
            "Files for {} couldn't be written: {}{more}",
            self.count(errors.len()),
            named.join(", ")
        )
    }

    fn blocked_body(self, blocked: &Blocked) -> String {
        let locations: Vec<&str> = blocked.locations.iter().map(String::as_str).collect();
        format!(
            "Files for {} weren't written, because these sync locations don't exist and couldn't be created: {}",
            self.count(blocked.count),
            locations.join(", ")
        )
    }
}

/// Why a sync failed altogether: it had movies or series to write, and synced none of them.
pub fn total_failure(kind: Kind, errors: &[SyncError], blocked: &Blocked) -> Option<String> {
    if blocked.others_synced {
        return None;
    }
    let mut reasons = Vec::new();
    if !errors.is_empty() {
        reasons.push(kind.errors_body(errors));
    }
    if blocked.count > 0 {
        reasons.push(kind.blocked_body(blocked));
    }
    (!reasons.is_empty()).then(|| reasons.join(". "))
}

async fn owner(playlist_id: i64) -> laravel::Result<Option<i64>> {
    Ok(db::table("playlists")
        .select(["user_id"])
        .filter(col("id").eq(playlist_id))
        .first::<(i64,)>()
        .await?
        .map(|(user_id,)| user_id))
}

/// A failed sync is logged, its phase completed, so the sync moves on, and its owner told.
pub async fn failed(kind: Kind, playlist_id: i64, message: &str, context: &Context) -> laravel::Result<()> {
    tracing::error!(playlist_id, error = message, "STRM Sync: Rust worker sync failed");
    if let Some((run_id, phase)) = context.pipeline() {
        complete_phase(run_id, phase).await?;
    }
    if let Some(user_id) = existing_user(owner(playlist_id).await?).await? {
        Notification::danger()
            .title("STRM File Sync Failed")
            .body(kind.failed_body(message))
            .send_to(user_id)
            .await?;
    }
    Ok(())
}

/// `finishSync()` for a run the worker completed. `errors` are the movies or series that couldn't
/// be written, the movies notified together and each series as PHP's catch did; `blocked` the
/// movies or series whose sync location couldn't be created, notified together. A run that synced
/// nothing (`total_failure()`) fails its job instead.
pub async fn completed(
    kind: Kind,
    playlist_id: i64,
    errors: &[SyncError],
    blocked: &Blocked,
    context: &Context,
) -> laravel::Result<()> {
    let owner_id = owner(playlist_id).await?;

    if let Some(user_id) = existing_user(owner_id).await? {
        let title = "STRM File Sync Incomplete";
        if kind == Kind::Vod && !errors.is_empty() {
            Notification::danger()
                .title(title)
                .body(kind.errors_body(errors))
                .send_to(user_id)
                .await?;
        }
        for error in errors.iter().filter(|_| kind == Kind::Series) {
            Notification::danger()
                .title(format!("Error sync .strm files for series \"{}\"", error.name))
                .body(format!("Error: {}", error.message))
                .send_to(user_id)
                .await?;
        }
        if blocked.count > 0 {
            Notification::danger()
                .title(title)
                .body(kind.blocked_body(blocked))
                .send_to(user_id)
                .await?;
        }
    }

    // A selection finishes as the sync action did: refresh and notification, no playlist post
    // processes or probe
    let selected = match kind {
        Kind::Vod => context.channel_ids.as_deref(),
        Kind::Series => context.series_ids.as_deref(),
    };
    let scoped_playlist = selected.is_none().then_some(playlist_id);

    refresh_media_servers(kind, owner_id, scoped_playlist, selected, context.notify()).await?;

    if context.notify()
        && blocked.count == 0
        && errors.is_empty()
        && let Some(user_id) = existing_user(owner_id).await?
    {
        Notification::success()
            .title("STRM File Sync Completed")
            .body(kind.completed_body())
            .send_to(user_id)
            .await?;
    }

    // `FireStreamFilesSyncedEvent` for the playlist
    if let Some(playlist_id) = scoped_playlist
        && owner_id.is_some()
    {
        post_process::dispatch(
            post_process::Target {
                kind: post_process::Kind::Playlist,
                id: playlist_id,
                attributes: None,
            },
            kind.post_process_event(),
            None,
        )
        .await?;
    }

    if let Some((run_id, phase)) = context.pipeline() {
        complete_phase(run_id, phase).await?;
    }

    // Outside the pipeline, a playlist's sync is followed by its auto-probe
    if context.sync_run_id.is_none()
        && let Some(playlist_id) = scoped_playlist
        && auto_probes(playlist_id).await?
    {
        let settings = GeneralSettings::load().await?;
        ProbeVodStreams {
            options: sync_pipeline::vod_probe_options(playlist_id, kind == Kind::Series, &settings).await?,
            timezone: Some(settings.timezone_name()),
            context: json!({"sync_run_id": null}),
        }
        .dispatch()
        .await?;
    }
    Ok(())
}

async fn auto_probes(playlist_id: i64) -> laravel::Result<bool> {
    Ok(db::table("playlists")
        .select(["auto_probe_vod_streams"])
        .filter(col("id").eq(playlist_id))
        .first::<(Option<bool>,)>()
        .await?
        .and_then(|(enabled,)| enabled)
        .unwrap_or(false))
}

/// A media server to refresh and how long after the sync (`refresh_delay_seconds`, 5 by
/// default).
#[derive(Debug, PartialEq)]
struct Refresh {
    integration_id: i64,
    delay: i64,
}

/// `dispatchMediaServerRefreshForBulk()` / `dispatchMediaServerRefresh()`: each media server
/// the global, item or group / category stream file setting refreshes, once, in that order.
async fn refresh_media_servers(
    kind: Kind,
    user_id: Option<i64>,
    playlist_id: Option<i64>,
    selected: Option<&[i64]>,
    notify: bool,
) -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    let mut refreshes: Vec<Refresh> = Vec::new();
    let mut add = |rows: Vec<(i64, Option<i64>)>| {
        for (integration_id, delay) in rows {
            if !refreshes.iter().any(|refresh| refresh.integration_id == integration_id) {
                refreshes.push(Refresh {
                    integration_id,
                    delay: delay.unwrap_or(5),
                });
            }
        }
    };

    let global_key = match kind {
        Kind::Vod => "default_vod_stream_file_setting_id",
        Kind::Series => "default_series_stream_file_setting_id",
    };
    if let Some(setting_id) = settings.value(global_key).and_then(Value::as_i64) {
        let global = db::table("stream_file_settings")
            .select([
                "refresh_media_server",
                "media_server_integration_id",
                "refresh_delay_seconds",
            ])
            .filter(col("id").eq(setting_id))
            .first::<(Option<bool>, Option<i64>, Option<i64>)>()
            .await?;
        if let Some((Some(true), Some(integration_id), delay)) = global {
            add(vec![(integration_id, delay)]);
        }
    }

    let (item_table, owner_table) = match kind {
        Kind::Vod => ("channels", "groups"),
        Kind::Series => ("series", "categories"),
    };
    match kind {
        Kind::Vod => {
            let mut items = db::table("channels")
                .filter(col("channels.stream_file_setting_id").eq(col("stream_file_settings.id")))
                .filter(col("channels.is_vod").eq(true))
                .filter(col("channels.enabled").eq(true));
            if let Some(user_id) = user_id {
                items = items.filter(col("channels.user_id").eq(user_id));
            }
            if let Some(playlist_id) = playlist_id {
                items = items.filter(col("channels.playlist_id").eq(playlist_id));
            }
            if let Some(ids) = selected {
                items = items.filter(col("channels.id").is_in(ids.to_vec()));
            }
            add(settings_with(kind, db::exists(items)).await?);
        }
        Kind::Series => {
            // `where('user_id', null)` matches nothing
            let Some(user_id) = user_id else {
                return dispatch_refreshes(&refreshes, notify).await;
            };
            let mut items = db::table("series")
                .filter(col("series.stream_file_setting_id").eq(col("stream_file_settings.id")))
                .filter(col("series.user_id").eq(user_id));
            if let Some(playlist_id) = playlist_id {
                items = items.filter(col("series.playlist_id").eq(playlist_id));
            }
            if let Some(ids) = selected {
                items = items.filter(col("series.id").is_in(ids.to_vec()));
            }
            add(settings_with(kind, db::exists(items)).await?);
        }
    }

    let mut owners = db::table(owner_table)
        .filter(col(format!("{owner_table}.stream_file_setting_id")).eq(col("stream_file_settings.id")));
    if let Some(user_id) = user_id {
        owners = owners.filter(col(format!("{owner_table}.user_id")).eq(user_id));
    }
    if let Some(playlist_id) = playlist_id {
        owners = owners.filter(col(format!("{owner_table}.playlist_id")).eq(playlist_id));
    }
    if let Some(ids) = selected {
        let owner_key = match kind {
            Kind::Vod => "group_id",
            Kind::Series => "category_id",
        };
        owners = owners.filter(db::exists(
            db::table(item_table)
                .filter(col(format!("{item_table}.{owner_key}")).eq(col(format!("{owner_table}.id"))))
                .filter(col(format!("{item_table}.id")).is_in(ids.to_vec())),
        ));
    }
    add(settings_with(kind, db::exists(owners)).await?);

    dispatch_refreshes(&refreshes, notify).await
}

/// The refreshing stream file settings of `kind` that have a matching item or group
/// (`whereHas()`), as (integration, delay). Unordered, as PHP's `get()` is.
async fn settings_with(kind: Kind, has: db::Condition) -> laravel::Result<Vec<(i64, Option<i64>)>> {
    let kind = match kind {
        Kind::Vod => "vod",
        Kind::Series => "series",
    };
    db::table("stream_file_settings")
        .select(["media_server_integration_id", "refresh_delay_seconds"])
        .filter(col("type").eq(kind))
        .filter(col("refresh_media_server").eq(true))
        .filter(col("media_server_integration_id").is_not_null())
        .filter(has)
        .get::<(i64, Option<i64>)>()
        .await
}

/// `RefreshMediaServerLibraryJob::dispatch($integration, $notify)->delay(...)` for each server
/// that still exists.
async fn dispatch_refreshes(refreshes: &[Refresh], notify: bool) -> laravel::Result<()> {
    for refresh in refreshes {
        let exists = db::table("media_server_integrations")
            .filter(col("id").eq(refresh.integration_id))
            .exists()
            .await?;
        if exists {
            RefreshMediaServerLibrary::queue_after(refresh.integration_id, notify, refresh.delay).await?;
        }
    }
    Ok(())
}

/// `SyncPipelineService::completePhase()`, which queues the worker's `CompleteSyncPhase`.
async fn complete_phase(run_id: i64, phase: SyncRunPhase) -> laravel::Result<()> {
    CompleteSyncPhase {
        sync_run_id: run_id,
        phase,
    }
    .dispatch()
    .await?;
    Ok(())
}
