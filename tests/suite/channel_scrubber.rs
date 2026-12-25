//! A Channel Scrubber run (in place of the editor's `ProcessChannelScrubber` and
//! `ProcessChannelScrubberComplete`): the start and the checks it queues, the finish (the log,
//! the trimmed history, the post-scan Live merge) and a failed run. The checks themselves are
//! the scrubber parity suite's.

use app::jobs::{MergePlaylistChannels, ProcessChannelScrubber, ScrubChannels};
use app::playlist::channel_scrubber::{self, Started};
use app::support::app_time;
use laravel::broadcast;
use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::Value;

const BATCH: &str = "00000000-0000-4000-8000-000000000101";

struct Fixture {
    user_id: i64,
    playlist_id: i64,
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
    let playlist_id: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user_id),
            "id",
        )
        .await?;
    Ok(Fixture { user_id, playlist_id })
}

impl Fixture {
    async fn scrubber(&self, values: Values) -> laravel::Result<i64> {
        db::table("channel_scrubbers")
            .insert_get_id(
                values
                    .set("name", "Scrubber")
                    .set("user_id", self.user_id)
                    .set("check_method", "http"),
                "id",
            )
            .await
    }

    /// A scrubber mid-run (batch `BATCH`), with its log.
    async fn running(&self, values: Values) -> laravel::Result<Started> {
        let scrubber_id = self
            .scrubber(
                values
                    .set("playlist_id", self.playlist_id)
                    .set("uuid", db::raw!("{BATCH}::uuid"))
                    .set("channel_count", 12)
                    .set("dead_count", 2)
                    .set("progress", 95.0)
                    .set("processing", true),
            )
            .await?;
        let log_id = self.log(scrubber_id, "2026-12-08 12:00:00").await?;
        Ok(Started {
            scrubber_id,
            log_id,
            batch_no: BATCH.into(),
            start: app_time::instant(),
        })
    }

    async fn log(&self, scrubber_id: i64, created_at: &str) -> laravel::Result<i64> {
        db::table("channel_scrubber_logs")
            .insert_get_id(
                Values::new()
                    .set("channel_scrubber_id", scrubber_id)
                    .set("user_id", self.user_id)
                    .set("playlist_id", self.playlist_id)
                    .set("status", "processing")
                    .set("channel_count", 12)
                    .set("created_at", db::raw!("{created_at}::timestamp")),
                "id",
            )
            .await
    }

    async fn channel(&self, values: Values) -> laravel::Result<i64> {
        db::table("channels")
            .insert_get_id(
                values
                    .set("user_id", self.user_id)
                    .set("playlist_id", self.playlist_id)
                    .set("title", "Channel"),
                "id",
            )
            .await
    }

    async fn auto_merge(&self, config: Value) -> laravel::Result<()> {
        db::table("playlists")
            .filter(col("id").eq(self.playlist_id))
            .update(
                Values::new()
                    .set("auto_merge_channels_enabled", true)
                    .set("auto_merge_config", config),
            )
            .await?;
        Ok(())
    }
}

async fn status(table: &str, id: i64) -> laravel::Result<String> {
    Ok(db::table(table)
        .filter(col("id").eq(id))
        .value::<String>("status")
        .await?
        .expect("the row"))
}

/// The bell's notifications for the owner, as `(title, body)`.
async fn bell(fixture: &Fixture) -> laravel::Result<Vec<(String, String)>> {
    db::table("notifications")
        .select([
            db::raw!("data::json->>'title'").alias("title"),
            db::raw!("data::json->>'body'").alias("body"),
        ])
        .filter(col("notifiable_id").eq(fixture.user_id))
        .get()
        .await
}

#[laravel::test]
async fn starts_a_run_and_queues_its_checks(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ScrubChannels>();
    let _broadcasts = broadcast::fake();
    let fixture = fixture().await?;
    let mut live = vec![
        fixture.channel(Values::new().set("enabled", true)).await?,
        fixture.channel(Values::new().set("enabled", true)).await?,
    ];
    // Left out: a movie, a disabled channel (the scrubber doesn't scan all) and a failover clone
    fixture
        .channel(Values::new().set("enabled", true).set("is_vod", true))
        .await?;
    fixture.channel(Values::new().set("enabled", false)).await?;
    fixture
        .channel(Values::new().set("enabled", true).set("is_aio_failover_clone", true))
        .await?;
    let scrubber_id = fixture
        .scrubber(
            Values::new()
                .set("playlist_id", fixture.playlist_id)
                .set("probe_timeout", 4)
                .set("enable_live", true),
        )
        .await?;

    ProcessChannelScrubber {
        channel_scrubber_id: scrubber_id,
    }
    .dispatch_sync()
    .await?;

    let (uuid, scrubber_status, processing, progress, channel_count): (String, String, bool, f64, i64) =
        db::table("channel_scrubbers")
            .select([
                db::raw!("uuid::text").alias("uuid"),
                db::raw!("status").alias("status"),
                db::raw!("processing").alias("processing"),
                db::raw!("progress").alias("progress"),
                db::raw!("channel_count").alias("channel_count"),
            ])
            .filter(col("id").eq(scrubber_id))
            .first()
            .await?
            .expect("the scrubber");
    assert_eq!(
        (scrubber_status.as_str(), processing, progress, channel_count),
        ("processing", true, 3.0, 2)
    );
    let log_id: i64 = db::table("channel_scrubber_logs")
        .filter(col("channel_scrubber_id").eq(scrubber_id))
        .value("id")
        .await?
        .expect("the run's log");
    assert_eq!(status("channel_scrubber_logs", log_id).await?, "processing");

    let pushed = queue.pushed::<ScrubChannels>();
    assert_eq!(pushed.len(), 1);
    let scan = pushed[0].job();
    let mut channel_ids = scan.options.channel_ids.clone();
    channel_ids.sort_unstable();
    live.sort_unstable();
    assert_eq!(channel_ids, live);
    assert_eq!(
        (
            scan.options.total_channels,
            scan.options.probe_timeout,
            scan.options.enable_live,
            scan.options.log_id
        ),
        (2, 4, true, log_id)
    );
    assert_eq!(
        (scan.started.log_id, scan.started.batch_no.as_str()),
        (log_id, uuid.as_str())
    );

    assert_eq!(
        bell(&fixture).await?,
        [(
            "Channel Scrubber \"Scrubber\" started".to_owned(),
            "Scanning 2 channel(s). You will be notified when complete.".to_owned()
        )]
    );
    Ok(())
}

#[laravel::test]
async fn fails_a_scrubber_without_a_playlist(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ScrubChannels>();
    let fixture = fixture().await?;
    let scrubber_id = fixture.scrubber(Values::new()).await?;

    ProcessChannelScrubber {
        channel_scrubber_id: scrubber_id,
    }
    .dispatch_sync()
    .await?;

    let (errors, progress, processing): (String, f64, bool) = db::table("channel_scrubbers")
        .select(["errors", "progress", "processing"])
        .filter(col("id").eq(scrubber_id))
        .first()
        .await?
        .expect("the scrubber");
    assert_eq!(status("channel_scrubbers", scrubber_id).await?, "failed");
    assert_eq!(
        (errors.as_str(), progress, processing),
        ("No playlist associated with this scrubber.", 100.0, false)
    );
    queue.assert_not_pushed::<ScrubChannels>();
    Ok(())
}

#[laravel::test]
async fn completes_the_run_without_a_merge_when_the_setting_is_off(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<MergePlaylistChannels>();
    let _broadcasts = broadcast::fake();
    let fixture = fixture().await?;
    fixture.auto_merge(json!({"merge_key": "stream_id"})).await?;
    let started = fixture
        .running(Values::new().set("rebuild_failovers_after_scan", false))
        .await?;

    channel_scrubber::complete(&started, &app_time::timezone(None)).await?;

    queue.assert_not_pushed::<MergePlaylistChannels>();
    assert_eq!(status("channel_scrubbers", started.scrubber_id).await?, "completed");
    assert_eq!(status("channel_scrubber_logs", started.log_id).await?, "completed");
    let (dead_count, runtime): (i64, Option<f64>) = db::table("channel_scrubber_logs")
        .select(["dead_count", "runtime"])
        .filter(col("id").eq(started.log_id))
        .first()
        .await?
        .expect("the log");
    assert_eq!(dead_count, 2);
    assert!(runtime.is_some());
    let bell = bell(&fixture).await?;
    assert_eq!(bell.len(), 1);
    assert_eq!(bell[0].0, "Channel Scrubber \"Scrubber\" completed");
    assert!(
        bell[0]
            .1
            .starts_with("Checked 12 channel(s), found 2 dead link(s). Completed in "),
        "{}",
        bell[0].1
    );
    Ok(())
}

#[laravel::test]
async fn skips_the_merge_when_the_playlist_doesnt_auto_merge(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<MergePlaylistChannels>();
    let _broadcasts = broadcast::fake();
    let fixture = fixture().await?;
    let started = fixture
        .running(Values::new().set("rebuild_failovers_after_scan", true))
        .await?;

    channel_scrubber::complete(&started, &app_time::timezone(None)).await?;

    queue.assert_not_pushed::<MergePlaylistChannels>();
    assert_eq!(status("channel_scrubbers", started.scrubber_id).await?, "completed");
    Ok(())
}

#[laravel::test]
async fn rebuilds_only_the_live_merge_in_full_after_a_scan(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<MergePlaylistChannels>();
    let _broadcasts = broadcast::fake();
    let fixture = fixture().await?;
    // The VOD merge's TMDB key doesn't reach the Live merge
    fixture
        .auto_merge(json!({"merge_key": "tmdb_id", "merge_vod": true}))
        .await?;
    let started = fixture
        .running(Values::new().set("rebuild_failovers_after_scan", true))
        .await?;

    channel_scrubber::complete(&started, &app_time::timezone(None)).await?;

    let pushed = queue.pushed::<MergePlaylistChannels>();
    assert_eq!(pushed.len(), 1);
    let job = pushed[0].job();
    assert_eq!(job.playlist_id, fixture.playlist_id);
    assert_eq!(job.merges.len(), 1);
    let merge = &job.merges[0];
    assert_eq!(
        (
            merge.content_type.as_str(),
            merge.merge_key.as_str(),
            merge.new_channels_only,
            merge.force_complete_remerge
        ),
        ("live", "stream_id", Some(false), true)
    );
    let processing: bool = db::table("channel_scrubbers")
        .filter(col("id").eq(started.scrubber_id))
        .value("processing")
        .await?
        .expect("the scrubber");
    assert!(!processing);
    Ok(())
}

#[laravel::test]
async fn cancels_the_log_of_a_stale_or_cancelled_run(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<MergePlaylistChannels>();
    let fixture = fixture().await?;
    fixture.auto_merge(json!({"merge_key": "stream_id"})).await?;

    let stale = fixture
        .running(Values::new().set("rebuild_failovers_after_scan", true))
        .await?;
    let restarted = Started {
        batch_no: "stale-batch".into(),
        ..stale.clone()
    };
    channel_scrubber::complete(&restarted, &app_time::timezone(None)).await?;
    assert_eq!(status("channel_scrubber_logs", stale.log_id).await?, "cancelled");
    assert_eq!(status("channel_scrubbers", stale.scrubber_id).await?, "pending");

    let cancelled = fixture
        .running(
            Values::new()
                .set("rebuild_failovers_after_scan", true)
                .set("status", "cancelled"),
        )
        .await?;
    channel_scrubber::complete(&cancelled, &app_time::timezone(None)).await?;
    assert_eq!(status("channel_scrubber_logs", cancelled.log_id).await?, "cancelled");

    queue.assert_not_pushed::<MergePlaylistChannels>();
    Ok(())
}

#[laravel::test]
async fn keeps_the_newest_fifteen_logs(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake().only::<MergePlaylistChannels>();
    let _broadcasts = broadcast::fake();
    let fixture = fixture().await?;
    let started = fixture.running(Values::new()).await?;
    // 17 logs in all: two older than the run's, fourteen newer
    let oldest = [
        fixture.log(started.scrubber_id, "2026-12-01 00:00:00").await?,
        fixture.log(started.scrubber_id, "2026-12-02 00:00:00").await?,
    ];
    for day in 0..14 {
        fixture
            .log(started.scrubber_id, &format!("2026-12-09 00:{day:02}:00"))
            .await?;
    }

    channel_scrubber::complete(&started, &app_time::timezone(None)).await?;

    let remaining: Vec<i64> = db::table("channel_scrubber_logs")
        .filter(col("channel_scrubber_id").eq(started.scrubber_id))
        .pluck("id")
        .await?;
    assert_eq!(remaining.len(), 15);
    assert!(oldest.iter().all(|id| !remaining.contains(id)));
    assert!(remaining.contains(&started.log_id));
    Ok(())
}

#[laravel::test]
async fn fails_the_scrubber_when_its_checks_failed(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let fixture = fixture().await?;
    let started = fixture.running(Values::new()).await?;

    channel_scrubber::fail(started.scrubber_id, "connection refused", &app_time::timezone(None)).await?;

    let (errors, processing): (String, bool) = db::table("channel_scrubbers")
        .select(["errors", "processing"])
        .filter(col("id").eq(started.scrubber_id))
        .first()
        .await?
        .expect("the scrubber");
    assert_eq!(status("channel_scrubbers", started.scrubber_id).await?, "failed");
    assert_eq!(
        (errors.as_str(), processing),
        ("Error running scrubber \"Scrubber\": connection refused", false)
    );
    assert_eq!(
        bell(&fixture).await?,
        [(
            "Channel Scrubber \"Scrubber\" failed".to_owned(),
            "Error running scrubber \"Scrubber\": connection refused".to_owned()
        )]
    );
    Ok(())
}

#[laravel::test]
async fn scanning_failovers_checks_the_channels_in_use_and_retries_dead_ones(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ScrubChannels>();
    let _broadcasts = broadcast::fake();
    let fixture = fixture().await?;
    let primary = fixture.channel(Values::new().set("enabled", true)).await?;
    let backup = fixture.channel(Values::new().set("enabled", false)).await?;
    let dead = fixture
        .channel(
            Values::new()
                .set("enabled", false)
                .set("last_scrubber_live", false)
                .set("last_scrubbed_at", db::raw!("'2026-12-20 03:00:00'::timestamp")),
        )
        .await?;
    // Left out: a disabled channel in no failover, one that recovered, one found dead before
    // the retries were reset, and a backup in another playlist
    fixture.channel(Values::new().set("enabled", false)).await?;
    fixture
        .channel(Values::new().set("enabled", false).set("last_scrubber_live", true))
        .await?;
    fixture
        .channel(
            Values::new()
                .set("enabled", false)
                .set("last_scrubber_live", false)
                .set("last_scrubbed_at", db::raw!("'2026-12-01 03:00:00'::timestamp")),
        )
        .await?;
    let elsewhere: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Other")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", fixture.user_id),
            "id",
        )
        .await?;
    let other_backup: i64 = db::table("channels")
        .insert_get_id(
            Values::new()
                .set("user_id", fixture.user_id)
                .set("playlist_id", elsewhere)
                .set("title", "Channel")
                .set("enabled", false),
            "id",
        )
        .await?;
    for failover in [backup, other_backup] {
        db::table("channel_failovers")
            .insert(
                Values::new()
                    .set("user_id", fixture.user_id)
                    .set("channel_id", primary)
                    .set("channel_failover_id", failover),
            )
            .await?;
    }
    let scrubber_id = fixture
        .scrubber(
            Values::new()
                .set("playlist_id", fixture.playlist_id)
                .set("scan_failovers", true)
                .set("save_stream_stats", true)
                .set("recovery_reset_at", db::raw!("'2026-12-10 00:00:00'::timestamp")),
        )
        .await?;

    ProcessChannelScrubber {
        channel_scrubber_id: scrubber_id,
    }
    .dispatch_sync()
    .await?;

    let pushed = queue.pushed::<ScrubChannels>();
    let scan = pushed[0].job();
    let mut channel_ids = scan.options.channel_ids.clone();
    channel_ids.sort_unstable();
    let mut expected = vec![primary, backup, dead];
    expected.sort_unstable();
    assert_eq!(channel_ids, expected);
    assert_eq!(scan.options.total_channels, 3);
    assert!(scan.options.save_stream_stats);
    Ok(())
}

#[laravel::test]
async fn a_checks_stream_stats_dont_replace_a_newer_probe(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let timezone = laravel::time::tz::TimeZone::UTC;
    let stats =
        serde_json::json!([{"stream": {"codec_type": "video", "codec_name": "h264", "width": 1920, "height": 1080}}]);
    let unprobed = fixture.channel(Values::new()).await?;
    app::playlist::stream_probe::save_sampled_channel_stats(unprobed, None, &stats, &timezone).await?;
    let saved: Option<Value> = db::table("channels")
        .filter(col("id").eq(unprobed))
        .value("stream_stats")
        .await?;
    assert_eq!(saved, Some(stats.clone()));
    // Still unprobed, so the probe of unprobed channels gives it a full probe
    let stamped = db::table("channels")
        .filter(col("id").eq(unprobed) & col("stream_stats_probed_at").is_not_null())
        .count()
        .await?;
    assert_eq!(stamped, 0);

    // A probed channel's stats are refreshed, and its probe time with them
    let probed = fixture
        .channel(
            Values::new()
                .set("stream_stats", serde_json::json!([]))
                .set("stream_stats_probed_at", db::raw!("'2026-01-01 00:00:00'::timestamp")),
        )
        .await?;
    let seen = laravel::time::Timestamp::from_second(1_767_225_600).expect("a time");
    app::playlist::stream_probe::save_sampled_channel_stats(probed, Some(seen), &stats, &timezone).await?;
    let refreshed = db::table("channels")
        .filter(col("id").eq(probed) & col("stream_stats_probed_at").gt(db::raw!("'2026-01-01 00:00:00'::timestamp")))
        .count()
        .await?;
    assert_eq!(refreshed, 1);

    // A full probe stamped it after the check read the channel
    let reprobed = fixture
        .channel(
            Values::new()
                .set("stream_stats", serde_json::json!([]))
                .set("stream_stats_probed_at", db::raw!("'2026-12-24 01:00:00'::timestamp")),
        )
        .await?;
    app::playlist::stream_probe::save_sampled_channel_stats(reprobed, None, &stats, &timezone).await?;
    let kept: Option<Value> = db::table("channels")
        .filter(col("id").eq(reprobed))
        .value("stream_stats")
        .await?;
    assert_eq!(kept, Some(serde_json::json!([])));
    Ok(())
}

#[laravel::test]
async fn the_scrubber_uses_the_custom_streams_account(_app: Application) -> laravel::Result<()> {
    use std::time::Duration;

    use app::playlist::import::provider::{Provider, Throttle};
    use laravel::task::timeout;

    let _http = laravel::http::client::fake().with("*", 200);
    let _broadcasts = broadcast::fake();
    let fixture = fixture().await?;
    db::table("users")
        .filter(col("id").eq(fixture.user_id))
        .update(Values::new().set("is_admin", true))
        .await?;
    let origin = format!("https://{}.test", laravel::str::uuid());
    fixture
        .channel(
            Values::new()
                .set("enabled", true)
                .set("url", format!("{origin}/live/original/pass/1.ts"))
                .set("url_custom", format!("{origin}/live/custom/pass/1.ts")),
        )
        .await?;
    let id = fixture
        .scrubber(Values::new().set("playlist_id", fixture.playlist_id))
        .await?;
    let timezone = laravel::time::tz::TimeZone::UTC;
    let (mut options, _) = channel_scrubber::start(id, &timezone).await?.expect("scrubber started");
    let imports = Provider {
        user_agent: "Test".into(),
        verify_tls: true,
        throttle: Throttle {
            enabled: true,
            max_concurrent: 1,
            delay_ms: 0,
        },
    };
    options.throttle = imports.throttle.clone();

    let custom = format!("{origin}/xmltv.php?username=custom&password=pass");
    imports
        .throttled_task(Some(&custom), || async {
            assert!(
                timeout(Duration::from_millis(200), channel_scrubber::scrub(&options, &timezone))
                    .await
                    .is_err()
            );
        })
        .await;
    let original = format!("{origin}/xmltv.php?username=original&password=pass");
    let counts = imports
        .throttled_task(Some(&original), || async {
            timeout(Duration::from_secs(3), channel_scrubber::scrub(&options, &timezone)).await
        })
        .await
        .expect("the original account blocked the override")?;
    assert_eq!(counts.live, 1);
    Ok(())
}
