//! The work that follows an import, a metadata fetch or a TMDB lookup outside the sync
//! pipeline, in order: what the editor's `Bus::chain()`s of `FetchTmdbIds`,
//! `RunPlaylistFindReplaceRules`, `SyncVodStrmFiles`, `SyncSeriesStrmFiles` and
//! `MatchMediaServerSources` did. A step whose run ends later (the TMDB lookup, the find &
//! replace rules) carries the steps after it in its context (`then`), and its run starts them
//! once it ends ([`resume`]); a failed run drops them, as a
//! failed chain does.

use laravel::db::{self, col};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::jobs::{MatchPlaylistMediaSources, RunFindReplaceRules, SyncSeriesStrm, SyncVodStrm};
use crate::media::tmdb::scope::Scope;
use crate::models::Playlist;
use crate::notifications::{self, Notification};
use crate::playlist::sync_pipeline;
use crate::support::settings::GeneralSettings;

/// One step.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum FollowUp {
    /// `FetchTmdbIds`: its scope's TMDB ids looked up.
    TmdbLookup(TmdbLookup),
    /// `SyncSeriesStrmFiles`.
    SeriesStrm(StrmScope),
    /// `SyncVodStrmFiles`.
    VodStrm(StrmScope),
    /// `RunPlaylistFindReplaceRules`: the playlist's enabled find & replace rules.
    FindReplace { playlist_id: i64 },
    /// `MatchMediaServerSources`: an ad-hoc source match rebuild.
    MatchSources { playlist_id: i64 },
}

/// `FetchTmdbIds`' arguments outside the pipeline, with its defaults.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TmdbLookup {
    #[serde(flatten)]
    pub scope: Scope,
    #[serde(default)]
    pub overwrite_existing: bool,
    #[serde(default = "enabled")]
    pub lookup_scope: String,
    /// Who hears about it (`$user`).
    #[serde(default)]
    pub user_id: Option<i64>,
    #[serde(default = "yes")]
    pub send_completion_notification: bool,
    #[serde(default)]
    pub backfill_enrichment: bool,
}

impl Default for TmdbLookup {
    fn default() -> Self {
        Self {
            scope: Scope::default(),
            overwrite_existing: false,
            lookup_scope: enabled(),
            user_id: None,
            send_completion_notification: true,
            backfill_enrichment: false,
        }
    }
}

fn enabled() -> String {
    "enabled".into()
}

fn yes() -> bool {
    true
}

/// A STRM sync's scope: named items (series or VOD channels), a playlist, or every playlist
/// of a user.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StrmScope {
    #[serde(default)]
    pub ids: Option<Vec<i64>>,
    #[serde(default)]
    pub playlist_id: Option<i64>,
    #[serde(default)]
    pub all_playlists: bool,
    #[serde(default)]
    pub user_id: Option<i64>,
    #[serde(default = "yes")]
    pub notify: bool,
}

/// Notifies by default, as a missing `notify` does and as PHP's `SyncSeriesStrmFiles` and
/// `SyncVodStrmFiles` (`$notify = true`) do.
impl Default for StrmScope {
    fn default() -> Self {
        Self {
            ids: None,
            playlist_id: None,
            all_playlists: false,
            user_id: None,
            notify: true,
        }
    }
}

/// The steps a run was handed (its context's `then`), started once it ends. Nothing to do
/// when it was handed none.
pub async fn resume(context: &Value) -> laravel::Result<()> {
    let steps = from_context(context);
    if steps.is_empty() {
        return Ok(());
    }
    Box::pin(run(steps)).await
}

/// Runs the steps in order, up to one whose run ends later, which is handed the rest.
pub async fn run(mut steps: Vec<FollowUp>) -> laravel::Result<()> {
    while !steps.is_empty() {
        let step = steps.remove(0);
        if !start(step, &mut steps).await? {
            return Ok(());
        }
    }
    Ok(())
}

/// `Playlist::dispatchStrmRefresh()`: the playlist's VOD and series STRM files, for whichever
/// it syncs automatically, without notifications.
pub async fn strm_refresh(playlist_id: i64) -> laravel::Result<()> {
    #[derive(db::FromRow)]
    struct Flags {
        user_id: Option<i64>,
        auto_sync_vod_stream_files: Option<bool>,
        auto_sync_series_stream_files: Option<bool>,
    }
    let Some(flags): Option<Flags> = db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .select(["user_id", "auto_sync_vod_stream_files", "auto_sync_series_stream_files"])
        .first()
        .await?
    else {
        return Ok(());
    };
    let scope = |user_id| StrmScope {
        playlist_id: Some(playlist_id),
        user_id,
        notify: false,
        ..StrmScope::default()
    };
    let mut steps = Vec::new();
    if flags.auto_sync_vod_stream_files.unwrap_or(false) {
        steps.push(FollowUp::VodStrm(scope(None)));
    }
    if flags.auto_sync_series_stream_files.unwrap_or(false) {
        steps.push(FollowUp::SeriesStrm(scope(flags.user_id)));
    }
    run(steps).await
}

/// The steps a finished run's context carries (`then`).
pub fn from_context(context: &Value) -> Vec<FollowUp> {
    context
        .get("then")
        .cloned()
        .and_then(|steps| serde_json::from_value(steps).ok())
        .unwrap_or_default()
}

/// Starts a step; `false` when its run took the rest of the steps.
async fn start(step: FollowUp, rest: &mut Vec<FollowUp>) -> laravel::Result<bool> {
    let timezone = Some(GeneralSettings::load().await?.timezone_name());
    match step {
        FollowUp::TmdbLookup(lookup) => tmdb_lookup(lookup, rest, timezone).await,
        FollowUp::SeriesStrm(scope) => {
            series_strm(&scope, timezone).await?;
            Ok(true)
        }
        FollowUp::VodStrm(scope) => {
            vod_strm(&scope, timezone).await?;
            Ok(true)
        }
        FollowUp::FindReplace { playlist_id } => find_replace(playlist_id, rest, timezone).await,
        FollowUp::MatchSources { playlist_id } => {
            if Playlist::query().filter(Playlist::id.eq(playlist_id)).exists().await? {
                MatchPlaylistMediaSources {
                    playlist_id,
                    timezone,
                    context: json!({"sync_run_id": null}),
                }
                .dispatch()
                .await?;
            } else {
                tracing::warn!("MatchMediaServerSources: playlist {playlist_id} not found");
            }
            Ok(true)
        }
    }
}

/// `FetchTmdbIds::handle()` outside the pipeline: without a TMDB key the user hears so and
/// the steps after it run; otherwise the worker resolves the scope and looks it up, then
/// runs them.
async fn tmdb_lookup(lookup: TmdbLookup, rest: &mut Vec<FollowUp>, timezone: Option<String>) -> laravel::Result<bool> {
    let settings = GeneralSettings::load().await?;
    let user_id = notifications::existing_user(lookup.user_id).await?;
    tracing::info!(
        vod_playlist_id = lookup.scope.vod_playlist_id,
        series_playlist_id = lookup.scope.series_playlist_id,
        all_vod_playlists = lookup.scope.all_vod_playlists,
        all_series_playlists = lookup.scope.all_series_playlists,
        ?user_id,
        overwrite_existing = lookup.overwrite_existing,
        "FetchTmdbIds: Starting job"
    );
    let Some(tmdb) = crate::media::on_demand::tmdb_config(&settings) else {
        tracing::warn!("FetchTmdbIds: TMDB API key not configured");
        if let Some(user_id) = user_id {
            Notification::danger()
                .title("TMDB Metadata Fetch Failed")
                .body("TMDB API key is not configured. Please add your API key in Settings.")
                .send_to(user_id)
                .await?;
        }
        return Ok(true);
    };
    let options = crate::media::tmdb_sync::lookup_options(
        &settings,
        tmdb,
        user_id,
        lookup.lookup_scope,
        lookup.overwrite_existing,
        lookup.backfill_enrichment,
    );
    crate::media::tmdb_sync::start_scope(
        &lookup.scope,
        options,
        timezone,
        json!({
            "sync_run_id": null,
            "completion_phase": null,
            "send_completion_notification": lookup.send_completion_notification,
            "user_id": user_id,
            "then": std::mem::take(rest),
        }),
    )
    .await?;
    Ok(false)
}

/// `RunPlaylistFindReplaceRules::handle()`: nothing without an enabled rule; otherwise the
/// rules run and then the steps after it.
async fn find_replace(playlist_id: i64, rest: &mut Vec<FollowUp>, timezone: Option<String>) -> laravel::Result<bool> {
    let Some(playlist) = Playlist::query().filter(Playlist::id.eq(playlist_id)).first().await? else {
        return Ok(true);
    };
    let (rules, _) = sync_pipeline::playlist_rules(playlist.id).await?;
    if !rules.iter().any(|rule| rule.enabled) {
        return Ok(true);
    }
    RunFindReplaceRules {
        playlist_id: playlist.id,
        user_id: playlist.user_id.unwrap_or_default(),
        rules,
        sort_rules: Vec::new(),
        timezone,
        context: json!({"sync_run_id": null, "then": std::mem::take(rest)}),
    }
    .dispatch()
    .await?;
    Ok(false)
}

/// `SyncSeriesStrmFiles::handle()` outside the pipeline: one run per playlist the series
/// belong to (a whole playlist, every playlist of the user, or the named series of each).
async fn series_strm(scope: &StrmScope, timezone: Option<String>) -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    for (playlist_id, user_id, series_ids) in series_runs(scope).await? {
        let Some(playlist) = Playlist::query().filter(Playlist::id.eq(playlist_id)).first().await? else {
            continue;
        };
        let mut options = sync_pipeline::series_strm_options(&playlist, &settings).await?;
        options.user_id = user_id;
        options.series_ids = series_ids.clone();
        SyncSeriesStrm {
            options,
            timezone: timezone.clone(),
            context: json!({
                "sync_run_id": null,
                "completion_phase": null,
                "notify": scope.notify,
                "series_ids": series_ids,
            }),
        }
        .dispatch()
        .await?;
    }
    Ok(())
}

/// `SyncSeriesStrmFiles::rustRuns()`: playlist, its owner, and the series to sync (`None` for
/// all of the playlist's).
async fn series_runs(scope: &StrmScope) -> laravel::Result<Vec<(i64, i64, Option<Vec<i64>>)>> {
    if let Some(ids) = &scope.ids {
        // A chunk at a time, ids and owners only: a Select all can name a whole provider's
        let mut ids = ids.clone();
        ids.sort_unstable();
        let mut runs: Vec<(i64, i64, Option<Vec<i64>>)> = Vec::new();
        for chunk in ids.chunks(5000) {
            let rows = db::table("series")
                .select(["id", "playlist_id", "user_id"])
                .filter(col("id").is_in(chunk))
                .when_some(scope.user_id, |query, user_id| query.filter(col("user_id").eq(user_id)))
                .order_by(col("id").asc())
                .get::<(i64, Option<i64>, Option<i64>)>()
                .await?;
            for (id, playlist_id, user_id) in rows {
                let playlist_id = playlist_id.unwrap_or_default();
                match runs.iter_mut().find(|(run, ..)| *run == playlist_id) {
                    Some((_, owner, Some(ids))) => {
                        *owner = user_id.unwrap_or_default();
                        ids.push(id);
                    }
                    _ => runs.push((playlist_id, user_id.unwrap_or_default(), Some(vec![id]))),
                }
            }
        }
        return Ok(runs);
    }
    if scope.all_playlists {
        return Ok(user_playlists(scope.user_id)
            .await?
            .into_iter()
            .map(|id| (id, scope.user_id.unwrap_or_default(), None))
            .collect());
    }
    let Some(playlist_id) = scope.playlist_id else {
        return Ok(Vec::new());
    };
    let user_id = match scope.user_id {
        Some(user_id) => Some(user_id),
        None => Playlist::query()
            .filter(Playlist::id.eq(playlist_id))
            .first()
            .await?
            .and_then(|playlist| playlist.user_id),
    };
    Ok(user_id
        .map(|user_id| vec![(playlist_id, user_id, None)])
        .unwrap_or_default())
}

/// `SyncVodStrmFiles::handle()` outside the pipeline: one run per playlist the channels belong
/// to. A playlist whose owner is gone is skipped (PHP's `findOrFail()` failed the job there).
async fn vod_strm(scope: &StrmScope, timezone: Option<String>) -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    for (playlist_id, channel_ids) in vod_runs(scope).await? {
        let Some(playlist) = Playlist::query().filter(Playlist::id.eq(playlist_id)).first().await? else {
            tracing::warn!("SyncVodStrmFiles: playlist {playlist_id} not found");
            continue;
        };
        let Some(mut options) = sync_pipeline::vod_strm_options(&playlist, &settings).await? else {
            tracing::warn!("SyncVodStrmFiles: the owner of playlist {playlist_id} is gone");
            continue;
        };
        options.user_id = scope.user_id;
        options.channel_ids = channel_ids.clone();
        SyncVodStrm {
            options,
            timezone: timezone.clone(),
            context: json!({
                "sync_run_id": null,
                "completion_phase": null,
                "notify": scope.notify,
                "channel_ids": channel_ids,
            }),
        }
        .dispatch()
        .await?;
    }
    Ok(())
}

/// `SyncVodStrmFiles::rustRuns()`: playlist and the channels to sync (`None` for all of its
/// VOD channels).
async fn vod_runs(scope: &StrmScope) -> laravel::Result<Vec<(i64, Option<Vec<i64>>)>> {
    if let Some(ids) = &scope.ids {
        // A chunk at a time, ids only: a Select all can name a whole provider's
        let mut ids = ids.clone();
        ids.sort_unstable();
        let mut runs: Vec<(i64, Option<Vec<i64>>)> = Vec::new();
        for chunk in ids.chunks(5000) {
            let rows = db::table("channels")
                .select(["id", "playlist_id"])
                .filter(col("id").is_in(chunk))
                .filter(col("playlist_id").is_not_null())
                .when_some(scope.user_id, |query, user_id| query.filter(col("user_id").eq(user_id)))
                .order_by(col("id").asc())
                .get::<(i64, Option<i64>)>()
                .await?;
            for (id, playlist_id) in rows {
                let playlist_id = playlist_id.unwrap_or_default();
                match runs.iter_mut().find(|(run, _)| *run == playlist_id) {
                    Some((_, Some(ids))) => ids.push(id),
                    _ => runs.push((playlist_id, Some(vec![id]))),
                }
            }
        }
        return Ok(runs);
    }
    if scope.all_playlists {
        return Ok(user_playlists(scope.user_id)
            .await?
            .into_iter()
            .map(|id| (id, None))
            .collect());
    }
    Ok(scope.playlist_id.map(|id| vec![(id, None)]).unwrap_or_default())
}

/// `Playlist::where('user_id', $userId)->orderBy('id')->pluck('id')`.
async fn user_playlists(user_id: Option<i64>) -> laravel::Result<Vec<i64>> {
    let Some(user_id) = user_id else {
        return Ok(Vec::new());
    };
    Ok(Playlist::query()
        .filter(Playlist::user_id.eq(user_id))
        .order_by(Playlist::id.asc())
        .get()
        .await?
        .into_iter()
        .map(|playlist| playlist.id)
        .collect())
}
