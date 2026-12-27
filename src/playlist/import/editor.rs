//! The editor's side of a playlist import (`ProcessM3uImport` and the steps around the
//! worker's stages): the entry guards and options, the staged rows handed to the chunk,
//! series and completion jobs, the failure reports, and the completion's provider EPG,
//! status, notifications and SyncPipeline hand-off.

use laravel::db::{self, Values, col};
use laravel::time::{Timestamp, ToSpan};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::rules::UrlRule;
use super::series::SeriesCategory;
use super::{chunks, complete, m3u, series, xtream};
use crate::jobs::{
    CompletePlaylistImport, ImportM3uPlaylist, ImportPlaylistChunks, ImportPlaylistSeries, ImportXtreamPlaylist,
    ProcessPlaylistImport, StartMediaServerSync, SyncCompleted,
};
use crate::models::{SyncRun, SyncRunPhase as Phase};
use crate::notifications::Notification;
use crate::playlist::sync_listener::Synced;
use crate::playlist::xtream_account::{self, DnsHealthOptions};
use crate::playlist::{profiles, sync_pipeline, sync_reset, xtream_connection};
use crate::post_process;
use crate::support::json as php;
use crate::support::numbers;
use crate::support::settings::GeneralSettings;
use crate::support::{alerts, app_time, storage, strings, url};

/// `ProcessM3uImport::DEFAULT_USER_AGENT`.
pub const DEFAULT_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/115.0.0.0 Safari/537.36";

fn default_true() -> bool {
    true
}

/// The channel defaults the chunk upserts take from the playlist.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkOptions {
    #[serde(default)]
    pub auto_sort: bool,
    #[serde(default = "default_true")]
    pub can_merge_enabled: bool,
    #[serde(default = "default_true")]
    pub epg_map_enabled: bool,
    #[serde(default = "default_true")]
    pub probe_enabled: bool,
}

impl Default for ChunkOptions {
    fn default() -> Self {
        Self {
            auto_sort: false,
            can_merge_enabled: true,
            epg_map_enabled: true,
            probe_enabled: true,
        }
    }
}

/// What an import carries from job to job: its run, timings and settings, then what its
/// staging found.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Context {
    /// `m3u` for an M3U import, absent for Xtream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// When the import started, as a unix timestamp.
    #[serde(default)]
    pub started_at: f64,
    #[serde(default)]
    pub queued_at: Option<f64>,
    #[serde(default)]
    pub is_new: bool,
    #[serde(default)]
    pub sync_run_id: Option<i64>,
    #[serde(default)]
    pub backup: bool,
    #[serde(default)]
    pub chunk_options: ChunkOptions,
    #[serde(default)]
    pub max_hit: bool,
    #[serde(default)]
    pub live_enabled: bool,
    #[serde(default)]
    pub vod_enabled: bool,
    #[serde(default)]
    pub series_categories: Vec<SeriesCategory>,
    #[serde(default)]
    pub previous_series_batch_no: Option<String>,
}

impl Context {
    fn is_m3u(&self) -> bool {
        self.mode.as_deref() == Some("m3u")
    }
}

/// The playlist columns an import reads.
#[derive(db::FromRow)]
struct Playlist {
    id: i64,
    uuid: String,
    user_id: i64,
    name: String,
    url: Option<String>,
    status: String,
    synced: Option<Timestamp>,
    auto_sync: bool,
    is_network_playlist: bool,
    source_type: Option<String>,
    xtream: bool,
    xtream_config: Option<Value>,
    xtream_fallback_urls: Option<Value>,
    processing: Option<Value>,
    import_prefs: Option<Value>,
    enable_channels: bool,
    enable_vod_channels: bool,
    enable_series: bool,
    uploads: Option<String>,
    user_agent: Option<String>,
    disable_ssl_verification: bool,
    backup_before_sync: bool,
    auto_sort: bool,
    auto_sort_groups: bool,
    auto_sort_categories: bool,
    url_find_replace_rules: Option<Value>,
    sync_logs_enabled: bool,
    auto_retry_503_count: i16,
    auto_retry_503_last_at: Option<Timestamp>,
    auto_resync_retries: i16,
    auto_sync_to_custom_config: Option<Value>,
}

const PLAYLIST_COLUMNS: [&str; 31] = [
    "id",
    "uuid",
    "user_id",
    "name",
    "url",
    "status",
    "synced",
    "auto_sync",
    "is_network_playlist",
    "source_type",
    "xtream",
    "xtream_config",
    "xtream_fallback_urls",
    "processing",
    "import_prefs",
    "enable_channels",
    "enable_vod_channels",
    "enable_series",
    "uploads",
    "user_agent",
    "disable_ssl_verification",
    "backup_before_sync",
    "auto_sort",
    "auto_sort_groups",
    "auto_sort_categories",
    "url_find_replace_rules",
    "sync_logs_enabled",
    "auto_retry_503_count",
    "auto_retry_503_last_at",
    "auto_resync_retries",
    "auto_sync_to_custom_config",
];

async fn playlist(playlist_id: i64) -> laravel::Result<Option<Playlist>> {
    db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .select(PLAYLIST_COLUMNS)
        .first()
        .await
}

impl Playlist {
    fn config(&self, key: &str) -> Option<&Value> {
        self.xtream_config
            .as_ref()
            .and_then(|config| config.get(key))
            .filter(|value| !value.is_null())
    }

    fn pref(&self, key: &str) -> Option<&Value> {
        self.import_prefs
            .as_ref()
            .and_then(|prefs| prefs.get(key))
            .filter(|value| !value.is_null())
    }

    /// `$this->playlist->processing ?? []` with `flags` set.
    fn processing(&self, flags: &[&str]) -> Value {
        let mut processing = match &self.processing {
            Some(Value::Object(map)) => map.clone(),
            _ => Map::new(),
        };
        for flag in flags {
            processing.insert((*flag).to_owned(), Value::Bool(false));
        }
        Value::Object(processing)
    }

    /// `empty($playlist->user_agent) ? self::DEFAULT_USER_AGENT : $playlist->user_agent`.
    fn user_agent(&self) -> String {
        self.user_agent
            .clone()
            .filter(|agent| !strings::falsy(agent))
            .unwrap_or_else(|| DEFAULT_USER_AGENT.to_owned())
    }

    fn folder_path(&self) -> String {
        format!("playlist/{}", self.uuid)
    }
}

/// `array_values()` of a JSON array or object.
fn items(value: &Value) -> Vec<Value> {
    crate::playlist::output::items(Some(value))
}

const ALL_FLAGS: [&str; 3] = ["live_processing", "vod_processing", "series_processing"];
const LIVE_VOD_FLAGS: [&str; 2] = ["live_processing", "vod_processing"];

async fn timezone() -> laravel::Result<laravel::time::tz::TimeZone> {
    Ok(GeneralSettings::load().await?.timezone())
}

/// `now()` as the editor writes it into a `timestamp(0)` column.
async fn now() -> laravel::Result<Timestamp> {
    Ok(app_time::to_second(app_time::now(&timezone().await?)))
}

/// `microtime(true)`.
fn microtime() -> f64 {
    app_time::instant().as_microsecond() as f64 / 1_000_000.0
}

/// `$playlist->update([...])` that Eloquent always saves (the `processing` flags never
/// compare equal to what's stored): `updated_at` touched, then the `updated` hooks.
pub(super) async fn save_playlist(playlist_id: i64, values: Values) -> laravel::Result<()> {
    db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .update(values.set("updated_at", now().await?))
        .await?;
    profiles::playlist_updated(playlist_id).await
}

/// `event(new SyncCompleted($playlist))`.
async fn sync_completed(playlist_id: i64) -> laravel::Result<()> {
    SyncCompleted {
        model: Synced::Playlist,
        id: playlist_id,
        sync_run_id: None,
    }
    .dispatch()
    .await?;
    Ok(())
}

/// `ProcessM3uImport`'s constructor arguments, and when it was queued.
pub struct Start {
    pub playlist_id: i64,
    pub force: bool,
    pub is_new: bool,
    pub sync_run_id: Option<i64>,
    pub queued_at: f64,
}

/// `ProcessM3uImport::handle()`: the playlist marked processing, then its Xtream or M3U
/// staging queued, unless a guard skips it.
pub async fn start(job: &Start) -> laravel::Result<()> {
    if sync_reset::was_reset("Playlist", job.playlist_id, job.queued_at).await? {
        tracing::info!(
            playlist_id = job.playlist_id,
            "skipping playlist import: its sync was reset"
        );
        return Ok(());
    }
    let Some(playlist) = playlist(job.playlist_id).await? else {
        return Ok(());
    };

    // Network playlists don't have M3U files: they get content from assigned networks
    if playlist.is_network_playlist {
        tracing::info!(
            playlist_id = playlist.id,
            "ProcessM3uImport: Network playlist, skipping M3U import"
        );
        if playlist.status != "completed" {
            save_playlist(playlist.id, Values::new().set("status", "completed")).await?;
        }
        return Ok(());
    }

    // Media server playlists are synced by the media server sync instead
    if matches!(playlist.source_type.as_deref(), Some("emby" | "jellyfin")) {
        let integration: Option<i64> = db::table("media_server_integrations")
            .filter(col("playlist_id").eq(playlist.id))
            .order_by(col("id").asc())
            .value("id")
            .await?;
        if let Some(integration_id) = integration {
            tracing::info!(
                playlist_id = playlist.id,
                integration_id,
                "ProcessM3uImport: Redirecting media server playlist to the media server sync"
            );
            StartMediaServerSync { integration_id }.dispatch().await?;
            return Ok(());
        }
        tracing::warn!(
            playlist_id = playlist.id,
            "ProcessM3uImport: Media server playlist has no integration, skipping to prevent data loss"
        );
        Notification::warning()
            .title("Playlist sync skipped")
            .body(format!(
                "Playlist \"{}\" is a media server playlist but no integration was found. Please sync from the Media Server Integrations page.",
                playlist.name
            ))
            .send_to(playlist.user_id)
            .await?;
        return Ok(());
    }

    // A recycled run (startImport() returned an active one) whose import is already done
    if let Some(run_id) = job.sync_run_id
        && let Some(run) = SyncRun::query().filter(SyncRun::id.eq(run_id)).first().await?
        && run.is_phase_complete(Phase::Import)
    {
        tracing::info!(
            playlist_id = playlist.id,
            sync_run_id = run_id,
            "ProcessM3uImport: Skipping, import already complete for run, pipeline still active"
        );
        return Ok(());
    }

    if !job.force {
        let processing = playlist
            .processing
            .as_ref()
            .is_some_and(|flags| items(flags).iter().any(|flag| *flag == Value::Bool(true)));
        if processing {
            tracing::info!(
                playlist_id = playlist.id,
                "ProcessM3uImport: Playlist is currently processing, skipping refresh"
            );
            return Ok(());
        }
        if !playlist.auto_sync && playlist.synced.is_some() {
            return Ok(());
        }
    }

    // A retry has no run of its own
    let sync_run_id = match job.sync_run_id {
        Some(run_id) => run_id,
        None => {
            let started = sync_pipeline::Started {
                playlist_id: playlist.id,
                user_id: Some(playlist.user_id),
                updated_at: None,
                trigger: "auto_retry",
            };
            sync_pipeline::start_import(&started, now().await?).await?
        }
    };
    // One import at a time, forced or not: overlapping ones share the playlist's files (#1982).
    // Resetting the playlist ends its run, so the next sync starts over.
    if !sync_pipeline::claim_import(sync_run_id).await? {
        tracing::info!(
            playlist_id = playlist.id,
            sync_run_id,
            "ProcessM3uImport: Skipping, the playlist is already being imported"
        );
        return Ok(());
    }
    let started = queue_staging(job, &playlist, sync_run_id).await;
    if let Err(error) = &started {
        fail_sync_run(Some(sync_run_id), &error.to_string()).await?;
    }
    started
}

/// The playlist marked processing and its staging queued, once its run's import is claimed.
async fn queue_staging(job: &Start, playlist: &Playlist, sync_run_id: i64) -> laravel::Result<()> {
    save_playlist(
        playlist.id,
        Values::new()
            .set("status", "processing")
            .set("synced", now().await?)
            .set("errors", None::<String>)
            .set("progress", 0)
            .set("vod_progress", 0)
            .set("series_progress", 0)
            .set("processing", playlist.processing(&ALL_FLAGS)),
    )
    .await?;

    let started_at = microtime();
    let context = Context {
        mode: (!playlist.xtream).then(|| "m3u".to_owned()),
        started_at,
        queued_at: Some(job.queued_at),
        is_new: job.is_new,
        sync_run_id: Some(sync_run_id),
        backup: !job.is_new && playlist.backup_before_sync,
        chunk_options: chunk_options(playlist),
        ..Context::default()
    };
    if playlist.xtream {
        let queued = async {
            let mut options = xtream_options(playlist).await?;
            options.queued_at = context.queued_at;
            ImportXtreamPlaylist { options, context }.dispatch().await?;
            laravel::Result::<()>::Ok(())
        };
        if let Err(error) = queued.await {
            report_xtream_exception(playlist.id, &error.to_string()).await?;
            fail_sync_run(Some(sync_run_id), &error.to_string()).await?;
        }
    } else {
        let queued = async {
            let mut options = m3u_options(playlist).await?;
            options.queued_at = context.queued_at;
            ImportM3uPlaylist { options, context }.dispatch().await?;
            laravel::Result::<()>::Ok(())
        };
        if let Err(error) = queued.await {
            report_m3u_exception(playlist.id, &error.to_string(), Some(sync_run_id)).await?;
        }
    }
    Ok(())
}

/// The staging job's options for a playlist, as the import would queue them (the M3U ones
/// with the `chunk_options` its context carries), for the parity suites'
/// `playlist:import-options`.
pub async fn import_options(playlist_id: i64) -> laravel::Result<Option<Value>> {
    let Some(playlist) = playlist(playlist_id).await? else {
        return Ok(None);
    };
    Ok(Some(if playlist.xtream {
        json!(xtream_options(&playlist).await?)
    } else {
        let mut options = json!(m3u_options(&playlist).await?);
        options["chunk_options"] = json!(chunk_options(&playlist));
        options
    }))
}

/// The constructor's channel defaults: on unless the playlist's import preferences turn them
/// off (only read when it enables channels).
fn chunk_options(playlist: &Playlist) -> ChunkOptions {
    let pref = |key: &str| {
        if playlist.enable_channels {
            playlist.pref(key).is_none_or(php::truthy)
        } else {
            true
        }
    };
    ChunkOptions {
        auto_sort: playlist.auto_sort,
        can_merge_enabled: pref("channel_default_merge_enabled"),
        epg_map_enabled: pref("channel_default_mapping_enabled"),
        probe_enabled: pref("channel_default_probe_enabled"),
    }
}

/// `array_values($playlist->import_prefs[$key] ?? [])`.
fn pref_values(playlist: &Playlist, key: &str) -> Vec<Value> {
    playlist.pref(key).map(items).unwrap_or_default()
}

fn pref_strings(playlist: &Playlist, key: &str) -> Vec<String> {
    pref_values(playlist, key).iter().map(php::to_string).collect()
}

/// `$record->name_internal ?: $record->name` of the playlist's enabled groups (of `kind`,
/// when given) or categories, without the falsy ones. Groups are soft deleted (a deleted one
/// enables none of its new channels), categories aren't.
async fn enabled_names(table: &str, playlist_id: i64, kind: Option<&str>) -> laravel::Result<Vec<Value>> {
    let rows: Vec<(Option<String>, Option<String>)> = db::table(table)
        .select(["name", "name_internal"])
        .filter(col("playlist_id").eq(playlist_id))
        .filter(col("enabled").eq(true))
        .when(table == "groups", |query| query.filter(col("deleted_at").is_null()))
        .when_some(kind, |query, kind| query.filter(col("type").eq(kind)))
        .order_by(col("id").asc())
        .get()
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(name, internal)| {
            let internal = internal.filter(|value| !strings::falsy(value));
            internal.or(name).filter(|value| !strings::falsy(value))
        })
        .map(Value::String)
        .collect())
}

/// The playlist's enabled URL find & replace rules.
fn url_rules(playlist: &Playlist) -> Vec<UrlRule> {
    playlist
        .url_find_replace_rules
        .as_ref()
        .map(items)
        .unwrap_or_default()
        .iter()
        .filter(|rule| {
            rule.get("enabled").is_some_and(php::truthy) && php::filled(rule.get("find").unwrap_or(&Value::Null))
        })
        .map(|rule| UrlRule {
            find: php::to_string(&rule["find"]),
            replace_with: rule
                .get("replace_with")
                .filter(|value| !value.is_null())
                .map(php::to_string),
            use_regex: rule.get("use_regex").is_some_and(php::truthy),
        })
        .collect()
}

/// `xtreamImportOptions()`.
async fn xtream_options(playlist: &Playlist) -> laravel::Result<xtream::Options> {
    let settings = GeneralSettings::load().await?;
    let pref_bool = |key: &str| playlist.pref(key).is_some_and(php::truthy);
    let chunk = chunk_options(playlist);
    Ok(xtream::Options {
        playlist_id: playlist.id,
        user_id: playlist.user_id,
        batch_no: strings::ordered_uuid(app_time::instant()),
        base_url: resolve_working_url(playlist).await?,
        username: playlist.config("username").map(php::to_string).unwrap_or_default(),
        password: playlist.config("password").map(php::to_string).unwrap_or_default(),
        output: playlist
            .config("output")
            .map_or_else(|| "ts".to_owned(), php::to_string),
        import_options: playlist
            .config("import_options")
            .map(items)
            .unwrap_or_default()
            .iter()
            .map(php::to_string)
            .collect(),
        user_agent: playlist.user_agent(),
        verify_tls: !playlist.disable_ssl_verification,
        import_via_category: pref_bool("import_via_category"),
        preprocess: pref_bool("preprocess"),
        use_regex: pref_bool("use_regex"),
        selected_groups: pref_values(playlist, "selected_groups"),
        included_group_prefixes: pref_strings(playlist, "included_group_prefixes"),
        selected_vod_groups: pref_values(playlist, "selected_vod_groups"),
        included_vod_group_prefixes: pref_strings(playlist, "included_vod_group_prefixes"),
        selected_categories: pref_values(playlist, "selected_categories"),
        included_category_prefixes: pref_strings(playlist, "included_category_prefixes"),
        enabled_live_groups: enabled_names("groups", playlist.id, Some("live")).await?,
        enabled_vod_groups: enabled_names("groups", playlist.id, Some("vod")).await?,
        enabled_categories: enabled_names("categories", playlist.id, None).await?,
        url_rules: url_rules(playlist),
        epg_map_enabled: chunk.epg_map_enabled,
        can_merge_enabled: chunk.can_merge_enabled,
        probe_enabled: chunk.probe_enabled,
        enable_channels: playlist.enable_channels,
        enable_vod_channels: playlist.enable_vod_channels,
        enable_series: playlist.enable_series,
        auto_sort: playlist.auto_sort,
        auto_sort_groups: playlist.auto_sort_groups,
        auto_sort_categories: playlist.auto_sort_categories,
        folder: storage::local_disk().join(playlist.folder_path()),
        timezone: Some(settings.timezone_name()),
        throttle: xtream_connection::provider_throttle(&settings),
        queued_at: None,
    })
}

/// `m3uImportOptions()`.
async fn m3u_options(playlist: &Playlist) -> laravel::Result<m3u::Options> {
    let settings = GeneralSettings::load().await?;
    let config = crate::config::editor();
    let url = playlist.url.clone().unwrap_or_default();
    let source = if !url.is_empty() && url.starts_with("http") {
        m3u::Source::Download {
            url: url.replace(' ', "%20"),
            timeout_seconds: config.playlist_download_timeout(),
        }
    } else {
        match local_playlist_file(playlist).await? {
            Some(path) => m3u::Source::File { path: path.into() },
            None => m3u::Source::Missing,
        }
    };
    let pref_bool = |key: &str| playlist.pref(key).is_some_and(php::truthy);
    Ok(m3u::Options {
        playlist_id: playlist.id,
        user_id: playlist.user_id,
        batch_no: strings::ordered_uuid(app_time::instant()),
        source,
        file: storage::local_disk().join(format!("{}/playlist.m3u", playlist.folder_path())),
        folder: storage::local_disk().join(playlist.folder_path()),
        user_agent: playlist.user_agent(),
        verify_tls: !playlist.disable_ssl_verification,
        ignored_file_types: pref_strings(playlist, "ignored_file_types"),
        max_items: config.max_channels() + 1,
        preprocess: pref_bool("preprocess"),
        use_regex: pref_bool("use_regex"),
        selected_groups: pref_values(playlist, "selected_groups"),
        included_group_prefixes: pref_strings(playlist, "included_group_prefixes"),
        enabled_groups: enabled_names("groups", playlist.id, None).await?,
        url_rules: url_rules(playlist),
        enable_channels: playlist.enable_channels,
        auto_sort: playlist.auto_sort,
        auto_sort_groups: playlist.auto_sort_groups,
        timezone: Some(settings.timezone_name()),
        throttle: xtream_connection::provider_throttle(&settings),
        queued_at: None,
    })
}

/// `localPlaylistFile()`: the upload, else a local `url`.
async fn local_playlist_file(playlist: &Playlist) -> laravel::Result<Option<String>> {
    // `uploads` is cast to an array, so the path is stored as JSON
    if let Some(upload) = crate::models::Playlist::decode_upload(playlist.uploads.as_deref())
        && laravel::storage::disk("local")?.exists(&upload).await?
    {
        return Ok(Some(storage::local_disk().join(upload).to_string_lossy().into_owned()));
    }
    let url = playlist.url.clone().filter(|url| !strings::falsy(url));
    match url {
        Some(url) if crate::models::User::reads_local_paths(playlist.user_id).await? => Ok(Some(url)),
        _ => Ok(None),
    }
}

/// `getOrderedXtreamUrls()`: the primary, then each distinct fallback, without trailing `/`.
fn ordered_urls(playlist: &Playlist) -> Vec<String> {
    let mut urls = Vec::new();
    if let Some(primary) = playlist.config("url").filter(|url| php::truthy(url)) {
        urls.push(php::to_string(primary).trim_end_matches('/').to_owned());
    }
    for url in crate::playlist::output::items(playlist.xtream_fallback_urls.as_ref()) {
        let normalized = php::to_string(&url).trim_end_matches('/').to_owned();
        if !normalized.is_empty() && !urls.contains(&normalized) {
            urls.push(normalized);
        }
    }
    urls
}

/// `resolveWorkingXtreamUrl()`: the primary URL, or the first fallback that answers when the
/// primary doesn't (promoted to primary).
async fn resolve_working_url(playlist: &Playlist) -> laravel::Result<String> {
    let primary = playlist
        .config("url")
        .map(php::to_string)
        .unwrap_or_default()
        .replace(' ', "%20");
    if crate::playlist::output::items(playlist.xtream_fallback_urls.as_ref()).is_empty() {
        return Ok(primary);
    }
    let username = playlist.config("username").map(php::to_string).unwrap_or_default();
    let password = playlist.config("password").map(php::to_string).unwrap_or_default();
    // `XtreamHealthService::findWorkingUrl()`
    let working = if strings::falsy(&username) || strings::falsy(&password) {
        None
    } else {
        let urls = ordered_urls(playlist);
        xtream_account::find_working_url(&DnsHealthOptions {
            primary_url: urls.first().cloned().unwrap_or_default(),
            urls,
            username,
            password,
            user_agent: playlist.user_agent.clone().unwrap_or_default(),
            verify_tls: !playlist.disable_ssl_verification,
            reach_private: crate::support::network_guard::sources_reach_private(playlist.user_id).await?,
        })
        .await
    };
    let Some(working) = working else {
        tracing::error!(playlist_id = playlist.id, "Xtream sync: all URLs unreachable");
        return Ok(primary);
    };
    let working = working.trim_end_matches('/').replace(' ', "%20");
    if working != primary.trim_end_matches('/') {
        xtream_connection::promote_url(playlist.id, &working, &timezone().await?).await?;
        tracing::info!(playlist_id = playlist.id, "Xtream sync: failover to {working}");
        return Ok(working);
    }
    Ok(primary)
}

/// Whether the import was reset after it was queued (`SkipIfSyncReset`); `None` guards from
/// now on.
async fn was_reset(playlist_id: i64, queued_at: Option<f64>, fallback: f64) -> laravel::Result<bool> {
    sync_reset::was_reset("Playlist", playlist_id, queued_at.unwrap_or(fallback)).await
}

/// What a staging finished with.
pub enum Staged {
    Xtream(xtream::Outcome),
    M3u(m3u::Outcome),
}

/// `PlaylistImportStaged`: the deferred edits applied, then the staged rows handed to the
/// chunk upserts (after the pre-sync backup, when the playlist wants one), or a preprocessing
/// run finished.
pub async fn staged(
    playlist_id: i64,
    batch_no: &str,
    deferred: &Value,
    outcome: Staged,
    context: Context,
) -> laravel::Result<()> {
    let stage_file = match &outcome {
        Staged::Xtream(xtream::Outcome::Staged { stage_file, .. })
        | Staged::M3u(m3u::Outcome::Staged { stage_file, .. }) => Some(stage_file.clone()),
        _ => None,
    };
    let exists = playlist(playlist_id).await?.is_some();
    if !exists || was_reset(playlist_id, context.queued_at, 0.0).await? {
        tracing::info!(
            playlist_id,
            "Skipping Rust playlist import: the playlist was deleted or its sync was reset"
        );
        if let Some(file) = stage_file {
            let _ = std::fs::remove_file(file);
        }
        return Ok(());
    }

    super::deferred::apply(playlist_id, deferred).await?;
    let Some(playlist) = playlist(playlist_id).await? else {
        return Ok(());
    };
    if let Staged::M3u(m3u::Outcome::Preprocessed { parse_errors, .. } | m3u::Outcome::Staged { parse_errors, .. }) =
        &outcome
    {
        notify_parse_errors(&playlist, parse_errors).await?;
    }

    let mut context = context;
    let (stage_file, live_chunks, vod_chunks) = match outcome {
        Staged::Xtream(xtream::Outcome::Reset) | Staged::M3u(m3u::Outcome::Reset) => return Ok(()),
        Staged::Xtream(xtream::Outcome::Preprocessed {
            live_enabled,
            vod_enabled,
        }) => {
            return finish_preprocessing(&playlist, &context, Some((live_enabled, vod_enabled))).await;
        }
        Staged::M3u(m3u::Outcome::Preprocessed { .. }) => {
            return finish_preprocessing(&playlist, &context, None).await;
        }
        Staged::Xtream(xtream::Outcome::Staged {
            stage_file,
            live_enabled,
            vod_enabled,
            live_chunks,
            vod_chunks,
            series_categories,
            previous_series_batch_no,
        }) => {
            context.live_enabled = live_enabled;
            context.vod_enabled = vod_enabled;
            context.series_categories = series_categories;
            context.previous_series_batch_no = previous_series_batch_no;
            (stage_file, live_chunks, vod_chunks)
        }
        Staged::M3u(m3u::Outcome::Staged {
            stage_file,
            live_chunks,
            max_hit,
            ..
        }) => {
            context.max_hit = max_hit;
            (stage_file, live_chunks, 0)
        }
    };

    let options = chunks::Options {
        playlist_id,
        user_id: playlist.user_id,
        batch_no: batch_no.to_owned(),
        stage_file,
        live_chunks,
        vod_chunks,
        auto_sort: context.chunk_options.auto_sort,
        can_merge_enabled: context.chunk_options.can_merge_enabled,
        epg_map_enabled: context.chunk_options.epg_map_enabled,
        probe_enabled: context.chunk_options.probe_enabled,
        timezone: Some(GeneralSettings::load().await?.timezone_name()),
        queued_at: context.queued_at,
    };
    if context.backup {
        // A database backup first, which then queues the chunks
        crate::jobs::BackupBeforePlaylistImport {
            playlist_id,
            options,
            context,
        }
        .dispatch()
        .await?;
        return Ok(());
    }
    ImportPlaylistChunks { options, context }.dispatch().await?;
    Ok(())
}

/// The warning `processChannelCollection()` sends for lines the M3U parser rejected.
async fn notify_parse_errors(playlist: &Playlist, errors: &[String]) -> laravel::Result<()> {
    if errors.is_empty() {
        return Ok(());
    }
    Notification::warning()
        .title("Error(s) detected during parsing")
        .body("While parsing the playlist, please check your notifications for details.")
        .broadcast(playlist.user_id)
        .await;
    Notification::warning()
        .title("Error(s) detected during parsing")
        .body(format!(
            "There were issues with the following lines, and they will not be imported due to formatting issues: {}",
            errors.join("; ")
        ))
        .send_to_database(playlist.user_id)
        .await?;
    Ok(())
}

/// The end of a preprocessing run, which only discovered groups (`enabled` is the Xtream
/// import's live and VOD flags; the M3U import only tracks live progress).
async fn finish_preprocessing(
    playlist: &Playlist,
    context: &Context,
    enabled: Option<(bool, bool)>,
) -> laravel::Result<()> {
    let completed_in = microtime() - context.started_at;
    let mut values = Values::new()
        .set("status", "completed")
        .set("channels", 0)
        .set("synced", now().await?)
        .set("errors", None::<String>)
        .set("sync_time", completed_in)
        .set("processing", playlist.processing(&LIVE_VOD_FLAGS));
    values = match enabled {
        None => values.set("progress", 100),
        Some((live, vod)) => values
            .set("progress", if live { 100 } else { 0 })
            .set("vod_progress", if vod { 100 } else { 0 }),
    };
    save_playlist(playlist.id, values).await?;

    let message = format!(
        "\"{}\" has been preprocessed successfully. You can now select the groups you would like to import and process the playlist again to import your selected groups. Preprocessing completed in {} seconds.",
        playlist.name,
        numbers::float_to_string(numbers::round(completed_in, 2))
    );
    let notification = Notification::success()
        .title("Playlist Preprocessing Completed")
        .body(message);
    notification.send_to_database(playlist.user_id).await?;
    notification.broadcast(playlist.user_id).await;
    Ok(())
}

/// `PlaylistChannelsImported`: an Xtream import's series categories handed to the series
/// import (announcing the series sync), or the completion queued.
pub async fn channels_imported(playlist_id: i64, batch_no: &str, context: Context) -> laravel::Result<()> {
    let Some(playlist) = guarded(playlist_id, &context).await? else {
        return Ok(());
    };
    if !context.is_m3u() && !context.series_categories.is_empty() {
        if php::truthy(&context.series_categories[0].category_id) {
            announce_series_sync(&playlist).await?;
        }
        let settings = GeneralSettings::load().await?;
        let config = |key: &str| playlist.config(key).map(php::to_string).unwrap_or_default();
        let options = series::Options {
            playlist_id,
            user_id: playlist.user_id,
            batch_no: batch_no.to_owned(),
            base_url: config("url"),
            username: config("username"),
            password: config("password"),
            user_agent: playlist.user_agent(),
            verify_tls: !playlist.disable_ssl_verification,
            throttle: xtream_connection::provider_throttle(&settings),
            timezone: Some(settings.timezone_name()),
            queued_at: context.queued_at,
            categories: context.series_categories.clone(),
        };
        ImportPlaylistSeries { options, context }.dispatch().await?;
        return Ok(());
    }
    queue_completion(&playlist, batch_no, context).await
}

/// `PlaylistSeriesImported`: the completion queued.
pub async fn series_imported(playlist_id: i64, batch_no: &str, context: Context) -> laravel::Result<()> {
    let Some(playlist) = guarded(playlist_id, &context).await? else {
        return Ok(());
    };
    queue_completion(&playlist, batch_no, context).await
}

/// The playlist, unless it was deleted or its sync reset since the import was queued.
async fn guarded(playlist_id: i64, context: &Context) -> laravel::Result<Option<Playlist>> {
    let playlist = playlist(playlist_id).await?;
    if playlist.is_none() || was_reset(playlist_id, context.queued_at, microtime()).await? {
        tracing::info!(
            playlist_id,
            "Skipping Rust playlist import completion: the playlist was deleted or its sync was reset"
        );
        return Ok(None);
    }
    Ok(playlist)
}

/// Notify the user that the series sync is starting, and reset its progress.
async fn announce_series_sync(playlist: &Playlist) -> laravel::Result<()> {
    Notification::info()
        .title("Syncing Series")
        .body("Syncing series now. This may take a while depending on the number of series your provider offers.")
        .send_to(playlist.user_id)
        .await?;
    let mut processing = playlist.processing(&[]);
    processing["series_processing"] = Value::Bool(true);
    save_playlist(
        playlist.id,
        Values::new()
            .set("processing", processing)
            .set("status", "processing")
            .set("errors", None::<String>)
            .set("series_progress", 0),
    )
    .await
}

/// `ProcessM3uImportComplete`'s run settings: an M3U import's chain ends with the completion
/// job alone, with its defaults.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Completion {
    pub max_hit: bool,
    pub running_live_import: bool,
    pub running_vod_import: bool,
    pub running_series_import: bool,
    #[serde(default)]
    pub previous_series_batch_no: Option<String>,
}

impl Completion {
    fn of(context: &Context) -> Self {
        if context.is_m3u() {
            Self {
                max_hit: context.max_hit,
                running_live_import: true,
                running_vod_import: true,
                running_series_import: false,
                previous_series_batch_no: None,
            }
        } else {
            Self {
                max_hit: false,
                running_live_import: context.live_enabled,
                running_vod_import: context.vod_enabled,
                running_series_import: !context.series_categories.is_empty(),
                previous_series_batch_no: context.previous_series_batch_no.clone(),
            }
        }
    }
}

/// `RustWorker::completeImport()`: the completion's counts, invalidation, sync log and
/// cleanup queued.
async fn queue_completion(playlist: &Playlist, batch_no: &str, context: Context) -> laravel::Result<()> {
    let completion = Completion::of(&context);
    let options = completion_options(
        playlist,
        batch_no,
        context.started_at,
        context.is_new,
        context.queued_at,
        completion,
    )
    .await?;
    CompletePlaylistImport { options, context }.dispatch().await?;
    Ok(())
}

/// The completion job's options for a run.
async fn completion_options(
    playlist: &Playlist,
    batch_no: &str,
    started_at: f64,
    is_new: bool,
    queued_at: Option<f64>,
    completion: Completion,
) -> laravel::Result<complete::Options> {
    let settings = GeneralSettings::load().await?;
    let config = crate::config::editor();
    // `resolveInvalidation()`: the `dev` config when set, else the General Settings
    let invalidate = config.invalidate_import().unwrap_or_else(|| {
        let int_or = |key: &str, default: i64| {
            settings
                .value(key)
                .filter(|value| !value.is_null())
                .map_or(default, php::int)
        };
        complete::Invalidation {
            enabled: settings.bool("invalidate_import", false),
            threshold: int_or("invalidate_import_threshold", 100),
            group_threshold: int_or("invalidate_import_group_threshold", 50),
            series_threshold: int_or("invalidate_import_series_threshold", 100),
        }
    });
    Ok(complete::Options {
        playlist_id: playlist.id,
        user_id: playlist.user_id,
        batch_no: batch_no.to_owned(),
        started_at,
        is_new,
        max_hit: completion.max_hit,
        running_live_import: completion.running_live_import,
        running_vod_import: completion.running_vod_import,
        running_series_import: completion.running_series_import,
        previous_series_batch_no: completion.previous_series_batch_no,
        invalidate,
        sync_logs_disabled: config.sync_logs_disabled() || !playlist.sync_logs_enabled,
        log_limit: config.max_channels(),
        timezone: Some(settings.timezone_name()),
        queued_at,
    })
}

/// A run's completion, as the import queues it, and its outcome after the editor's steps
/// (for the parity suite's `playlist:import-complete`).
pub async fn complete_now(
    playlist_id: i64,
    batch_no: &str,
    started_at: f64,
    is_new: bool,
    completion: Completion,
) -> laravel::Result<Option<complete::Outcome>> {
    let Some(playlist) = playlist(playlist_id).await? else {
        return Ok(None);
    };
    let options = completion_options(&playlist, batch_no, started_at, is_new, None, completion.clone()).await?;
    let outcome = complete::complete(&options).await?;
    finish_completion(&playlist, outcome.clone(), None, &completion).await?;
    Ok(Some(outcome))
}

/// `PlaylistImportCompleted`: the provider EPG, the playlist's status and notifications, the
/// auto-sync rules of deleted categories, and the SyncPipeline hand-off; for an invalidated
/// sync, its run and the playlist failed instead.
pub async fn completed(playlist_id: i64, outcome: complete::Outcome, context: Context) -> laravel::Result<()> {
    let Some(playlist) = guarded(playlist_id, &context).await? else {
        return Ok(());
    };
    finish_completion(&playlist, outcome, context.sync_run_id, &Completion::of(&context)).await
}

async fn finish_completion(
    playlist: &Playlist,
    outcome: complete::Outcome,
    sync_run_id: Option<i64>,
    completion: &Completion,
) -> laravel::Result<()> {
    let playlist_id = playlist.id;
    match outcome {
        complete::Outcome::Canceled { reason, message, .. } => {
            mark_canceled(playlist, sync_run_id, &message, &reason).await
        }
        complete::Outcome::Completed {
            completed_in,
            removed_category_ids,
        } => {
            create_provider_epg(playlist).await?;
            mark_completed(playlist, completion, completed_in).await?;
            if !removed_category_ids.is_empty()
                && let Some(fresh) = self::playlist(playlist_id).await?
            {
                prune_auto_sync_group_ids(
                    fresh.id,
                    fresh.auto_sync_to_custom_config.as_ref(),
                    &removed_category_ids,
                    "series_categories",
                )
                .await?;
            }
            hand_off(playlist, sync_run_id).await
        }
    }
}

/// `createProviderEpg()`: the provider's EPG (and its mapping) for an Xtream playlist that
/// imports it, unless it exists. Best effort: a failure is only reported.
async fn create_provider_epg(playlist: &Playlist) -> laravel::Result<()> {
    if !playlist.xtream || !playlist.config("import_epg").is_some_and(php::truthy) {
        return Ok(());
    }
    if let Err(error) = provider_epg(playlist).await {
        Notification::danger()
            .title("EPG Creation Failed")
            .body(format!(
                "Failed to create EPG for \"{}\". Error: {error}",
                playlist.name
            ))
            .send_to(playlist.user_id)
            .await?;
    }
    Ok(())
}

async fn provider_epg(playlist: &Playlist) -> laravel::Result<()> {
    let config = |key: &str| playlist.config(key).map(php::to_string).unwrap_or_default();
    let epg_url = format!(
        "{}/xmltv.php?username={}&password={}",
        config("url").replace(' ', "%20"),
        url::urlencode(&config("username")),
        url::urlencode(&config("password"))
    );
    // Prefer the provider tie, whatever URL DNS failover left it on; else a URL match, so an
    // EPG the user unlinked isn't recreated
    let tied = db::table("epgs")
        .filter(col("user_id").eq(playlist.user_id))
        .filter(col("playlist_id").eq(playlist.id))
        .filter(col("source_type").eq("url"))
        .exists()
        .await?;
    if tied
        || db::table("epgs")
            .filter(col("user_id").eq(playlist.user_id))
            .filter(col("url").eq(epg_url.as_str()))
            .exists()
            .await?
    {
        return Ok(());
    }

    let now = now().await?;
    let epg_name = format!("{} EPG", playlist.name);
    let epg_id: i64 = db::table("epgs")
        .insert_get_id(
            Values::new()
                .set("name", epg_name.as_str())
                .set("url", epg_url.as_str())
                .set("user_id", playlist.user_id)
                .set("playlist_id", playlist.id)
                .set("user_agent", playlist.user_agent.clone())
                .set("disable_ssl_verification", playlist.disable_ssl_verification)
                .set("uuid", laravel::str::uuid().to_string())
                .set("updated_at", now)
                .set("created_at", now),
            "id",
        )
        .await?;
    // `EpgListener::handleEpgCreated()`
    crate::jobs::ProcessEpgImport::new(epg_id, false).dispatch().await?;
    post_process::dispatch(
        post_process::Target {
            kind: post_process::Kind::Epg,
            id: epg_id,
            attributes: None,
        },
        "created",
        None,
    )
    .await?;

    // Mapped on every EPG sync once the EPG has synced
    db::table("epg_maps")
        .insert(
            Values::new()
                .set("name", format!("{epg_name} -> {} mapping", playlist.name))
                .set("playlist_id", playlist.id)
                .set("user_id", playlist.user_id)
                .set("uuid", strings::ordered_uuid(app_time::instant()))
                .set("status", "completed")
                .set("progress", 100)
                .set("processing", false)
                .set("override", false)
                .set("recurring", true)
                .set("mapped_at", now)
                .set("epg_id", epg_id)
                .set("updated_at", now)
                .set("created_at", now),
        )
        .await?;

    Notification::success()
        .title("EPG created for Playlist")
        .body(format!(
            "\"{}\" EPG was created and will sync and map shortly.",
            playlist.name
        ))
        .send_to(playlist.user_id)
        .await?;
    Ok(())
}

/// `markCompleted()`: the playlist synced, the user notified, its cached EPG files removed.
async fn mark_completed(playlist: &Playlist, completion: &Completion, completed_in: f64) -> laravel::Result<()> {
    let mut values = Values::new()
        .set("status", "completed")
        .set("channels", 0)
        .set("synced", now().await?)
        .set("errors", None::<String>)
        .set("sync_time", completed_in)
        .set("auto_retry_503_count", 0)
        .set("auto_retry_503_last_at", None::<Timestamp>)
        .set("resync_attempt", 0)
        .set("processing", playlist.processing(&ALL_FLAGS));
    if completion.running_live_import {
        values = values.set("progress", 100);
    }
    if completion.running_vod_import {
        values = values.set("vod_progress", 100);
    }
    if completion.running_series_import {
        values = values.set("series_progress", 100);
    }
    save_playlist(playlist.id, values).await?;

    let rounded = numbers::float_to_string(numbers::round(completed_in, 2));
    if completion.max_hit {
        let limit = crate::config::editor().max_channels();
        Notification::warning()
            .title("Playlist Synced with Limit Reached")
            .body(format!(
                "\"{}\" has been synced successfully, but the maximum import limit of {limit} channels was reached.",
                playlist.name
            ))
            .broadcast(playlist.user_id)
            .await;
        Notification::warning()
            .title("Playlist Synced with Limit Reached")
            .body(format!(
                "\"{}\" has been synced successfully, but the maximum import limit of {limit} channels was reached. Some channels may not have been imported. Import completed in {rounded} seconds.",
                playlist.name
            ))
            .send_to_database(playlist.user_id)
            .await?;
    } else {
        Notification::success()
            .title("Playlist Synced")
            .body(format!("\"{}\" has been synced successfully.", playlist.name))
            .broadcast(playlist.user_id)
            .await;
        Notification::success()
            .title("Playlist Synced")
            .body(format!(
                "\"{}\" has been synced successfully. Import completed in {rounded} seconds.",
                playlist.name
            ))
            .send_to_database(playlist.user_id)
            .await?;
    }

    crate::playlist::output::epg::bulk_delete_cache_files(&[("playlists", &[playlist.id])]).await
}

/// `Playlist::pruneAutoSyncGroupIds()`: deleted groups dropped from the auto-sync rules of
/// `kind`, saved quietly.
pub(crate) async fn prune_auto_sync_group_ids(
    playlist_id: i64,
    config: Option<&Value>,
    ids: &[i64],
    kind: &str,
) -> laravel::Result<()> {
    let Some(Value::Array(rules)) = config else {
        return Ok(());
    };
    if rules.is_empty() || ids.is_empty() {
        return Ok(());
    }
    let mut changed = false;
    let rules: Vec<Value> = rules
        .iter()
        .map(|rule| {
            let mut rule = rule.clone();
            if rule.get("type").map(php::to_string).unwrap_or_default() != kind {
                return rule;
            }
            let before = rule.get("groups").map(items).unwrap_or_default();
            let after: Vec<Value> = before
                .iter()
                .filter(|id| !ids.contains(&php::int(id)))
                .cloned()
                .collect();
            if after.len() != before.len() {
                rule["groups"] = Value::Array(after);
                changed = true;
            }
            rule
        })
        .collect();
    if changed {
        db::table("playlists")
            .filter(col("id").eq(playlist_id))
            .update(
                Values::new()
                    .set("auto_sync_to_custom_config", Value::Array(rules))
                    .set("updated_at", now().await?),
            )
            .await?;
    }
    Ok(())
}

/// `handOffToPipeline()`: the run's phases resolved and its Import phase completed, or (for
/// an import without a run) a new pipeline built and started.
async fn hand_off(playlist: &Playlist, sync_run_id: Option<i64>) -> laravel::Result<()> {
    if let Some(run_id) = sync_run_id
        && SyncRun::query().filter(SyncRun::id.eq(run_id)).exists().await?
    {
        sync_pipeline::expand_after_import(run_id, playlist.id).await?;
        return sync_pipeline::complete_phase(run_id, Phase::Import).await;
    }
    let run_id = sync_pipeline::build_pipeline(playlist.id, Some(playlist.user_id), "full_sync").await?;
    sync_pipeline::start_run(run_id).await
}

/// `markCanceled()`: an invalidated sync's run and playlist failed, the user notified and
/// alerted. Invalidated syncs use up their auto resync attempts: an immediate retry would
/// most likely be invalidated too.
async fn mark_canceled(
    playlist: &Playlist,
    sync_run_id: Option<i64>,
    message: &str,
    reason: &str,
) -> laravel::Result<()> {
    if let Some(run_id) = sync_run_id
        && let Some(run) = SyncRun::query().filter(SyncRun::id.eq(run_id)).first().await?
    {
        sync_pipeline::fail(run, message).await?;
    }
    save_playlist(
        playlist.id,
        Values::new()
            .set("status", "failed")
            .set("errors", message)
            .set("resync_attempt", playlist.auto_resync_retries)
            .set("processing", playlist.processing(&LIVE_VOD_FLAGS)),
    )
    .await?;
    Notification::danger()
        .title("Playlist Sync Invalidated")
        .body(message)
        .send_to(playlist.user_id)
        .await?;

    let settings = GeneralSettings::load().await?;
    if settings.bool("alerts_on_sync_invalidated", false) && alerts::is_enabled(&settings).await.unwrap_or(false) {
        let context = alert_context(&php::json_encode_unescaped(&playlist.name), playlist.id);
        alerts::send(&format!(
            "[SYNC INVALIDATED] Playlist \"{}\" sync was canceled: {reason}\n```\n{context}\n```",
            playlist.name
        ))
        .await;
    }
    Ok(())
}

/// `json_encode(['playlist' => ..., 'playlist_id' => ...], JSON_PRETTY_PRINT | ...)`, given
/// the encoded name.
fn alert_context(name: &str, playlist_id: i64) -> String {
    format!("{{\n    \"playlist\": {name},\n    \"playlist_id\": {playlist_id}\n}}")
}

/// How an import failed, as its stage reports it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Failure {
    /// The provider answered with an error (`reportImportError()`).
    SendError {
        message: String,
        error: String,
    },
    /// An M3U file that couldn't be downloaded or read.
    InvalidFile,
    M3uException {
        message: String,
    },
    /// The job itself died: only its `failed()` alert runs.
    Fatal {
        message: String,
    },
    /// A job of the import chain failed (`handleImportChainFailure()`).
    Chain {
        message: String,
    },
    /// `processXtreamApi()`'s exception handler.
    Exception {
        message: String,
    },
}

impl From<xtream::Failure> for Failure {
    fn from(failure: xtream::Failure) -> Self {
        match failure {
            xtream::Failure::SendError { message, error } => Self::SendError { message, error },
            xtream::Failure::Exception { message } => Self::Exception { message },
        }
    }
}

impl From<m3u::M3uFailure> for Failure {
    fn from(failure: m3u::M3uFailure) -> Self {
        match failure {
            m3u::M3uFailure::InvalidFile => Self::InvalidFile,
            m3u::M3uFailure::M3uException { message } => Self::M3uException { message },
            m3u::M3uFailure::Fatal { message } => Self::Fatal { message },
        }
    }
}

/// `PlaylistImportFailed`: the staged rows removed and the deferred edits applied, then the
/// failure reported the way `ProcessM3uImport` (or its chain's `->catch()`) would.
pub async fn failed(
    playlist_id: i64,
    batch_no: &str,
    deferred: &Value,
    failure: Failure,
    context: &Context,
) -> laravel::Result<()> {
    let Some(playlist) = playlist(playlist_id).await? else {
        return Ok(());
    };
    let staged = format!("{}/rust-import-{batch_no}.jsonl", playlist.folder_path());
    let _ = laravel::storage::disk("local")?.delete(&staged).await;
    // The reset already ended the run, and left the playlist ready for the next sync
    if sync_reset::import_was_reset(playlist_id, context.queued_at).await? {
        tracing::info!(playlist_id, "Ignoring a failed playlist import: its sync was reset");
        return Ok(());
    }
    super::deferred::apply(playlist_id, deferred).await?;

    // Every failure ends the import's run (only `reportM3uException()` and the chain's did), so
    // the next sync starts a run of its own rather than completing this failed one (#1945)
    let reason = match failure {
        Failure::SendError { message, error } => {
            report_import_error(playlist_id, &message, &error).await?;
            message
        }
        Failure::InvalidFile => {
            report_invalid_file(playlist_id).await?;
            INVALID_FILE.to_owned()
        }
        Failure::M3uException { message } => {
            return report_m3u_exception(playlist_id, &message, context.sync_run_id).await;
        }
        Failure::Fatal { message } => {
            send_import_failed_alert(playlist_id, &message).await;
            message
        }
        Failure::Chain { message } => return chain_failed(playlist_id, context.sync_run_id, &message).await,
        Failure::Exception { message } => {
            report_xtream_exception(playlist_id, &message).await?;
            message
        }
    };
    fail_sync_run(context.sync_run_id, &reason).await
}

/// The danger notification every report sends: `broadcast` to the toast, `database` to the
/// notification list.
async fn notify_error(playlist: &Playlist, broadcast: &str, database: &str) -> laravel::Result<()> {
    let title = format!("Error processing \"{}\"", playlist.name);
    Notification::danger()
        .title(title.as_str())
        .body(broadcast)
        .broadcast(playlist.user_id)
        .await;
    Notification::danger()
        .title(title)
        .body(database)
        .send_to_database(playlist.user_id)
        .await?;
    Ok(())
}

/// `reportImportError()`: the provider's answer.
async fn report_import_error(playlist_id: i64, message: &str, error: &str) -> laravel::Result<()> {
    let Some(playlist) = playlist(playlist_id).await? else {
        return Ok(());
    };
    tracing::error!("Error processing \"{}\": {error}", playlist.name);
    notify_error(&playlist, message, message).await?;
    save_playlist(
        playlist_id,
        Values::new()
            .set("status", "failed")
            .set("synced", now().await?)
            .set("errors", error)
            .set("progress", 0)
            .set("vod_progress", 0)
            .set("series_progress", 0)
            .set("processing", playlist.processing(&ALL_FLAGS)),
    )
    .await?;
    sync_completed(playlist_id).await
}

/// `reportXtreamException()`.
async fn report_xtream_exception(playlist_id: i64, message: &str) -> laravel::Result<()> {
    let Some(playlist) = playlist(playlist_id).await? else {
        return Ok(());
    };
    tracing::error!("Error processing \"{}\": {message}", playlist.name);
    notify_error(&playlist, "Please view your notifications for details.", message).await?;
    save_playlist(
        playlist_id,
        Values::new()
            .set("status", "failed")
            .set("synced", now().await?)
            .set("errors", message)
            .set("progress", 0)
            .set("vod_progress", 0)
            .set("processing", playlist.processing(&LIVE_VOD_FLAGS)),
    )
    .await?;
    sync_completed(playlist_id).await
}

const INVALID_FILE: &str = "Invalid playlist file. Unable to read or download your playlist file. Please check the URL or uploaded file and try again.";

/// `reportInvalidPlaylistFile()`.
async fn report_invalid_file(playlist_id: i64) -> laravel::Result<()> {
    let Some(playlist) = playlist(playlist_id).await? else {
        return Ok(());
    };
    tracing::error!("Error processing \"{}\"", playlist.name);
    let error = INVALID_FILE;
    notify_error(&playlist, "Please view your notifications for details.", error).await?;
    save_playlist(
        playlist_id,
        Values::new()
            .set("status", "failed")
            .set("channels", 0)
            .set("synced", now().await?)
            .set("errors", error)
            .set("progress", 100)
            .set("processing", playlist.processing(&LIVE_VOD_FLAGS)),
    )
    .await?;
    sync_completed(playlist_id).await
}

/// `reportM3uException()`: also fails the import's run.
async fn report_m3u_exception(playlist_id: i64, message: &str, sync_run_id: Option<i64>) -> laravel::Result<()> {
    let Some(playlist) = playlist(playlist_id).await? else {
        return Ok(());
    };
    tracing::error!("Error processing \"{}\": {message}", playlist.name);
    notify_error(&playlist, "Please view your notifications for details.", message).await?;
    save_playlist(
        playlist_id,
        Values::new()
            .set("status", "failed")
            .set("synced", now().await?)
            .set("errors", message)
            .set("progress", 100)
            .set("processing", playlist.processing(&LIVE_VOD_FLAGS)),
    )
    .await?;
    sync_completed(playlist_id).await?;
    fail_sync_run(sync_run_id, message).await
}

/// `failSyncRunIfPresent()`.
async fn fail_sync_run(sync_run_id: Option<i64>, reason: &str) -> laravel::Result<()> {
    let Some(run_id) = sync_run_id else {
        return Ok(());
    };
    match SyncRun::query().filter(SyncRun::id.eq(run_id)).first().await? {
        Some(run) => sync_pipeline::fail(run, reason).await,
        None => Ok(()),
    }
}

/// `handleImportChainFailure()`: the playlist failed, and retried later after a provider 5xx.
pub async fn chain_failed(playlist_id: i64, sync_run_id: Option<i64>, message: &str) -> laravel::Result<()> {
    let Some(playlist) = playlist(playlist_id).await? else {
        return Ok(());
    };
    let error = format!("Error processing \"{}\": {message}", playlist.name);
    tracing::error!("{error}");
    notify_error(&playlist, "Please view your notifications for details.", &error).await?;
    save_playlist(
        playlist_id,
        Values::new()
            .set("status", "failed")
            .set("channels", 0)
            .set("synced", now().await?)
            .set("errors", error.as_str())
            .set("progress", 100)
            .set("processing", playlist.processing(&ALL_FLAGS)),
    )
    .await?;

    if is_http_5xx(message) {
        save_playlist(
            playlist_id,
            Values::new().set("processing", playlist.processing(&ALL_FLAGS)),
        )
        .await?;
        if let Some(playlist) = self::playlist(playlist_id).await? {
            schedule_retry_5xx(&playlist).await?;
        }
    }

    sync_completed(playlist_id).await?;
    fail_sync_run(sync_run_id, &error).await
}

/// `isHttp5xx()`, by the message (the worker's errors carry the status in their text).
fn is_http_5xx(message: &str) -> bool {
    const NEEDLES: [&str; 16] = [
        "status code 500",
        "status code 502",
        "status code 503",
        "status code 504",
        "HTTP request returned status code 500",
        "HTTP request returned status code 502",
        "HTTP request returned status code 503",
        "HTTP request returned status code 504",
        "500 Internal Server Error",
        "502 Bad Gateway",
        "503 Service Temporarily Unavailable",
        "504 Gateway Timeout",
        " 500:",
        " 502:",
        " 503:",
        " 504:",
    ];
    NEEDLES.iter().any(|needle| message.contains(needle))
}

/// `scheduleRetry5xx()`: the import queued again after a random delay, up to the retry limit
/// and outside the cooldown.
async fn schedule_retry_5xx(playlist: &Playlist) -> laravel::Result<()> {
    let (enabled, max, cooldown, delay_min, delay_max) = crate::config::editor().auto_retry_503();
    if !enabled || i64::from(playlist.auto_retry_503_count) >= max {
        return Ok(());
    }
    let now = now().await?;
    if let Some(last) = playlist.auto_retry_503_last_at {
        let minutes = (now.as_second() - last.as_second()) as f64 / 60.0;
        if minutes < cooldown as f64 {
            return Ok(());
        }
    }
    save_playlist(
        playlist.id,
        Values::new()
            .set("auto_retry_503_count", i64::from(playlist.auto_retry_503_count) + 1)
            .set("auto_retry_503_last_at", now),
    )
    .await?;

    // `random_int($min, $max)`
    let span = (delay_max - delay_min).max(0) as u64 + 1;
    let random = u64::from_le_bytes(laravel::str::uuid().into_bytes()[..8].try_into().unwrap_or_default());
    let delay = delay_min + (random % span) as i64;
    ProcessPlaylistImport {
        playlist_id: playlist.id,
        force: false,
        is_new: false,
        sync_run_id: None,
        queued_at: microtime(),
    }
    .dispatch()
    .delay(delay.seconds())
    .await?;
    Ok(())
}

/// `sendImportFailedAlert()`: the import-failed alert, when alerts are on. Never fails.
pub async fn send_import_failed_alert(playlist_id: i64, message: &str) {
    let alert = async {
        let settings = GeneralSettings::load().await?;
        if !settings.bool("alerts_on_import_failed", false) || !alerts::is_enabled(&settings).await? {
            return laravel::Result::<()>::Ok(());
        }
        let name: Option<String> = db::table("playlists")
            .filter(col("id").eq(playlist_id))
            .value("name")
            .await?;
        let name = name.unwrap_or_else(|| format!("ID:{playlist_id}"));
        let context = alert_context(&php::json_encode_unescaped_slashes(&name), playlist_id);
        alerts::send(&format!(
            "[IMPORT FAILED] Playlist \"{name}\" failed to sync: {message}\n```\n{context}\n```"
        ))
        .await;
        Ok(())
    };
    let _ = alert.await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_provider_5xx_messages() {
        assert!(is_http_5xx("HTTP request returned status code 503"));
        assert!(is_http_5xx("Bad response 502: upstream"));
        assert!(!is_http_5xx("HTTP request returned status code 404"));
    }

    #[test]
    fn alert_context_matches_php_pretty_print() {
        assert_eq!(
            alert_context("\"News \\/ Sports\"", 7),
            "{\n    \"playlist\": \"News \\/ Sports\",\n    \"playlist_id\": 7\n}"
        );
    }
}
