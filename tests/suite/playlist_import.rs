//! The editor's side of a playlist import (in place of `ProcessM3uImport`,
//! `ProcessM3uImportComplete` and their `App\Jobs\RustWorker` callbacks): the sync pipeline
//! the import hands off to, the import's start, what happens once its stages report back,
//! and the deferred edits to the playlist, its bouquets and its aliases. The stages themselves
//! are `xtream_import`'s (`m3u_import_parity` holds the M3U parsing to its fixture).

use app::jobs::{
    BackupBeforePlaylistImport, CompletePlaylistImport, ImportM3uPlaylist, ImportPlaylistChunks, ImportPlaylistSeries,
    ImportXtreamPlaylist, ProcessPlaylistImport, SendChatAlert, SyncCompleted,
};
use app::models::{Playlist, SyncRun, SyncRunPhase as Phase};
use app::playlist::actions;
use app::playlist::import::editor::{self, Context, Failure, Staged, Start};
use app::playlist::import::series::SeriesCategory;
use app::playlist::import::{complete, deferred, m3u, series, xtream};
use app::playlist::sync_pipeline::{self, Started};
use app::playlist::sync_reset;
use laravel::db::{self, Json, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use laravel::{broadcast, queue};
use serde_json::{Value, json};

struct Fixture {
    user_id: i64,
}

async fn fixture() -> laravel::Result<Fixture> {
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", "owner@example.test")
                .set("password", "secret"),
            "id",
        )
        .await?;
    Ok(Fixture { user_id })
}

impl Fixture {
    async fn playlist(&self, values: Values) -> laravel::Result<i64> {
        db::table("playlists")
            .insert_get_id(
                values
                    .set("name", "Provider")
                    .set("uuid", laravel::str::uuid().to_string())
                    .set("user_id", self.user_id),
                "id",
            )
            .await
    }

    /// The import's Xtream playlist, mid-import.
    async fn xtream_playlist(&self) -> laravel::Result<i64> {
        self.playlist(
            Values::new()
                .set("xtream", true)
                .set(
                    "xtream_config",
                    Json(json!({
                        "url": "http://provider.example.test",
                        "username": "user",
                        "password": "pass",
                        "output": "m3u8",
                        "import_options": ["live", "vod", "series"],
                    })),
                )
                .set(
                    "import_prefs",
                    Json(json!({"selected_groups": ["News"], "selected_categories": ["Comedy"]})),
                )
                .set("status", "processing")
                .set("auto_sort", true),
        )
        .await
    }

    async fn channel(&self, playlist_id: i64, values: Values) -> laravel::Result<i64> {
        db::table("channels")
            .insert_get_id(
                values
                    .set("name", "Channel")
                    .set("title", "Channel")
                    .set("user_id", self.user_id)
                    .set("playlist_id", playlist_id),
                "id",
            )
            .await
    }

    async fn movie(&self, playlist_id: i64, enabled: bool) -> laravel::Result<i64> {
        self.channel(playlist_id, Values::new().set("is_vod", true).set("enabled", enabled))
            .await
    }

    async fn series(&self, playlist_id: i64, values: Values) -> laravel::Result<i64> {
        db::table("series")
            .insert_get_id(
                values
                    .set("name", "Series")
                    .set("import_batch_no", "batch")
                    .set("user_id", self.user_id)
                    .set("playlist_id", playlist_id),
                "id",
            )
            .await
    }

    async fn episode(&self, playlist_id: i64, series_id: i64, enabled: bool) -> laravel::Result<()> {
        let season_id: i64 = db::table("seasons")
            .insert_get_id(
                Values::new()
                    .set("name", "Season 1")
                    .set("import_batch_no", "batch")
                    .set("user_id", self.user_id)
                    .set("playlist_id", playlist_id)
                    .set("series_id", series_id),
                "id",
            )
            .await?;
        db::table("episodes")
            .insert(
                Values::new()
                    .set("title", "Episode")
                    .set("import_batch_no", "batch")
                    .set("user_id", self.user_id)
                    .set("playlist_id", playlist_id)
                    .set("series_id", series_id)
                    .set("season_id", season_id)
                    .set("enabled", enabled),
            )
            .await?;
        Ok(())
    }

    async fn bouquet(&self, values: Values) -> laravel::Result<i64> {
        db::table("bouquets")
            .insert_get_id(
                values
                    // Names are unique per playlist
                    .set("name", format!("Bouquet {}", laravel::str::uuid()))
                    .set("user_id", self.user_id),
                "id",
            )
            .await
    }

    async fn alias(&self, playlist_id: i64, group_filter: Value) -> laravel::Result<i64> {
        db::table("playlist_aliases")
            .insert_get_id(
                Values::new()
                    .set("name", "Alias")
                    .set("uuid", laravel::str::uuid().to_string())
                    .set("user_id", self.user_id)
                    .set("playlist_id", playlist_id)
                    .set("group_filter", Json(group_filter)),
                "id",
            )
            .await
    }

    async fn run(&self, playlist_id: i64, values: Values) -> laravel::Result<i64> {
        db::table("sync_runs")
            .insert_get_id(
                values
                    .set("playlist_id", playlist_id)
                    .set("user_id", self.user_id)
                    .set("trigger", "test")
                    .set("context", Json(json!({"playlist_id": playlist_id}))),
                "id",
            )
            .await
    }

    async fn epg(&self, values: Values) -> laravel::Result<i64> {
        db::table("epgs")
            .insert_get_id(
                values
                    .set("name", "EPG")
                    .set("uuid", laravel::str::uuid().to_string())
                    .set("user_id", self.user_id),
                "id",
            )
            .await
    }

    /// The bell's notification titles for the owner, oldest first.
    async fn bell(&self) -> laravel::Result<Vec<(String, String)>> {
        db::table("notifications")
            .select([
                db::raw!("data::json->>'title'").alias("title"),
                db::raw!("data::json->>'body'").alias("body"),
            ])
            .filter(col("notifiable_id").eq(self.user_id))
            .order_by(col("created_at").asc())
            .get()
            .await
    }

    async fn titles(&self) -> laravel::Result<Vec<String>> {
        Ok(self.bell().await?.into_iter().map(|(title, _)| title).collect())
    }
}

async fn setting(name: &str, value: Value) -> laravel::Result<()> {
    db::table("settings")
        .filter(col("group").eq("general") & col("name").eq(name))
        .delete()
        .await?;
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", name)
                    .set("payload", Json(value)),
            ],
            ["group", "name"],
            ["payload", "locked"],
        )
        .await?;
    Ok(())
}

/// A playlist column.
async fn column<T: db::Decode + Send + 'static>(table: &str, id: i64, name: &str) -> laravel::Result<T> {
    Ok(db::table(table)
        .filter(col("id").eq(id))
        .value(name)
        .await?
        .expect("the row"))
}

async fn status(playlist_id: i64) -> laravel::Result<String> {
    column("playlists", playlist_id, "status").await
}

async fn run(run_id: i64) -> laravel::Result<SyncRun> {
    Ok(SyncRun::query()
        .filter(SyncRun::id.eq(run_id))
        .first()
        .await?
        .expect("the run"))
}

/// The phases planned after a playlist's import.
async fn plan(playlist_id: i64) -> laravel::Result<Vec<String>> {
    Ok(sync_pipeline::resolve_pipeline(playlist_id)
        .await?
        .into_iter()
        .map(Phase::value)
        .collect())
}

fn position(phases: &[String], phase: &str) -> usize {
    phases
        .iter()
        .position(|planned| planned == phase)
        .unwrap_or_else(|| panic!("{phase} is planned in {phases:?}"))
}

fn has(phases: &[String], phase: &str) -> bool {
    phases.iter().any(|planned| planned == phase)
}

/// An import's context, queued five seconds ago.
fn context() -> Context {
    let now = app::support::app_time::instant().as_second() as f64;
    Context {
        started_at: now - 5.0,
        queued_at: Some(now - 5.0),
        chunk_options: editor::ChunkOptions {
            auto_sort: true,
            can_merge_enabled: true,
            epg_map_enabled: true,
            probe_enabled: true,
        },
        ..Context::default()
    }
}

fn category(id: &str, name: &str, auto_enable: bool) -> SeriesCategory {
    SeriesCategory {
        category_id: json!(id),
        category_name: json!(name),
        auto_enable,
    }
}

fn xtream_staged(live_chunks: usize, series_categories: Vec<SeriesCategory>) -> Staged {
    Staged::Xtream(xtream::Outcome::Staged {
        stage_file: "/nonexistent/stage.jsonl".into(),
        live_enabled: true,
        vod_enabled: true,
        live_chunks,
        vod_chunks: 0,
        series_categories,
        previous_series_batch_no: Some("batch-0".into()),
    })
}

// SyncPipelineService::resolvePipeline()

#[laravel::test]
async fn a_playlist_without_content_plans_only_the_completion(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let playlist_id = fixture.playlist(Values::new()).await?;

    assert_eq!(plan(playlist_id).await?, ["sync_completed"]);
    let run_id = sync_pipeline::build_pipeline(playlist_id, Some(fixture.user_id), "full_sync").await?;
    let built = run(run_id).await?;
    assert_eq!(built.status, "pending");
    assert_eq!(built.phases, json!(["sync_completed"]));
    Ok(())
}

#[laravel::test]
async fn vod_and_series_phases_follow_their_toggles(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let vod = |values: Values| async {
        let id = fixture.playlist(values).await?;
        fixture.movie(id, true).await?;
        laravel::Result::<i64>::Ok(id)
    };
    let series = |values: Values| async {
        let id = fixture.playlist(values).await?;
        fixture.series(id, Values::new().set("enabled", true)).await?;
        laravel::Result::<i64>::Ok(id)
    };

    assert!(has(
        &plan(vod(Values::new().set("auto_fetch_vod_metadata", true)).await?).await?,
        "vod_metadata"
    ));
    assert!(!has(
        &plan(vod(Values::new().set("auto_fetch_vod_metadata", false)).await?).await?,
        "vod_metadata"
    ));
    assert!(has(
        &plan(series(Values::new().set("auto_fetch_series_metadata", true)).await?).await?,
        "series_metadata"
    ));

    // Probing replaces the STRM phases with their post-probe runs
    let probed = plan(
        vod(Values::new()
            .set("auto_sync_vod_stream_files", true)
            .set("auto_probe_vod_streams", true))
        .await?,
    )
    .await?;
    assert!(!has(&probed, "vod_strm"));
    assert!(has(&probed, "vod_probe") && has(&probed, "vod_strm_post_probe"));
    let probe_only = plan(
        vod(Values::new()
            .set("auto_sync_vod_stream_files", false)
            .set("auto_probe_vod_streams", true))
        .await?,
    )
    .await?;
    assert!(has(&probe_only, "vod_probe") && !has(&probe_only, "vod_strm_post_probe"));
    let series_probed = plan(
        series(
            Values::new()
                .set("auto_sync_series_stream_files", true)
                .set("auto_probe_vod_streams", true),
        )
        .await?,
    )
    .await?;
    assert!(!has(&series_probed, "series_strm"));
    assert!(has(&series_probed, "series_probe") && has(&series_probed, "series_strm_post_probe"));

    // Live housekeeping
    let merged = plan(
        fixture
            .playlist(Values::new().set("auto_merge_channels_enabled", true))
            .await?,
    )
    .await?;
    assert!(has(&merged, "channel_merge"));
    let unmerged = plan(
        fixture
            .playlist(Values::new().set("auto_merge_channels_enabled", false))
            .await?,
    )
    .await?;
    assert!(!has(&unmerged, "channel_merge"));
    let vod_merge = plan(
        fixture
            .playlist(
                Values::new()
                    .set("auto_merge_channels_enabled", false)
                    .set("auto_merge_config", Json(json!({"merge_vod": true}))),
            )
            .await?,
    )
    .await?;
    assert!(has(&vod_merge, "channel_merge"));
    assert!(has(
        &plan(fixture.playlist(Values::new().set("auto_probe_streams", true)).await?).await?,
        "live_probe"
    ));
    assert!(!has(
        &plan(fixture.playlist(Values::new().set("auto_probe_streams", false)).await?).await?,
        "live_probe"
    ));

    // Channel enable rules, only when one is on
    let rules = |enabled: bool| {
        Json(
            json!([{"enabled": enabled, "name": "No event", "target": "channels", "column": "title", "action": "disable", "pattern": "NO EVENT"}]),
        )
    };
    let enabled_rules = plan(
        fixture
            .playlist(
                Values::new()
                    .set(
                        "find_replace_rules",
                        Json(json!([{"enabled": true, "find_replace": "HD", "replace_with": ""}])),
                    )
                    .set("channel_enable_rules", rules(true)),
            )
            .await?,
    )
    .await?;
    assert!(position(&enabled_rules, "find_replace") < position(&enabled_rules, "channel_enable_rules"));
    let disabled_rules = plan(
        fixture
            .playlist(Values::new().set("channel_enable_rules", rules(false)))
            .await?,
    )
    .await?;
    assert!(!has(&disabled_rules, "channel_enable_rules"));

    // Series merge, only with merge_series
    let series_merge = plan(series(Values::new().set("auto_merge_channels_enabled", true)).await?).await?;
    assert!(!has(&series_merge, "series_merge"));

    // Media source matching needs VOD or series
    let media = |values: Values| values.set("prefer_media_server_sources", true);
    assert!(has(
        &plan(vod(media(Values::new())).await?).await?,
        "media_source_match"
    ));
    assert!(!has(
        &plan(vod(Values::new().set("prefer_media_server_sources", false)).await?).await?,
        "media_source_match"
    ));
    assert!(!has(
        &plan(fixture.playlist(media(Values::new())).await?).await?,
        "media_source_match"
    ));
    Ok(())
}

#[laravel::test]
async fn the_full_pipeline_runs_metadata_then_tmdb_then_strm(_app: Application) -> laravel::Result<()> {
    setting("tmdb_auto_lookup_on_import", json!(true)).await?;
    let fixture = fixture().await?;
    let both = |values: Values| async {
        let id = fixture.playlist(values).await?;
        fixture.movie(id, true).await?;
        fixture.series(id, Values::new().set("enabled", true)).await?;
        laravel::Result::<i64>::Ok(id)
    };

    let full = plan(
        both(
            Values::new()
                .set("auto_fetch_vod_metadata", true)
                .set("auto_sync_vod_stream_files", true)
                .set("auto_probe_vod_streams", true)
                .set("auto_fetch_series_metadata", true)
                .set("auto_sync_series_stream_files", true),
        )
        .await?,
    )
    .await?;
    assert_eq!(
        full,
        [
            "vod_metadata",
            "vod_probe",
            "series_metadata",
            "series_probe",
            "vod_tmdb",
            "series_tmdb",
            "vod_strm_post_probe",
            "series_strm_post_probe",
            "sync_completed",
        ]
    );

    // Find & replace cleans the titles TMDB searches and the STRM filenames
    let rules = Json(json!([{"enabled": true, "find_replace": "|FR ", "replace_with": ""}]));
    let cleaned = plan(
        both(
            Values::new()
                .set("auto_fetch_vod_metadata", true)
                .set("auto_sync_vod_stream_files", true)
                .set("auto_sync_series_stream_files", true)
                .set("find_replace_rules", rules),
        )
        .await?,
    )
    .await?;
    assert!(position(&cleaned, "find_replace") < position(&cleaned, "series_tmdb"));
    assert!(position(&cleaned, "find_replace") < position(&cleaned, "vod_strm"));
    assert!(position(&cleaned, "find_replace") < position(&cleaned, "series_strm"));
    assert_eq!(cleaned.last().map(String::as_str), Some("sync_completed"));

    // Merge and live probe before the STRM files
    let live = plan(
        both(
            Values::new()
                .set("auto_merge_channels_enabled", true)
                .set("auto_probe_streams", true)
                .set("auto_sync_vod_stream_files", true),
        )
        .await?,
    )
    .await?;
    assert!(position(&live, "channel_merge") < position(&live, "live_probe"));
    assert!(position(&live, "live_probe") < position(&live, "vod_strm"));

    // Series merge after the series' TMDB ids
    let merged = plan(both(Values::new().set("auto_merge_config", Json(json!({"merge_series": true})))).await?).await?;
    assert!(position(&merged, "series_tmdb") < position(&merged, "series_merge"));

    // Media source matching between TMDB and the STRM files
    let media = plan(
        both(
            Values::new()
                .set("prefer_media_server_sources", true)
                .set("auto_sync_vod_stream_files", true)
                .set("auto_fetch_vod_metadata", true),
        )
        .await?,
    )
    .await?;
    assert!(position(&media, "vod_tmdb") < position(&media, "media_source_match"));
    assert!(position(&media, "media_source_match") < position(&media, "vod_strm"));
    Ok(())
}

#[laravel::test]
async fn tmdb_lookups_of_new_disabled_content_follow_the_lookup_scope(_app: Application) -> laravel::Result<()> {
    setting("tmdb_auto_lookup_on_import", json!(true)).await?;
    let fixture = fixture().await?;
    let playlist_id = fixture.playlist(Values::new()).await?;
    fixture
        .channel(
            playlist_id,
            Values::new().set("is_vod", true).set("enabled", false).set("new", true),
        )
        .await?;
    fixture
        .series(playlist_id, Values::new().set("enabled", false).set("new", true))
        .await?;
    let with_vod = fixture.playlist(Values::new()).await?;
    fixture.movie(with_vod, true).await?;

    // Global lookup on: enabled VOD is looked up
    assert!(has(&plan(with_vod).await?, "vod_tmdb"));

    setting("tmdb_auto_lookup_all_new", json!("enabled")).await?;
    assert!(!has(&plan(playlist_id).await?, "vod_tmdb"));
    for scope in ["new", "both"] {
        setting("tmdb_auto_lookup_all_new", json!(scope)).await?;
        let phases = plan(playlist_id).await?;
        assert!(
            has(&phases, "vod_tmdb") && has(&phases, "series_tmdb"),
            "{scope}: {phases:?}"
        );
    }
    Ok(())
}

#[laravel::test]
async fn probes_cover_each_content_type_on_their_own(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;

    // Enabled episodes of a disabled series still get probed, without fetching series metadata
    let vod_only = fixture
        .playlist(
            Values::new()
                .set("auto_probe_vod_streams", true)
                .set("auto_fetch_series_metadata", true),
        )
        .await?;
    fixture.movie(vod_only, true).await?;
    let disabled = fixture.series(vod_only, Values::new().set("enabled", false)).await?;
    fixture.episode(vod_only, disabled, true).await?;
    let phases = plan(vod_only).await?;
    assert!(has(&phases, "vod_probe") && has(&phases, "series_probe"));
    assert!(!has(&phases, "series_metadata") && !has(&phases, "series_strm_post_probe"));

    // Disabled VOD is probed only with Include Disabled on
    let series_only = fixture
        .playlist(
            Values::new()
                .set("auto_probe_vod_streams", true)
                .set("auto_probe_vod_streams_include_disabled", true)
                .set("auto_fetch_vod_metadata", true),
        )
        .await?;
    fixture.series(series_only, Values::new().set("enabled", true)).await?;
    fixture.movie(series_only, false).await?;
    let phases = plan(series_only).await?;
    assert!(has(&phases, "vod_probe") && has(&phases, "series_probe"));
    assert!(!has(&phases, "vod_metadata"));
    db::table("playlists")
        .filter(col("id").eq(series_only))
        .update(Values::new().set("auto_probe_vod_streams_include_disabled", false))
        .await?;
    let phases = plan(series_only).await?;
    assert!(!has(&phases, "vod_probe") && has(&phases, "series_probe"));

    // Even with no series at all
    let disabled_vod = fixture
        .playlist(
            Values::new()
                .set("auto_probe_vod_streams", true)
                .set("auto_probe_vod_streams_include_disabled", true),
        )
        .await?;
    fixture.movie(disabled_vod, false).await?;
    assert!(has(&plan(disabled_vod).await?, "vod_probe"));
    Ok(())
}

#[laravel::test]
async fn disabled_failover_series_still_fetch_their_metadata(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let primary = fixture.playlist(Values::new()).await?;
    let primary_series = fixture.series(primary, Values::new().set("enabled", true)).await?;
    let backup = fixture
        .playlist(Values::new().set("auto_fetch_series_metadata", true))
        .await?;
    let backup_series = fixture.series(backup, Values::new().set("enabled", false)).await?;
    assert!(!has(&plan(backup).await?, "series_metadata"));

    db::table("series_failovers")
        .insert(
            Values::new()
                .set("user_id", fixture.user_id)
                .set("series_id", primary_series)
                .set("series_failover_id", backup_series)
                .set("sort", 1),
        )
        .await?;
    let phases = plan(backup).await?;
    assert!(has(&phases, "series_metadata") && !has(&phases, "series_strm"));
    Ok(())
}

#[laravel::test]
async fn an_import_run_expands_to_the_resolved_plan(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let started = |playlist_id: i64| {
        fixture.run(
            playlist_id,
            Values::new()
                .set("status", "running")
                .set("current_phase", "import")
                .set("phases", Json(json!(["import"])))
                .set("phase_statuses", Json(json!({}))),
        )
    };
    let playlist_id = fixture
        .playlist(
            Values::new()
                .set("auto_fetch_vod_metadata", true)
                .set("auto_sync_vod_stream_files", true),
        )
        .await?;
    fixture.movie(playlist_id, true).await?;
    let run_id = started(playlist_id).await?;
    sync_pipeline::expand_after_import(run_id, playlist_id).await?;
    assert_eq!(
        run(run_id).await?.phases,
        json!(["import", "vod_metadata", "vod_strm", "sync_completed"])
    );

    let empty = fixture.playlist(Values::new()).await?;
    let run_id = started(empty).await?;
    sync_pipeline::expand_after_import(run_id, empty).await?;
    assert_eq!(run(run_id).await?.phases, json!(["import", "sync_completed"]));
    Ok(())
}

// ProcessM3uImport::handle()

#[laravel::test]
async fn an_import_already_done_for_its_run_is_skipped(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.playlist(Values::new().set("status", "completed")).await?;
    let run_id = fixture
        .run(
            playlist_id,
            Values::new()
                .set("status", "running")
                .set("current_phase", "vod_metadata")
                .set("phases", Json(json!(["import", "vod_metadata", "sync_completed"])))
                .set("phase_statuses", Json(json!({"import": {"status": "completed"}}))),
        )
        .await?;

    editor::start(&Start {
        playlist_id,
        force: false,
        is_new: false,
        sync_run_id: Some(run_id),
        queued_at: app::support::app_time::instant().as_second() as f64,
    })
    .await?;

    assert_eq!(status(playlist_id).await?, "completed");
    queue.assert_not_pushed::<ImportM3uPlaylist>();
    Ok(())
}

#[laravel::test]
async fn an_xtream_import_queues_its_staging_with_the_playlist_settings(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let _broadcast = broadcast::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.xtream_playlist().await?;
    db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .update(Values::new().set(
            "url_find_replace_rules",
            Json(json!([
                {"enabled": true, "find": "http://", "replace_with": "https://", "use_regex": false},
                {"enabled": false, "find": "skipped"},
            ])),
        ))
        .await?;
    db::table("groups")
        .insert(
            Values::new()
                .set("name", "Sports")
                .set("name_internal", "Sports")
                .set("playlist_id", playlist_id)
                .set("user_id", fixture.user_id)
                .set("type", "live")
                .set("enabled", true),
        )
        .await?;
    // A deleted group enables none of its new channels
    db::table("groups")
        .insert(
            Values::new()
                .set("name", "Deleted")
                .set("name_internal", "Deleted")
                .set("playlist_id", playlist_id)
                .set("user_id", fixture.user_id)
                .set("type", "live")
                .set("enabled", true)
                .set("deleted_at", laravel::now()),
        )
        .await?;

    editor::start(&Start {
        playlist_id,
        force: true,
        is_new: false,
        sync_run_id: None,
        queued_at: 0.0,
    })
    .await?;

    assert_eq!(status(playlist_id).await?, "processing");
    let pushed = queue.pushed::<ImportXtreamPlaylist>();
    assert_eq!(pushed.len(), 1);
    let job = pushed[0].job();
    let options = serde_json::to_value(&job.options)?;
    assert_eq!(options["base_url"], "http://provider.example.test");
    assert_eq!(options["output"], "m3u8");
    assert_eq!(options["import_options"], json!(["live", "vod", "series"]));
    assert_eq!(options["selected_groups"], json!(["News"]));
    assert_eq!(options["enabled_live_groups"], json!(["Sports"]));
    assert_eq!(job.options.url_rules.len(), 1);
    assert!(job.options.auto_sort);
    let uuid: String = column("playlists", playlist_id, "uuid").await?;
    assert!(job.options.folder.ends_with(format!("playlist/{uuid}")));
    assert!(!job.context.backup);
    assert!(job.context.chunk_options.auto_sort);
    assert_eq!(job.context.mode, None);
    Ok(())
}

#[laravel::test]
async fn an_m3u_import_queues_its_staging_with_where_to_read_it(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let disk = laravel::storage::fake("local")?;
    disk.put("uploads/list.m3u", "#EXTM3U\n").await?;
    let fixture = fixture().await?;
    let playlist_id = fixture
        .playlist(
            Values::new()
                .set("url", "http://provider.example.test/get.php?type=m3u plus")
                .set("import_prefs", Json(json!({"ignored_file_types": [".mkv"]}))),
        )
        .await?;
    let uploaded = fixture
        .playlist(Values::new().set("uploads", "uploads/list.m3u"))
        .await?;

    for id in [playlist_id, uploaded] {
        editor::start(&Start {
            playlist_id: id,
            force: true,
            is_new: false,
            sync_run_id: None,
            queued_at: 0.0,
        })
        .await?;
    }

    let pushed = queue.pushed::<ImportM3uPlaylist>();
    assert_eq!(pushed.len(), 2);
    let downloaded = pushed[0].job();
    assert_eq!(
        serde_json::to_value(&downloaded.options.source)?,
        json!({
            "type": "download",
            "url": "http://provider.example.test/get.php?type=m3u%20plus",
            "timeout_seconds": 900,
        })
    );
    assert_eq!(downloaded.options.ignored_file_types, [".mkv"]);
    assert_eq!(downloaded.options.max_items, 50_001);
    assert_eq!(downloaded.context.mode.as_deref(), Some("m3u"));
    let file = serde_json::to_value(&pushed[1].job().options.source)?;
    assert_eq!(file["type"], "file");
    assert!(
        file["path"]
            .as_str()
            .is_some_and(|path| path.ends_with("uploads/list.m3u"))
    );
    Ok(())
}

#[laravel::test]
async fn only_an_admins_local_path_is_read(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let file = std::env::temp_dir().join(format!("{}.m3u", laravel::str::uuid()));
    std::fs::write(&file, "#EXTM3U\n")?;
    let path = file.display().to_string();
    let fixture = fixture().await?;
    let playlist_id = fixture.playlist(Values::new().set("url", path.as_str())).await?;
    let start = Start {
        playlist_id,
        force: true,
        is_new: false,
        sync_run_id: None,
        queued_at: 0.0,
    };

    // A user's path reads nothing (GHSA-22w2-rjf8-2px6)
    editor::start(&start).await?;
    db::table("users")
        .filter(col("id").eq(fixture.user_id))
        .update(Values::new().set("is_admin", true))
        .await?;
    // The first import never ran, as the queue is faked
    db::table("sync_runs")
        .filter(col("playlist_id").eq(playlist_id))
        .update(Values::new().set("status", "failed"))
        .await?;
    editor::start(&start).await?;

    let pushed = queue.pushed::<ImportM3uPlaylist>();
    assert_eq!(pushed.len(), 2);
    assert_eq!(
        serde_json::to_value(&pushed[0].job().options.source)?,
        json!({"type": "missing"})
    );
    assert_eq!(
        serde_json::to_value(&pushed[1].job().options.source)?,
        json!({"type": "file", "path": path})
    );

    std::fs::remove_file(file)?;
    Ok(())
}

/// GHSA-qx63-c4gw-jr24: every line of what a playlist URL answered became a channel's URL.
#[laravel::test]
async fn only_an_admins_sources_reach_private_addresses(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let _disk = laravel::storage::fake("local")?;
    let http = client::fake().with("*", "secret\n");
    let fixture = fixture().await?;
    let m3u = fixture
        .playlist(Values::new().set("url", "http://127.0.0.1:8080/list.m3u"))
        .await?;
    let xtream = fixture
        .playlist(Values::new().set("xtream", true).set(
            "xtream_config",
            Json(json!({"url": "http://127.0.0.1:8080", "username": "a", "password": "b", "import_options": ["live"]})),
        ))
        .await?;
    for playlist_id in [m3u, xtream] {
        editor::start(&Start {
            playlist_id,
            force: true,
            is_new: false,
            sync_run_id: None,
            queued_at: 0.0,
        })
        .await?;
    }
    let m3u = queue.pushed::<ImportM3uPlaylist>()[0].job().options.clone();
    let xtream = queue.pushed::<ImportXtreamPlaylist>()[0].job().options.clone();

    let refused = m3u::stage(&m3u).await.err().map(|failure| format!("{failure:?}"));
    assert!(refused.is_some_and(|message| message.contains("private/reserved IP")));
    let refused = xtream::stage(&xtream)
        .await
        .0
        .err()
        .map(|failure| format!("{failure:?}"));
    assert!(refused.is_some_and(|message| message.contains("private/reserved IP")));
    http.assert_nothing_sent();

    db::table("users")
        .filter(col("id").eq(fixture.user_id))
        .update(Values::new().set("is_admin", true))
        .await?;
    let _ = m3u::stage(&m3u).await;
    http.assert_sent(|request| request.url() == "http://127.0.0.1:8080/list.m3u");
    Ok(())
}

// PlaylistImportStaged

#[laravel::test]
async fn staged_rows_get_the_deferred_edits_then_the_chunk_import(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.xtream_playlist().await?;
    let bouquet = fixture
        .bouquet(
            Values::new()
                .set("playlist_id", playlist_id)
                .set("group_selections", Json(json!({"selected_groups": ["News"]}))),
        )
        .await?;

    editor::staged(
        playlist_id,
        "batch-1",
        &json!({
            "user_info": {"user_info": {"auth": 1}, "server_info": {"timezone": "Europe/London"}},
            "import_prefs": {"selected_groups": ["World News"]},
            "renames": [["live", [["News", "World News"]]]],
            "new_group_names": [["live", []], ["vod", []]],
        }),
        xtream_staged(3, vec![category("7", "Comedy", false)]),
        context(),
    )
    .await?;

    let user_info: Value = column("playlists", playlist_id, "xtream_status").await?;
    assert_eq!(user_info["user_info"]["auth"], 1);
    assert_eq!(
        column::<String>("playlists", playlist_id, "server_timezone").await?,
        "Europe/London"
    );
    let prefs: Value = column("playlists", playlist_id, "import_prefs").await?;
    assert_eq!(prefs["selected_groups"], json!(["World News"]));
    let selections: Value = column("bouquets", bouquet, "group_selections").await?;
    assert_eq!(selections["selected_groups"], json!(["World News"]));

    let pushed = queue.pushed::<ImportPlaylistChunks>();
    assert_eq!(pushed.len(), 1);
    let job = pushed[0].job();
    assert_eq!(
        (job.options.playlist_id, job.options.batch_no.as_str()),
        (playlist_id, "batch-1")
    );
    assert_eq!(job.options.live_chunks, 3);
    assert!(job.options.auto_sort);
    assert_eq!(job.context.series_categories[0].category_name, "Comedy");
    assert_eq!(job.context.previous_series_batch_no.as_deref(), Some("batch-0"));
    Ok(())
}

#[laravel::test]
async fn a_pre_sync_backup_runs_before_the_chunks(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.xtream_playlist().await?;

    editor::staged(
        playlist_id,
        "batch-1",
        &json!({}),
        xtream_staged(1, Vec::new()),
        Context {
            backup: true,
            ..context()
        },
    )
    .await?;

    queue.assert_not_pushed::<ImportPlaylistChunks>();
    queue.assert_pushed_where::<BackupBeforePlaylistImport>(|job| {
        job.playlist_id == playlist_id && job.options.batch_no == "batch-1" && job.context.backup
    });
    Ok(())
}

#[laravel::test]
async fn a_preprocessing_run_completes_the_playlist(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let _broadcast = broadcast::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.xtream_playlist().await?;

    editor::staged(
        playlist_id,
        "batch-1",
        &json!({}),
        Staged::Xtream(xtream::Outcome::Preprocessed {
            live_enabled: true,
            vod_enabled: false,
        }),
        context(),
    )
    .await?;

    assert_eq!(status(playlist_id).await?, "completed");
    assert_eq!(column::<f64>("playlists", playlist_id, "progress").await?, 100.0);
    assert_eq!(column::<f64>("playlists", playlist_id, "vod_progress").await?, 0.0);
    assert_eq!(fixture.titles().await?, ["Playlist Preprocessing Completed"]);
    Ok(())
}

#[laravel::test]
async fn a_staging_reset_after_it_was_queued_is_dropped(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.xtream_playlist().await?;
    let context = context();
    sync_reset::record_reset("Playlist", playlist_id).await?;

    editor::staged(
        playlist_id,
        "batch-1",
        &json!({"import_prefs": {"selected_groups": ["Changed"]}}),
        xtream_staged(0, Vec::new()),
        context,
    )
    .await?;

    let prefs: Value = column("playlists", playlist_id, "import_prefs").await?;
    assert_eq!(prefs["selected_groups"], json!(["News"]));
    queue.assert_not_pushed::<ImportPlaylistChunks>();
    Ok(())
}

#[laravel::test]
async fn rejected_m3u_lines_are_reported_before_the_chunks(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let _broadcast = broadcast::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.playlist(Values::new()).await?;

    editor::staged(
        playlist_id,
        "batch-1",
        &json!({}),
        Staged::M3u(m3u::Outcome::Staged {
            mode: "m3u",
            stage_file: "/nonexistent/stage.jsonl".into(),
            live_chunks: 2,
            max_hit: true,
            parse_errors: vec!["Line 3: bad".into()],
        }),
        Context {
            mode: Some("m3u".into()),
            ..context()
        },
    )
    .await?;

    let bell = fixture.bell().await?;
    assert_eq!(bell.len(), 1);
    assert!(bell[0].1.ends_with("Line 3: bad"));
    let pushed = queue.pushed::<ImportPlaylistChunks>();
    let job = pushed[0].job();
    assert_eq!((job.options.live_chunks, job.options.vod_chunks), (2, 0));
    assert!(job.context.max_hit);
    Ok(())
}

// PlaylistChannelsImported and PlaylistSeriesImported

#[laravel::test]
async fn imported_channels_hand_the_series_categories_on(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let _broadcast = broadcast::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.xtream_playlist().await?;

    editor::channels_imported(
        playlist_id,
        "batch-1",
        Context {
            live_enabled: true,
            vod_enabled: true,
            series_categories: vec![category("7", "Comedy", true), category("8", "Drama", false)],
            previous_series_batch_no: Some("batch-0".into()),
            ..context()
        },
    )
    .await?;

    let pushed = queue.pushed::<ImportPlaylistSeries>();
    assert_eq!(pushed.len(), 1);
    let job = pushed[0].job();
    assert_eq!(job.options.batch_no, "batch-1");
    assert_eq!(job.options.base_url, "http://provider.example.test");
    let names: Vec<&Value> = job
        .options
        .categories
        .iter()
        .map(|category| &category.category_name)
        .collect();
    assert_eq!(names, [&json!("Comedy"), &json!("Drama")]);
    assert_eq!(job.context.previous_series_batch_no.as_deref(), Some("batch-0"));
    queue.assert_not_pushed::<CompletePlaylistImport>();
    let processing: Value = column("playlists", playlist_id, "processing").await?;
    assert_eq!(processing["series_processing"], true);
    assert_eq!(column::<f64>("playlists", playlist_id, "series_progress").await?, 0.0);
    assert_eq!(fixture.titles().await?, ["Syncing Series"]);
    Ok(())
}

#[laravel::test]
async fn imports_without_series_queue_their_completion(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.xtream_playlist().await?;

    // An Xtream import without series categories
    editor::channels_imported(
        playlist_id,
        "batch-1",
        Context {
            live_enabled: true,
            vod_enabled: true,
            ..context()
        },
    )
    .await?;
    // An M3U import, which never imports series
    editor::channels_imported(
        playlist_id,
        "batch-2",
        Context {
            mode: Some("m3u".into()),
            max_hit: true,
            series_categories: vec![category("7", "Comedy", false)],
            ..context()
        },
    )
    .await?;
    // The series imported
    editor::series_imported(
        playlist_id,
        "batch-3",
        Context {
            live_enabled: true,
            vod_enabled: false,
            series_categories: vec![category("7", "Comedy", false)],
            previous_series_batch_no: Some("batch-0".into()),
            ..context()
        },
    )
    .await?;

    queue.assert_not_pushed::<ImportPlaylistSeries>();
    let pushed = queue.pushed::<CompletePlaylistImport>();
    let runs: Vec<_> = pushed
        .iter()
        .map(|pushed| {
            let options = &pushed.job().options;
            (
                options.batch_no.as_str(),
                options.max_hit,
                options.running_live_import,
                options.running_vod_import,
                options.running_series_import,
                options.previous_series_batch_no.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        runs,
        [
            ("batch-1", false, true, true, false, None),
            ("batch-2", true, true, true, false, None),
            ("batch-3", false, true, false, true, Some("batch-0")),
        ]
    );
    Ok(())
}

// PlaylistImportCompleted

#[laravel::test]
async fn a_completed_import_finishes_the_playlist_and_starts_its_pipeline(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let _broadcast = broadcast::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.xtream_playlist().await?;
    db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .update(Values::new().set("resync_attempt", 2).set("series_progress", 59).set(
            "auto_sync_to_custom_config",
            Json(json!([{"type": "series_categories", "groups": [5, 6]}])),
        ))
        .await?;

    editor::completed(
        playlist_id,
        complete::Outcome::Completed {
            completed_in: 12.5,
            removed_category_ids: vec![5],
        },
        Context {
            live_enabled: true,
            vod_enabled: false,
            series_categories: vec![category("7", "Comedy", false)],
            ..context()
        },
    )
    .await?;

    assert_eq!(status(playlist_id).await?, "completed");
    assert_eq!(column::<f64>("playlists", playlist_id, "sync_time").await?, 12.5);
    assert_eq!(column::<f64>("playlists", playlist_id, "progress").await?, 100.0);
    assert_eq!(column::<f64>("playlists", playlist_id, "series_progress").await?, 100.0);
    assert_eq!(column::<i16>("playlists", playlist_id, "resync_attempt").await?, 0);
    let rules: Value = column("playlists", playlist_id, "auto_sync_to_custom_config").await?;
    assert_eq!(rules[0]["groups"], json!([6]));
    assert_eq!(fixture.titles().await?, ["Playlist Synced"]);

    // A run of nothing but the completion, started
    let runs: Vec<i64> = db::table("sync_runs")
        .filter(col("playlist_id").eq(playlist_id))
        .pluck("id")
        .await?;
    assert_eq!(runs.len(), 1);
    let trigger: String = column("sync_runs", runs[0], "trigger").await?;
    assert_eq!(trigger, "full_sync");
    assert_eq!(queue.pushed::<SyncCompleted>().len(), 1);
    Ok(())
}

#[laravel::test]
async fn an_invalidated_import_fails_its_run_and_skips_the_resyncs(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let _broadcast = broadcast::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.xtream_playlist().await?;
    let run_id = fixture
        .run(
            playlist_id,
            Values::new()
                .set("status", "running")
                .set("current_phase", "import")
                .set("phases", Json(json!(["import"])))
                .set("phase_statuses", Json(json!({"import": "running"}))),
        )
        .await?;
    let reason = "The channel count would have been 1 after import, which is less than the current count of 5 minus the threshold of 2.";
    let canceled = || complete::Outcome::Canceled {
        completed_in: 1.0,
        reason: reason.into(),
        message: format!("Playlist Sync Invalidated: {reason}"),
    };

    // Alerts on, but invalidation alerts off
    setting("discord_alerts_enabled", json!(true)).await?;
    setting("discord_webhook_url", json!("https://discord.example.test/webhook")).await?;
    editor::completed(
        playlist_id,
        canceled(),
        Context {
            sync_run_id: Some(run_id),
            ..context()
        },
    )
    .await?;

    let failed = run(run_id).await?;
    assert_eq!(failed.status, "failed");
    assert!(failed.finished_at.is_some());
    assert_eq!(status(playlist_id).await?, "failed");
    assert_eq!(
        column::<String>("playlists", playlist_id, "errors").await?,
        format!("Playlist Sync Invalidated: {reason}")
    );
    // Its auto resyncs are used up
    assert_eq!(column::<i16>("playlists", playlist_id, "resync_attempt").await?, 3);
    assert_eq!(fixture.titles().await?, ["Playlist Sync Invalidated"]);
    queue.assert_not_pushed::<SendChatAlert>();

    setting("alerts_on_sync_invalidated", json!(true)).await?;
    editor::completed(playlist_id, canceled(), context()).await?;
    let alerts = queue.pushed::<SendChatAlert>();
    assert_eq!(alerts.len(), 1);
    let message = &alerts[0].job().message;
    assert!(message.starts_with(
        "[SYNC INVALIDATED] Playlist \"Provider\" sync was canceled: The channel count would have been 1"
    ));
    assert!(!message.contains("Playlist Sync Invalidated:"));
    Ok(())
}

// ProcessM3uImportComplete::createProviderEpg()

#[laravel::test]
async fn the_provider_epg_is_created_once_per_playlist(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let _broadcast = broadcast::fake();
    let fixture = fixture().await?;
    let provider = |url: &str| {
        fixture.playlist(Values::new().set("xtream", true).set(
            "xtream_config",
            Json(json!({"url": url, "username": "user", "password": "pass", "import_epg": true})),
        ))
    };
    let finish = |playlist_id: i64| {
        editor::completed(
            playlist_id,
            complete::Outcome::Completed {
                completed_in: 1.0,
                removed_category_ids: Vec::new(),
            },
            Context {
                live_enabled: true,
                ..context()
            },
        )
    };
    let url_epgs = |playlist_id: Option<i64>| async move {
        let rows: Vec<(Option<i64>, Option<String>)> = db::table("epgs")
            .select(["playlist_id", "url"])
            .filter(col("source_type").eq("url"))
            .when_some(playlist_id, |query, id| query.filter(col("playlist_id").eq(id)))
            .order_by(col("id").asc())
            .get()
            .await?;
        laravel::Result::<_>::Ok(rows)
    };

    // First import: created, tied to the playlist
    let first = provider("http://primary.example.com:8080").await?;
    finish(first).await?;
    assert_eq!(
        url_epgs(Some(first)).await?,
        [(
            Some(first),
            Some("http://primary.example.com:8080/xmltv.php?username=user&password=pass".to_owned())
        )]
    );
    assert!(fixture.titles().await?.contains(&"EPG created for Playlist".to_owned()));

    // The tied EPG survives DNS failover rewriting its host
    let failed_over = provider("http://new-host.example.com:8080").await?;
    fixture
        .epg(
            Values::new()
                .set("playlist_id", failed_over)
                .set("source_type", "url")
                .set(
                    "url",
                    "http://old-host.example.com:8080/xmltv.php?username=user&password=pass",
                ),
        )
        .await?;
    finish(failed_over).await?;
    assert_eq!(url_epgs(Some(failed_over)).await?.len(), 1);

    // An unlinked EPG with the same URL isn't recreated (nor relinked)
    db::table("epgs").filter(col("playlist_id").eq(first)).delete().await?;
    fixture
        .epg(Values::new().set("source_type", "url").set(
            "url",
            "http://primary.example.com:8080/xmltv.php?username=user&password=pass",
        ))
        .await?;
    finish(first).await?;
    assert_eq!(url_epgs(Some(first)).await?, []);

    // A Schedules Direct EPG tied to the playlist isn't the provider's
    let scheduled = provider("http://scheduled.example.com:8080").await?;
    fixture
        .epg(
            Values::new()
                .set("playlist_id", scheduled)
                .set("source_type", "schedules_direct"),
        )
        .await?;
    finish(scheduled).await?;
    assert_eq!(url_epgs(Some(scheduled)).await?.len(), 1);
    Ok(())
}

// PlaylistImportFailed

#[laravel::test]
async fn failures_are_reported_the_way_the_import_would(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let _broadcast = broadcast::fake();
    let fixture = fixture().await?;
    let fail = |failure: Failure| async {
        let playlist_id = fixture.xtream_playlist().await?;
        editor::failed(playlist_id, "batch-1", &json!({}), failure, &context()).await?;
        laravel::Result::<i64>::Ok(playlist_id)
    };
    let errors = |playlist_id: i64| column::<String>("playlists", playlist_id, "errors");
    let progress = |playlist_id: i64| column::<f64>("playlists", playlist_id, "progress");

    let provider = fail(Failure::SendError {
        message: "Error processing Live categories: nope".into(),
        error: "nope".into(),
    })
    .await?;
    assert_eq!(status(provider).await?, "failed");
    assert_eq!(errors(provider).await?, "nope");

    let chain = fail(Failure::Chain {
        message: "database went away".into(),
    })
    .await?;
    assert_eq!(status(chain).await?, "failed");
    assert_eq!(
        errors(chain).await?,
        "Error processing \"Provider\": database went away"
    );
    assert_eq!(progress(chain).await?, 100.0);

    let invalid = fail(Failure::InvalidFile).await?;
    assert_eq!(status(invalid).await?, "failed");
    assert!(errors(invalid).await?.starts_with("Invalid playlist file."));
    assert_eq!(progress(invalid).await?, 100.0);

    // The job itself died: only its alert, the playlist left as it was
    let fatal = fail(Failure::Fatal {
        message: "getPath(): Return value must be of type string, null returned".into(),
    })
    .await?;
    assert_eq!(status(fatal).await?, "processing");

    assert_eq!(fixture.titles().await?, ["Error processing \"Provider\""; 3]);
    assert_eq!(queue.pushed::<SyncCompleted>().len(), 3);
    queue.assert_not_pushed::<ProcessPlaylistImport>();
    Ok(())
}

#[laravel::test]
async fn a_failed_feed_fails_its_run_and_leaves_the_playlist_idle(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let _broadcast = broadcast::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture
        .playlist(
            Values::new()
                .set("url", "https://feed.invalid/native.m3u")
                .set("status", "processing"),
        )
        .await?;
    let run_id = fixture
        .run(
            playlist_id,
            Values::new()
                .set("status", "running")
                .set("current_phase", "import")
                .set("phases", Json(json!(["import"])))
                .set("phase_statuses", Json(json!({}))),
        )
        .await?;

    editor::failed(
        playlist_id,
        "batch-1",
        &json!({}),
        Failure::M3uException {
            message: "Synthetic feed connection failure".into(),
        },
        &Context {
            mode: Some("m3u".into()),
            sync_run_id: Some(run_id),
            ..context()
        },
    )
    .await?;

    assert_eq!(status(playlist_id).await?, "failed");
    assert_eq!(column::<f64>("playlists", playlist_id, "progress").await?, 100.0);
    let processing: Value = column("playlists", playlist_id, "processing").await?;
    assert_eq!(processing["live_processing"], false);
    assert_eq!(processing["vod_processing"], false);
    let failed = run(run_id).await?;
    assert_eq!(failed.status, "failed");
    assert!(failed.finished_at.is_some());
    assert_eq!(failed.phase_statuses["import"]["status"], "failed");
    assert!(
        failed
            .progress_message
            .as_deref()
            .is_some_and(|message| message.contains("Synthetic feed connection failure"))
    );
    let synced = queue.pushed::<SyncCompleted>();
    assert_eq!(synced.len(), 1);
    assert_eq!(synced[0].job().sync_run_id, None);
    assert_eq!(fixture.bell().await?.len(), 1);
    Ok(())
}

/// An Xtream provider down at its first request ends the import with a `SendError`, whose run
/// was left running for the next sync to pick up and complete as if it never failed (#1945).
/// Every failure now ends its run, so the next sync starts its own.
#[laravel::test]
async fn every_failure_fails_its_run_and_the_next_sync_starts_a_new_one(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let _broadcast = broadcast::fake();
    let fixture = fixture().await?;
    let failures = [
        Failure::SendError {
            message: "Error processing Live categories: Service Unavailable".into(),
            error: "Service Unavailable".into(),
        },
        Failure::Exception {
            message: "cURL error 28".into(),
        },
        Failure::InvalidFile,
        Failure::Fatal {
            message: "the job died".into(),
        },
    ];
    for failure in failures {
        let playlist_id = fixture.xtream_playlist().await?;
        let run_id = fixture
            .run(
                playlist_id,
                Values::new()
                    .set("status", "running")
                    .set("current_phase", "import")
                    .set("phases", Json(json!(["import"])))
                    .set("phase_statuses", Json(json!({}))),
            )
            .await?;
        let kind = format!("{failure:?}");
        editor::failed(
            playlist_id,
            "batch-1",
            &json!({}),
            failure,
            &Context {
                sync_run_id: Some(run_id),
                ..context()
            },
        )
        .await?;

        let failed = run(run_id).await?;
        assert_eq!(failed.status, "failed", "{kind}");
        assert!(failed.finished_at.is_some(), "{kind}");

        let next = sync_pipeline::start_import(
            &Started {
                playlist_id,
                user_id: Some(fixture.user_id),
                updated_at: None,
                trigger: "manual",
            },
            laravel::time::Timestamp::now(),
        )
        .await?;
        assert_ne!(next, run_id, "{kind}");
    }
    Ok(())
}

#[laravel::test]
async fn a_provider_5xx_retries_the_import_later(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let _broadcast = broadcast::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.xtream_playlist().await?;

    editor::chain_failed(playlist_id, None, "HTTP request returned status code 503").await?;

    let retries = queue.pushed::<ProcessPlaylistImport>();
    assert_eq!(retries.len(), 1);
    assert!(!retries[0].job().force);
    assert!((300..=900).contains(&retries[0].delay().as_secs()));
    assert_eq!(
        column::<i16>("playlists", playlist_id, "auto_retry_503_count").await?,
        1
    );

    // Not again inside the cooldown
    editor::chain_failed(playlist_id, None, "HTTP request returned status code 503").await?;
    assert_eq!(queue.pushed::<ProcessPlaylistImport>().len(), 1);
    Ok(())
}

// PlaylistImportDeferred::apply()

#[laravel::test]
async fn provider_renames_reach_bouquets_and_aliases_of_the_playlist(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let playlist_id = fixture
        .playlist(Values::new().set("import_prefs", Json(json!({}))))
        .await?;
    let other_playlist = fixture.playlist(Values::new()).await?;
    let bouquet = fixture
        .bouquet(Values::new().set("playlist_id", playlist_id).set(
            "group_selections",
            Json(json!({"selected_groups": ["Sports", "News"], "selected_vod_groups": ["Sports"]})),
        ))
        .await?;
    let other_bouquet = fixture
        .bouquet(
            Values::new()
                .set("playlist_id", other_playlist)
                .set("group_selections", Json(json!({"selected_groups": ["Sports"]}))),
        )
        .await?;
    let custom_playlist: i64 = db::table("custom_playlists")
        .insert_get_id(
            Values::new()
                .set("name", "CP")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", fixture.user_id),
            "id",
        )
        .await?;
    let custom_bouquet = fixture
        .bouquet(
            Values::new()
                .set("custom_playlist_id", custom_playlist)
                .set("group_selections", Json(json!({"selected_groups": ["Sports"]}))),
        )
        .await?;
    let alias = fixture
        .alias(
            playlist_id,
            json!({"selected_groups": ["Sports"], "sort_live_groups_custom": true, "live_group_order": ["Sports"]}),
        )
        .await?;

    deferred::apply(
        playlist_id,
        &json!({
            "import_prefs": {"selected_groups": ["Sports HD"]},
            "renames": [["live", [["Sports", "Sports HD"]]]],
        }),
    )
    .await?;

    let selections = |id: i64| column::<Value>("bouquets", id, "group_selections");
    let renamed = selections(bouquet).await?;
    assert_eq!(renamed["selected_groups"], json!(["Sports HD", "News"]));
    // A live rename leaves the VOD selections alone
    assert_eq!(renamed["selected_vod_groups"], json!(["Sports"]));
    assert_eq!(selections(other_bouquet).await?["selected_groups"], json!(["Sports"]));
    assert_eq!(selections(custom_bouquet).await?["selected_groups"], json!(["Sports"]));
    let filter: Value = column("playlist_aliases", alias, "group_filter").await?;
    assert_eq!(filter["selected_groups"], json!(["Sports HD"]));
    assert_eq!(filter["live_group_order"], json!(["Sports HD"]));
    let prefs: Value = column("playlists", playlist_id, "import_prefs").await?;
    assert_eq!(prefs["selected_groups"], json!(["Sports HD"]));
    Ok(())
}

#[laravel::test]
async fn a_series_category_rename_reaches_selections_bouquets_and_aliases(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let playlist_id = fixture
        .playlist(Values::new().set("import_prefs", Json(json!({"selected_categories": ["Comedy"]}))))
        .await?;
    let bouquet = fixture
        .bouquet(Values::new().set("playlist_id", playlist_id).set(
            "group_selections",
            Json(json!({"selected_categories": ["Comedy", "Drama"]})),
        ))
        .await?;
    let alias = fixture
        .alias(playlist_id, json!({"selected_categories": ["Comedy"]}))
        .await?;

    deferred::apply(
        playlist_id,
        &json!({
            "import_prefs": {"selected_categories": ["Stand-up"]},
            "renames": [["series", [["Comedy", "Stand-up"]]]],
        }),
    )
    .await?;

    let prefs: Value = column("playlists", playlist_id, "import_prefs").await?;
    assert_eq!(prefs["selected_categories"], json!(["Stand-up"]));
    let selections: Value = column("bouquets", bouquet, "group_selections").await?;
    assert_eq!(selections["selected_categories"], json!(["Stand-up", "Drama"]));
    let filter: Value = column("playlist_aliases", alias, "group_filter").await?;
    assert_eq!(filter["selected_categories"], json!(["Stand-up"]));
    Ok(())
}

#[laravel::test]
async fn a_merged_bouquet_renames_only_the_source_s_pairs(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let source_a = fixture.playlist(Values::new()).await?;
    let source_b = fixture.playlist(Values::new()).await?;
    let merged: i64 = db::table("merged_playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Merged")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", fixture.user_id),
            "id",
        )
        .await?;
    for source in [source_a, source_b] {
        db::table("merged_playlist_playlist")
            .insert(
                Values::new()
                    .set("merged_playlist_id", merged)
                    .set("playlist_id", source),
            )
            .await?;
    }
    let bouquet = fixture
        .bouquet(Values::new().set("merged_playlist_id", merged).set(
            "group_selections",
            Json(json!({"selected_groups": [
                {"playlist_id": source_a, "name": "Sports"},
                {"playlist_id": source_b, "name": "Sports"},
            ]})),
        ))
        .await?;

    deferred::apply(source_a, &json!({"renames": [["live", [["Sports", "Live Sports"]]]]})).await?;

    let selections: Value = column("bouquets", bouquet, "group_selections").await?;
    assert_eq!(
        selections["selected_groups"],
        json!([
            {"playlist_id": source_a, "name": "Live Sports"},
            {"playlist_id": source_b, "name": "Sports"},
        ])
    );
    Ok(())
}

#[laravel::test]
async fn new_groups_join_the_bouquets_that_auto_include_them(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let playlist_id = fixture.playlist(Values::new()).await?;
    let bouquet = |values: Values| fixture.bouquet(values.set("playlist_id", playlist_id));
    let existing = || Json(json!({"selected_groups": ["Existing"]}));
    let flagged = bouquet(
        Values::new()
            .set("auto_include_new_live", true)
            .set("group_selections", existing()),
    )
    .await?;
    let unflagged = bouquet(Values::new().set("group_selections", existing())).await?;
    let vod = bouquet(
        Values::new()
            .set("auto_include_new_live", false)
            .set("auto_include_new_vod", true),
    )
    .await?;
    let france = bouquet(
        Values::new()
            .set("auto_include_new_live", true)
            .set("auto_include_live_patterns", Json(json!(["^FR\\|"]))),
    )
    .await?;
    let latino = bouquet(
        Values::new()
            .set("auto_include_new_live", true)
            .set("auto_include_live_patterns", Json(json!(["^LAT\\|", "^(AR|MX)\\|"]))),
    )
    .await?;

    deferred::apply(
        playlist_id,
        &json!({"new_group_names": [
            ["live", ["FR| CANAL+ LIVE", "LAT| CHILE", "MX| TELEVISA", "ES| DAZN BALONCESTO"]],
            ["vod", ["Fresh VOD"]],
        ]}),
    )
    .await?;

    let selected = |id: i64, key: &'static str| async move {
        let selections: Option<Value> = column("bouquets", id, "group_selections").await?;
        laravel::Result::<Value>::Ok(selections.map_or(Value::Null, |selections| selections[key].clone()))
    };
    assert_eq!(
        selected(flagged, "selected_groups").await?,
        json!([
            "Existing",
            "FR| CANAL+ LIVE",
            "LAT| CHILE",
            "MX| TELEVISA",
            "ES| DAZN BALONCESTO"
        ])
    );
    assert_eq!(selected(unflagged, "selected_groups").await?, json!(["Existing"]));
    assert_eq!(selected(vod, "selected_vod_groups").await?, json!(["Fresh VOD"]));
    assert_eq!(selected(vod, "selected_groups").await?, Value::Null);
    assert_eq!(selected(france, "selected_groups").await?, json!(["FR| CANAL+ LIVE"]));
    assert_eq!(
        selected(latino, "selected_groups").await?,
        json!(["LAT| CHILE", "MX| TELEVISA"])
    );
    Ok(())
}

/// Two syncs of one playlist shared its run and its download, and broke each other (#1982).
#[laravel::test]
async fn a_sync_is_skipped_while_its_playlist_is_importing(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture
        .playlist(Values::new().set("url", "http://203.0.113.10/list.m3u"))
        .await?;
    let started = Started {
        playlist_id,
        user_id: Some(fixture.user_id),
        updated_at: None,
        trigger: "manual",
    };
    let sync = async |force: bool, retry: bool| -> laravel::Result<i64> {
        let run_id = sync_pipeline::start_import(&started, laravel::time::Timestamp::now()).await?;
        editor::start(&Start {
            playlist_id,
            force,
            is_new: false,
            sync_run_id: (!retry).then_some(run_id),
            queued_at: app::support::app_time::instant().as_second() as f64,
        })
        .await?;
        Ok(run_id)
    };

    let first = sync(false, false).await?;
    for (force, retry) in [(false, false), (true, false), (true, true)] {
        assert_eq!(sync(force, retry).await?, first);
    }
    assert_eq!(queue.pushed::<ImportM3uPlaylist>().len(), 1);

    // A reset or failed import's run has ended, so the next sync gets its own
    let import = queue.pushed::<ImportM3uPlaylist>()[0].job().context.clone();
    editor::failed(playlist_id, "batch-1", &json!({}), Failure::InvalidFile, &import).await?;
    assert_ne!(sync(true, false).await?, first);
    assert_eq!(queue.pushed::<ImportM3uPlaylist>().len(), 2);
    Ok(())
}

/// A provider's error page became the playlist's only channel, removing the others (#1984).
#[laravel::test]
async fn a_response_that_isnt_a_playlist_fails_the_import(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let _disk = laravel::storage::fake("local")?;
    let fixture = fixture().await?;
    let playlist_id = fixture
        .playlist(Values::new().set("url", "http://203.0.113.10/list.m3u"))
        .await?;
    editor::start(&Start {
        playlist_id,
        force: true,
        is_new: true,
        sync_run_id: None,
        queued_at: 0.0,
    })
    .await?;
    let options = queue.pushed::<ImportM3uPlaylist>()[0].job().options.clone();
    let playlist = "#EXTM3U\n#EXTINF:-1 tvg-id=\"1\",News\nhttp://203.0.113.10/1.ts\n";
    {
        let _http = client::fake().with("*", playlist);
        assert!(m3u::stage(&options).await.is_ok());
        assert_eq!(std::fs::read_to_string(&options.file)?, playlist);
    }

    for body in [
        "<!doctype html><html><body>See http://status.example.test</body></html>\n",
        "\u{feff}\n  <html>\n",
        r#"{"error": "http://provider.example.test is offline"}"#,
        "Feed temporarily offline\n",
    ] {
        let _http = client::fake().with("*", body);
        let failure = m3u::stage(&options).await.err();
        assert!(matches!(failure, Some(m3u::M3uFailure::InvalidFile)), "{body}");
        // The last good file stays
        assert_eq!(std::fs::read_to_string(&options.file)?, playlist);
    }
    // A plain list of URLs is still a playlist
    let _http = client::fake().with("*", "http://203.0.113.10/1.ts\n");
    assert!(m3u::stage(&options).await.is_ok());
    Ok(())
}

/// A download that arrived after "Reset status" still added its groups and moved the
/// playlist's progress on (#1990), and one that failed marked the playlist failed.
#[laravel::test]
async fn a_download_that_ends_after_a_reset_changes_nothing(_app: Application) -> laravel::Result<()> {
    let _broadcast = broadcast::fake();
    let _disk = laravel::storage::fake("local")?;
    let fixture = fixture().await?;
    let m3u = fixture
        .playlist(Values::new().set("url", "http://203.0.113.10/list.m3u"))
        .await?;
    // The chunk imports the staging queued
    let import = async |playlist_id: i64, reset: bool, answer: u16| -> laravel::Result<usize> {
        let queue = queue::fake();
        editor::start(&Start {
            playlist_id,
            force: true,
            is_new: false,
            sync_run_id: None,
            queued_at: sync_reset::now(),
        })
        .await?;
        let m3u = queue.pushed::<ImportM3uPlaylist>().first().map(|pushed| {
            let job = pushed.job();
            (job.options.clone(), job.context.clone())
        });
        let xtream = queue.pushed::<ImportXtreamPlaylist>().first().map(|pushed| {
            let job = pushed.job();
            (job.options.clone(), job.context.clone())
        });
        drop(queue);
        if reset {
            let playlist = Playlist::find(playlist_id).await?.or_abort(404)?;
            actions::reset(&playlist, laravel::time::Timestamp::now()).await?;
        }

        let queue = queue::fake().only::<ImportPlaylistChunks>();
        let _http = client::fake()
            .with(
                "*list.m3u",
                client::response()
                    .status(answer)
                    .body("#EXTM3U\n#EXTINF:-1 group-title=\"East\",Orchard\nhttp://203.0.113.10/1.ts\n"),
            )
            .with(
                "*categories",
                client::response()
                    .status(answer)
                    .json(json!([{"category_id": "1", "category_name": "East"}])),
            )
            .with(
                "*",
                client::response().json(json!([{"name": "Orchard", "stream_id": 1, "category_id": "1"}])),
            );
        if let Some((options, context)) = m3u {
            ImportM3uPlaylist { options, context }.dispatch_sync().await?;
        }
        if let Some((options, context)) = xtream {
            ImportXtreamPlaylist { options, context }.dispatch_sync().await?;
        }
        Ok(queue.pushed::<ImportPlaylistChunks>().len())
    };

    let mut playlists = vec![("m3u", m3u)];
    for content in ["live", "vod", "series"] {
        let config = json!({
            "url": "http://203.0.113.10",
            "username": "a",
            "password": "b",
            "import_options": [content],
        });
        let values = Values::new().set("xtream", true).set("xtream_config", Json(config));
        playlists.push((content, fixture.playlist(values).await?));
    }
    for (kind, playlist_id) in playlists {
        for answer in [200, 404] {
            assert_eq!(import(playlist_id, true, answer).await?, 0, "{kind} {answer}");
            assert_eq!(status(playlist_id).await?, "pending", "{kind} {answer}");
            for progress in ["progress", "vod_progress"] {
                let progress = column::<f64>("playlists", playlist_id, progress).await?;
                assert_eq!(progress, 0.0, "{kind} {answer}");
            }
            for table in ["groups", "source_groups", "categories", "source_categories"] {
                let rows = db::table(table)
                    .filter(col("playlist_id").eq(playlist_id))
                    .count()
                    .await?;
                assert_eq!(rows, 0, "{table}: {kind} {answer}");
            }
        }
    }
    assert!(fixture.titles().await?.is_empty());

    // The reset doesn't hold the next sync back
    assert_eq!(import(m3u, false, 200).await?, 1);
    let groups: Vec<String> = db::table("groups")
        .filter(col("playlist_id").eq(m3u))
        .pluck("name")
        .await?;
    assert_eq!(groups, ["East"]);
    Ok(())
}

/// An upload that isn't a playlist did the same (#1988).
#[laravel::test]
async fn a_file_that_isnt_a_playlist_fails_the_import(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let disk = laravel::storage::fake("local")?;
    let fixture = fixture().await?;
    let playlist_id = fixture
        .playlist(Values::new().set("uploads", "uploads/list.m3u"))
        .await?;
    disk.put("uploads/list.m3u", "#EXTM3U\n").await?;
    editor::start(&Start {
        playlist_id,
        force: true,
        is_new: true,
        sync_run_id: None,
        queued_at: 0.0,
    })
    .await?;
    let mut options = queue.pushed::<ImportM3uPlaylist>()[0].job().options.clone();

    let file = std::env::temp_dir().join(format!("{}.m3u", laravel::str::uuid()));
    options.source = m3u::Source::File { path: file.clone() };

    for body in ["This plain text is not an M3U playlist.\nNo entries.\n", "not M3U"] {
        std::fs::write(&file, body)?;
        let failure = m3u::stage(&options).await.err();
        assert!(matches!(failure, Some(m3u::M3uFailure::InvalidFile)), "{body}");
    }
    std::fs::write(&file, "#EXTM3U\n#EXTINF:-1,News\nhttp://203.0.113.10/1.ts\n")?;
    assert!(m3u::stage(&options).await.is_ok());
    std::fs::remove_file(file)?;
    Ok(())
}

/// The category a series moved to lists it, so the empty one it left doesn't keep it (#1989).
/// A series no category lists stays: an empty listing may be a provider's blip.
#[laravel::test]
async fn a_series_moves_out_of_a_category_left_empty(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let playlist_id = fixture.playlist(Values::new().set("xtream", true)).await?;
    let user_id: i64 = db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .value("user_id")
        .await?
        .or_abort(404)?;
    let sync = async |batch: &str, listings: [Value; 3]| -> laravel::Result<()> {
        let [first, second, third] = listings;
        let _http = client::fake()
            .with("*category_id=1", client::response().json(first))
            .with("*category_id=2", client::response().json(second))
            .with("*category_id=3", client::response().json(third));
        let options: series::Options = serde_json::from_value(json!({
            "playlist_id": playlist_id,
            "user_id": user_id,
            "batch_no": batch,
            "base_url": "http://203.0.113.10",
            "username": "user",
            "password": "pass",
            "user_agent": "test",
            "categories": [
                {"category_id": 1, "category_name": "North", "auto_enable": true},
                {"category_id": 2, "category_name": "South", "auto_enable": true},
                {"category_id": 3, "category_name": "East", "auto_enable": true},
            ],
        }))?;
        assert!(matches!(
            series::import(&options).await,
            Ok(series::Finished::Imported { .. })
        ));
        Ok(())
    };
    let show = |id: i64| json!({"series_id": id, "name": format!("Show {id}")});
    // id, provider's id, provider's category, category name, batch
    type Row = (i64, i64, i32, String, String);
    let rows = async || -> laravel::Result<Vec<Row>> {
        db::table("series")
            .join("categories", col("categories.id").eq(col("series.category_id")))
            .filter(col("series.playlist_id").eq(playlist_id))
            .order_by(col("series.source_series_id").asc())
            .select([
                "series.id",
                "series.source_series_id",
                "series.source_category_id",
                "categories.name",
                "series.import_batch_no",
            ])
            .get()
            .await
    };

    sync("one", [json!([show(51), show(54)]), json!([show(52)]), json!([])]).await?;
    let before = rows().await?;
    assert_eq!(before.len(), 3);

    sync("two", [json!([]), json!([show(51)]), json!([show(53)])]).await?;
    let after = rows().await?;
    let of = |id: i64| after.iter().find(|row| row.1 == id).cloned();
    assert_eq!(of(51), Some((before[0].0, 51, 2, "South".into(), "two".into())));
    // Listed nowhere, in a category that came back empty
    assert_eq!(of(54), Some((before[2].0, 54, 1, "North".into(), "two".into())));
    // Gone from a category that lists others: the cleanup's to remove
    assert_eq!(of(52).map(|row| row.4), Some("one".into()));
    Ok(())
}
