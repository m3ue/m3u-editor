//! The DVR scheduler tick (`dvr.tick`), a recording's start or resume on the proxy (faked)
//! (`dvr.start`), and the deep scan that matches the enabled rules against the guide
//! (`dvr.deep_scan`).

use app::dvr::recording::Recording;
use app::dvr::scheduler::Scheduler;
use app::dvr::tick;
use app::jobs::{DvrDeepScan, StartDvrRecording, StopDvrRecording};
use app::models::DvrRecordingRule;
use app::support::settings::GeneralSettings;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel::{broadcast, queue};
use serde_json::{Value, json};

const DIRECT_URL: &str = "http://direct.example.com/stream.ts";

/// `now()` moved by this many minutes, to the second.
fn from_now(minutes: i64) -> Timestamp {
    Timestamp::from_second(laravel::now().timestamp().as_second() + minutes * 60).expect("a timestamp")
}

struct Fixture {
    user_id: i64,
    playlist_id: i64,
    setting_id: i64,
    channel_id: i64,
    epg_id: i64,
    /// This test's recording ids start past it: the start and stop locks live in the shared
    /// Redis, where tests running side by side would otherwise share recording 1's.
    base_id: i64,
}

impl Fixture {
    async fn new(base_id: i64, setting: Values) -> laravel::Result<Self> {
        let user_id: i64 = db::table("users")
            .insert_get_id(
                Values::new()
                    .set("name", "dvr")
                    .set("email", format!("dvr-{}@example.test", laravel::str::uuid()))
                    .set("password", "secret"),
                "id",
            )
            .await?;
        let playlist_id: i64 = db::table("playlists")
            .insert_get_id(
                Values::new()
                    .set("name", "TV")
                    .set("uuid", laravel::str::uuid().to_string())
                    .set("user_id", user_id),
                "id",
            )
            .await?;
        let setting_id = db::table("dvr_settings")
            .insert_get_id(
                setting
                    .set("user_id", user_id)
                    .set("playlist_id", playlist_id)
                    .set("enabled", true)
                    .set("default_start_early_seconds", 0)
                    .set("default_end_late_seconds", 0),
                "id",
            )
            .await?;
        let epg_id: i64 = db::table("epgs")
            .insert_get_id(Values::new().set("name", "Guide").set("user_id", user_id), "id")
            .await?;
        let epg_channel_id: i64 = db::table("epg_channels")
            .insert_get_id(
                Values::new()
                    .set("name", "Test Channel")
                    .set("epg_id", epg_id)
                    .set("user_id", user_id)
                    .set("channel_id", "test.channel"),
                "id",
            )
            .await?;
        let channel_id = db::table("channels")
            .insert_get_id(
                Values::new()
                    .set("user_id", user_id)
                    .set("playlist_id", playlist_id)
                    .set("title", "Test Channel")
                    .set("name", "Test Channel")
                    .set("enabled", true)
                    .set("url", DIRECT_URL)
                    .set("epg_channel_id", epg_channel_id),
                "id",
            )
            .await?;
        Ok(Self {
            user_id,
            playlist_id,
            setting_id,
            channel_id,
            epg_id,
            base_id,
        })
    }

    /// Recording `n` of this fixture, on its channel, with this status and window (minutes
    /// from now).
    async fn recording(
        &self,
        n: i64,
        status: &str,
        window: (i64, i64),
        values: impl FnOnce(Values) -> Values,
    ) -> laravel::Result<i64> {
        let id = self.base_id + n;
        db::table("dvr_recordings")
            .insert(values(
                Values::new()
                    .set("id", id)
                    .set("uuid", laravel::str::uuid())
                    .set("user_id", self.user_id)
                    .set("dvr_setting_id", self.setting_id)
                    .set("channel_id", self.channel_id)
                    .set("title", format!("Show {n}"))
                    .set("status", status)
                    .set("scheduled_start", from_now(window.0))
                    .set("scheduled_end", from_now(window.1)),
            ))
            .await?;
        Ok(id)
    }

    async fn rule(&self, values: Values) -> laravel::Result<i64> {
        db::table("dvr_recording_rules")
            .insert_get_id(
                values
                    .set("user_id", self.user_id)
                    .set("dvr_setting_id", self.setting_id),
                "id",
            )
            .await
    }

    /// A programme on the fixture's guide channel, its window in minutes from now.
    async fn programme(&self, title: &str, window: (i64, i64)) -> laravel::Result<i64> {
        self.episode(title, window, Values::new()).await
    }

    /// A programme with these extra columns (an episode's season and number, say).
    async fn episode(&self, title: &str, window: (i64, i64), values: Values) -> laravel::Result<i64> {
        db::table("epg_programmes")
            .insert_get_id(
                values
                    .set("epg_id", self.epg_id)
                    .set("epg_channel_id", "test.channel")
                    .set("title", title)
                    .set("start_time", from_now(window.0))
                    .set("end_time", from_now(window.1)),
                "id",
            )
            .await
    }

    async fn row(&self, id: i64) -> laravel::Result<Recording> {
        Ok(Recording::find(id).await?.expect("the recording"))
    }

    async fn error_message(&self, id: i64) -> laravel::Result<Option<String>> {
        Ok(db::table("dvr_recordings")
            .filter(col("id").eq(id))
            .value::<Option<String>>("error_message")
            .await?
            .flatten())
    }

    async fn rule_recordings(&self, rule_id: i64) -> laravel::Result<u64> {
        db::table("dvr_recordings")
            .filter(col("dvr_recording_rule_id").eq(rule_id))
            .count()
            .await
    }

    async fn rule_enabled(&self, rule_id: i64) -> laravel::Result<bool> {
        Ok(db::table("dvr_recording_rules")
            .filter(col("id").eq(rule_id))
            .value::<bool>("enabled")
            .await?
            .expect("the rule"))
    }

    /// The owner's bell, as `(title, body)`.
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

    /// The playlist's TV notifications, as `(title, status)`.
    async fn tv(&self) -> laravel::Result<Vec<(String, String)>> {
        db::table("tv_notifications")
            .select(["title", "status"])
            .filter(col("notifiable_type").eq("playlist") & col("notifiable_id").eq(self.playlist_id))
            .get()
            .await
    }
}

async fn run_tick() -> laravel::Result<()> {
    let timezone = GeneralSettings::load().await?.timezone();
    tick::tick(laravel::now().timestamp(), &timezone).await;
    Ok(())
}

async fn match_rules(lookahead_minutes: i64) -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    Scheduler {
        now: laravel::now().timestamp(),
        timezone: settings.timezone(),
        settings: &settings,
    }
    .match_and_schedule(lookahead_minutes, None)
    .await
}

fn started(queue: &queue::QueueFake) -> Vec<(i64, bool)> {
    queue
        .pushed::<StartDvrRecording>()
        .iter()
        .map(|job| (job.job().recording_id, job.job().resume))
        .collect()
}

/// The proxy with nothing open for the channel, starting broadcasts with `status`.
fn proxy(status: u16) -> client::HttpFake {
    client::fake()
        .with(
            "/streams/by-metadata*",
            json!({"matching_streams": [], "total_matching": 0}),
        )
        .with(
            "/broadcast/*/start",
            client::response().status(status).json(json!({"status": "running"})),
        )
        .prevent_stray_requests()
}

fn broadcast_payload(http: &client::HttpFake) -> Value {
    http.sent()
        .into_iter()
        .find(|request| request.url().ends_with("/start"))
        .expect("a broadcast start")
        .json()
        .expect("a JSON body")
}

#[laravel::test]
async fn ticks_start_what_is_due_within_capacity_highest_priority_first(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let queue = queue::fake();
    let fixture = Fixture::new(910_000, Values::new().set("max_concurrent_recordings", 2)).await?;

    // One slot already taken, three due (one free slot), one later, one whose window passed
    fixture
        .recording(1, "recording", (-30, 30), |values| {
            values.set("actual_start", from_now(0))
        })
        .await?;
    let low = fixture
        .rule(Values::new().set("type", "series").set("priority", 10))
        .await?;
    let high = fixture
        .rule(Values::new().set("type", "series").set("priority", 100))
        .await?;
    let middle = fixture
        .rule(Values::new().set("type", "series").set("priority", 50))
        .await?;
    for (n, rule) in [(2, low), (3, high), (4, middle)] {
        fixture
            .recording(n, "scheduled", (-1, 60), |values| {
                values.set("dvr_recording_rule_id", rule)
            })
            .await?;
    }
    fixture.recording(5, "scheduled", (60, 120), |values| values).await?;
    let missed = fixture.recording(6, "scheduled", (-120, -60), |values| values).await?;

    run_tick().await?;

    assert_eq!(started(&queue), vec![(fixture.base_id + 3, false)]);
    assert_eq!(fixture.row(missed).await?.status, "failed");
    let error = fixture.error_message(missed).await?;
    assert!(
        error
            .as_deref()
            .is_some_and(|message| message.contains("Missed recording window")),
        "{error:?}"
    );

    // Starts already queued count against the setting's slots
    let fixture = Fixture::new(910_100, Values::new().set("max_concurrent_recordings", 1)).await?;
    let queue = queue::fake();
    for n in 1..=2 {
        fixture.recording(n, "scheduled", (-1, 60), |values| values).await?;
    }

    run_tick().await?;

    // Only this setting's: the fresh fake forgets the first part's start, still scheduled
    let ours = started(&queue)
        .into_iter()
        .filter(|(id, _)| (fixture.base_id..fixture.base_id + 100).contains(id))
        .count();
    assert_eq!(ours, 1);
    Ok(())
}

#[laravel::test]
async fn ticks_start_no_more_than_a_guest_has_slots_for(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let queue = queue::fake();
    let fixture = Fixture::new(910_200, Values::new().set("max_concurrent_recordings", 10)).await?;
    let guest: i64 = db::table("playlist_auths")
        .insert_get_id(
            Values::new()
                .set("name", "Guest")
                .set("user_id", fixture.user_id)
                .set("username", format!("guest-{}", laravel::str::uuid()))
                .set("password", "secret")
                .set("dvr_max_concurrent_recordings", 2),
            "id",
        )
        .await?;
    fixture
        .recording(1, "recording", (-30, 30), |values| {
            values.set("playlist_auth_id", guest).set("actual_start", from_now(0))
        })
        .await?;
    for n in 2..=4 {
        fixture
            .recording(n, "scheduled", (-1, 60), |values| values.set("playlist_auth_id", guest))
            .await?;
    }

    run_tick().await?;

    assert_eq!(started(&queue).len(), 1);
    Ok(())
}

#[laravel::test]
async fn ticks_stop_ended_recordings(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let queue = queue::fake();
    let fixture = Fixture::new(910_300, Values::new()).await?;
    let ended = fixture
        .recording(1, "recording", (-60, -5), |values| {
            values.set("actual_start", from_now(-60))
        })
        .await?;

    run_tick().await?;

    let stopped: Vec<i64> = queue
        .pushed::<StopDvrRecording>()
        .iter()
        .map(|job| job.job().recording_id)
        .collect();
    assert_eq!(stopped, vec![ended]);
    assert!(started(&queue).is_empty());
    Ok(())
}

#[laravel::test]
async fn ticks_resume_recordings_the_proxy_lost(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let fixture = Fixture::new(910_400, Values::new()).await?;
    let lost = fixture
        .recording(1, "recording", (-10, 20), |values| {
            values
                .set("proxy_network_id", "lost-net")
                .set("actual_start", from_now(-10))
        })
        .await?;

    // The proxy has other broadcasts only: resumed
    let queue = queue::fake();
    let _http = client::fake().with("/broadcast", json!({"broadcasts": [{"network_id": "other-net"}]}));
    run_tick().await?;
    assert_eq!(started(&queue), vec![(lost, true)]);

    // Still running on the proxy: left alone
    let queue = queue::fake();
    let _http = client::fake().with("/broadcast", json!({"broadcasts": [{"network_id": "lost-net"}]}));
    run_tick().await?;
    assert!(started(&queue).is_empty());

    // The proxy can't be asked: nothing taken as missing
    let queue = queue::fake();
    let _http = client::fake().with("/broadcast", 500);
    run_tick().await?;
    assert!(started(&queue).is_empty());

    // Only just started: the proxy isn't even asked
    db::table("dvr_recordings")
        .filter(col("id").eq(lost))
        .update(Values::new().set(
            "actual_start",
            Timestamp::from_second(laravel::now().timestamp().as_second() - 10)?,
        ))
        .await?;
    let queue = queue::fake();
    let http = client::fake().prevent_stray_requests();
    run_tick().await?;
    assert!(started(&queue).is_empty());
    http.assert_sent_count(0);
    Ok(())
}

#[laravel::test]
async fn starts_the_capture_on_the_proxy(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let http = proxy(200);
    let fixture = Fixture::new(910_500, Values::new().set("transcode_recordings", true)).await?;
    let id = fixture
        .recording(1, "scheduled", (-1, 30), |values| values.set("attempt_count", 1))
        .await?;
    let uuid = fixture.row(id).await?.uuid;

    StartDvrRecording {
        recording_id: id,
        resume: false,
    }
    .dispatch_sync()
    .await?;

    let recording = fixture.row(id).await?;
    assert_eq!(recording.status, "recording");
    assert_eq!(recording.proxy_network_id.as_deref(), Some(uuid.to_string().as_str()));
    assert_eq!(recording.attempt_count, 2);
    assert_eq!(recording.stream_url.as_deref(), Some(DIRECT_URL));
    assert!(recording.actual_start.is_some());

    let payload = broadcast_payload(&http);
    assert_eq!(payload["stream_url"], DIRECT_URL);
    assert_eq!(payload["dvr_mode"], true);
    assert_eq!(payload["hls_list_size"], 0);
    assert_eq!(payload["transcode"], true);
    assert_eq!(payload["deinterlace"], true);
    assert_eq!(payload["output_dir"], Value::Null);
    // To the scheduled end only (the padding is in it already)
    let duration = payload["duration_seconds"].as_i64().expect("a duration");
    assert!((1790..=1800).contains(&duration), "{duration}");
    assert!(
        payload["callback_url"]
            .as_str()
            .is_some_and(|url| url.contains("/api/dvr/callback")),
        "{}",
        payload["callback_url"]
    );
    assert_eq!(
        payload["metadata"],
        json!({"type": "dvr", "recording_id": uuid.to_string(), "recording_db_id": id.to_string(), "title": "Show 1"})
    );
    http.assert_sent(|request| request.url().ends_with(&format!("/broadcast/{uuid}/start")));
    assert_eq!(
        fixture.bell().await?,
        vec![("Recording Started".into(), "Show 1".into())]
    );
    assert_eq!(fixture.tv().await?, vec![("Recording Started".into(), "info".into())]);

    // Untranscoded by default
    let http = proxy(200);
    let fixture = Fixture::new(910_510, Values::new()).await?;
    let id = fixture.recording(1, "scheduled", (-1, 30), |values| values).await?;
    StartDvrRecording {
        recording_id: id,
        resume: false,
    }
    .dispatch_sync()
    .await?;
    let payload = broadcast_payload(&http);
    assert_eq!(
        (payload["transcode"].clone(), payload["deinterlace"].clone()),
        (json!(false), json!(false))
    );
    Ok(())
}

#[laravel::test]
async fn records_from_a_stream_the_proxy_already_has_open(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let fixture = Fixture::new(910_600, Values::new()).await?;
    let stream = |id: &str, extra: Value| {
        let mut stream = json!({
            "stream_id": id,
            "url": "http://provider.example.com/live/1.ts",
            "metadata": {"original_channel_id": fixture.channel_id.to_string()},
        });
        for (key, value) in extra.as_object().expect("an object") {
            stream["metadata"][key] = value.clone();
        }
        stream
    };
    let http = client::fake()
        .with(
            "/streams/by-metadata*",
            json!({"matching_streams": [
                stream("catchup", json!({"timeshift": "true"})),
                stream("transcoded", json!({"transcoding": "true"})),
                stream("direct", json!({})),
            ]}),
        )
        .with("/broadcast/*/start", json!({"status": "running"}))
        .prevent_stray_requests();
    let id = fixture.recording(1, "scheduled", (-1, 30), |values| values).await?;

    StartDvrRecording {
        recording_id: id,
        resume: false,
    }
    .dispatch_sync()
    .await?;

    // The untranscoded one, never the catchup stream
    let url = fixture.row(id).await?.stream_url.expect("a stream URL");
    assert!(url.ends_with("/stream/direct"), "{url}");
    assert_eq!(broadcast_payload(&http)["stream_url"], url.as_str());
    Ok(())
}

#[laravel::test]
async fn fails_a_recording_the_proxy_would_not_start(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let _http = proxy(500);
    let fixture = Fixture::new(910_700, Values::new()).await?;
    let id = fixture.recording(1, "scheduled", (-1, 30), |values| values).await?;

    StartDvrRecording {
        recording_id: id,
        resume: false,
    }
    .dispatch_sync()
    .await?;

    assert_eq!(fixture.row(id).await?.status, "failed");
    let error = fixture.error_message(id).await?;
    assert!(
        error
            .as_deref()
            .is_some_and(|message| message.contains("Proxy returned HTTP 500")),
        "{error:?}"
    );
    assert_eq!(
        fixture.bell().await?,
        vec![("Recording Failed to Start".into(), "Show 1".into())]
    );
    assert_eq!(fixture.tv().await?, vec![("Recording Failed".into(), "danger".into())]);

    // One no longer scheduled is left alone, without a word to the proxy
    let http = client::fake().prevent_stray_requests();
    let id = fixture.recording(2, "completed", (-60, -30), |values| values).await?;
    StartDvrRecording {
        recording_id: id,
        resume: false,
    }
    .dispatch_sync()
    .await?;
    assert_eq!(fixture.row(id).await?.status, "completed");
    http.assert_sent_count(0);
    Ok(())
}

#[laravel::test]
async fn resumes_a_capture_as_the_same_attempt(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let http = proxy(200);
    let fixture = Fixture::new(910_800, Values::new()).await?;
    let started_at = from_now(-10);
    let id = fixture
        .recording(1, "recording", (-10, 20), |values| {
            values
                .set("attempt_count", 1)
                .set("actual_start", started_at)
                .set("proxy_network_id", "old-net")
        })
        .await?;
    let uuid = fixture.row(id).await?.uuid;

    StartDvrRecording {
        recording_id: id,
        resume: true,
    }
    .dispatch_sync()
    .await?;

    let recording = fixture.row(id).await?;
    assert_eq!(recording.status, "recording");
    assert_eq!(recording.attempt_count, 1);
    assert_eq!(recording.actual_start, Some(started_at));
    assert_eq!(recording.proxy_network_id.as_deref(), Some(uuid.to_string().as_str()));
    let duration = broadcast_payload(&http)["duration_seconds"]
        .as_i64()
        .expect("a duration");
    assert!((1190..=1200).contains(&duration), "{duration}");

    // A failed resume leaves it recording for the next tick to retry
    let _http = proxy(500);
    StartDvrRecording {
        recording_id: id,
        resume: true,
    }
    .dispatch_sync()
    .await?;
    assert_eq!(fixture.row(id).await?.status, "recording");
    Ok(())
}

#[laravel::test]
async fn deep_scans_schedule_the_whole_lookahead_once(_app: Application) -> laravel::Result<()> {
    // Unfaked queue: a faked one only records `dispatch_sync()`. Every airing is ahead, so
    // nothing is started.
    let _broadcasts = broadcast::fake();
    let fixture = Fixture::new(910_900, Values::new()).await?;
    let rule = fixture
        .rule(
            Values::new()
                .set("type", "series")
                .set("series_title", "Deep Scan Show")
                .set("series_mode", "all"),
        )
        .await?;
    let episode = |number: i16| Values::new().set("season", 1_i16).set("episode", number);
    fixture
        .episode("Deep Scan Show", (5 * 1440, 5 * 1440 + 60), episode(1))
        .await?;
    // Inside the default 14 days, only just
    fixture
        .episode("Deep Scan Show", (13 * 1440 + 60, 13 * 1440 + 120), episode(2))
        .await?;
    // Past them
    fixture
        .episode("Deep Scan Show", (15 * 1440, 15 * 1440 + 60), episode(3))
        .await?;

    // Another playlist's scan leaves this setting's rules alone
    DvrDeepScan {
        playlist_ids: vec![fixture.playlist_id + 1_000],
        custom_playlist_ids: vec![],
        merged_playlist_ids: vec![],
    }
    .dispatch_sync()
    .await?;
    assert_eq!(fixture.rule_recordings(rule).await?, 0);

    let scan = || DvrDeepScan {
        playlist_ids: vec![fixture.playlist_id],
        custom_playlist_ids: vec![],
        merged_playlist_ids: vec![],
    };
    scan().dispatch_sync().await?;
    assert_eq!(fixture.rule_recordings(rule).await?, 2);

    // Idempotent, and unscoped scans every rule
    scan().dispatch_sync().await?;
    DvrDeepScan {
        playlist_ids: vec![],
        custom_playlist_ids: vec![],
        merged_playlist_ids: vec![],
    }
    .dispatch_sync()
    .await?;
    assert_eq!(fixture.rule_recordings(rule).await?, 2);
    Ok(())
}

#[laravel::test]
async fn matches_once_rules_to_their_programme(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let queue = queue::fake();
    let fixture = Fixture::new(911_000, Values::new()).await?;

    // Upcoming, and currently airing (started at once)
    let upcoming = fixture.programme("Special Event", (10, 70)).await?;
    let airing = fixture.programme("Live Now", (-10, 50)).await?;
    let upcoming_rule = fixture
        .rule(
            Values::new()
                .set("type", "once")
                .set("programme_id", upcoming.to_string()),
        )
        .await?;
    let airing_rule = fixture
        .rule(
            Values::new()
                .set("type", "once")
                .set("programme_id", airing.to_string()),
        )
        .await?;
    // Gone from the guide: disabled
    let missing_rule = fixture
        .rule(Values::new().set("type", "once").set("programme_id", "99999"))
        .await?;

    match_rules(30).await?;

    assert_eq!(fixture.rule_recordings(upcoming_rule).await?, 1);
    assert_eq!(fixture.rule_recordings(airing_rule).await?, 1);
    assert_eq!(fixture.rule_recordings(missing_rule).await?, 0);
    assert!(!fixture.rule_enabled(missing_rule).await?);
    let airing_recording: i64 = db::table("dvr_recordings")
        .filter(col("dvr_recording_rule_id").eq(airing_rule))
        .value("id")
        .await?
        .expect("the recording");
    assert_eq!(started(&queue), vec![(airing_recording, false)]);
    Ok(())
}

/// Enabling a rule in two tabs, or while a deep scan runs, matches it more than once at a time.
#[laravel::test]
async fn schedules_one_recording_when_a_rule_is_matched_several_times_at_once(
    _app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let _broadcasts = broadcast::fake();
    let fixture = Fixture::new(990_000, Values::new()).await?;
    db::table("playlists")
        .filter(col("id").eq(fixture.playlist_id))
        .update(Values::new().set("dummy_epg", true).set("dummy_epg_length", "120"))
        .await?;
    let show = fixture.programme("Quiz Night", (60, 120)).await?;
    let rule = |r#type: &str| Values::new().set("type", r#type).set("channel_id", fixture.channel_id);
    let rules = [
        fixture
            .rule(
                rule("manual")
                    .set("series_title", "Match")
                    .set("manual_start", from_now(60))
                    .set("manual_end", from_now(120)),
            )
            .await?,
        fixture.rule(rule("once").set("programme_id", show.to_string())).await?,
        fixture.rule(rule("once")).await?,
    ];
    let settings = GeneralSettings::load().await?;
    let scheduler = Scheduler {
        now: laravel::now().timestamp(),
        timezone: settings.timezone(),
        settings: &settings,
    };
    for id in rules {
        let rule = DvrRecordingRule::query().find(id).await?.expect("the rule");
        let matched = || scheduler.schedule_rule_immediately(&rule);
        laravel::task::join!(matched(), matched(), matched(), matched());
        assert_eq!(fixture.rule_recordings(id).await?, 1, "{} rule", rule.r#type);
    }
    Ok(())
}

#[laravel::test]
async fn matches_once_rules_to_the_dummy_guide_slot(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let _queue = queue::fake();
    let fixture = Fixture::new(911_100, Values::new()).await?;
    let guest: i64 = db::table("playlist_auths")
        .insert_get_id(
            Values::new()
                .set("name", "Guest")
                .set("user_id", fixture.user_id)
                .set("username", format!("guest-{}", laravel::str::uuid()))
                .set("password", "secret"),
            "id",
        )
        .await?;
    let rule = || {
        fixture.rule(
            Values::new()
                .set("type", "once")
                .set("channel_id", fixture.channel_id)
                .set("playlist_auth_id", guest),
        )
    };

    // Without a dummy guide there's nothing to record, and the rule waits
    let waiting = rule().await?;
    match_rules(30).await?;
    assert_eq!(fixture.rule_recordings(waiting).await?, 0);
    assert!(fixture.rule_enabled(waiting).await?);
    db::table("dvr_recording_rules")
        .filter(col("id").eq(waiting))
        .delete()
        .await?;

    // With one, the current slot, once, for the rule's guest
    db::table("playlists")
        .filter(col("id").eq(fixture.playlist_id))
        .update(Values::new().set("dummy_epg", true).set("dummy_epg_length", 60))
        .await?;
    let slot = rule().await?;
    match_rules(30).await?;
    assert_eq!(fixture.rule_recordings(slot).await?, 1);
    assert!(!fixture.rule_enabled(slot).await?);
    let recording_guest: Option<i64> = db::table("dvr_recordings")
        .filter(col("dvr_recording_rule_id").eq(slot))
        .value::<Option<i64>>("playlist_auth_id")
        .await?
        .flatten();
    assert_eq!(recording_guest, Some(guest));

    // Re-enabled, it doesn't schedule the slot again
    db::table("dvr_recording_rules")
        .filter(col("id").eq(slot))
        .update(Values::new().set("enabled", true))
        .await?;
    match_rules(30).await?;
    assert_eq!(fixture.rule_recordings(slot).await?, 1);
    Ok(())
}

#[laravel::test]
async fn retention_runs_on_the_enabled_settings_local_disks_while_dvr_is_in_use(
    _app: Application,
) -> laravel::Result<()> {
    use app::dvr::retention::{dvr_in_use, local_disks};

    assert!(!dvr_in_use().await?);
    let fixture = Fixture::new(9300, Values::new().set("storage_disk", "cache")).await?;
    assert!(dvr_in_use().await?);
    // A disk that isn't configured is skipped
    db::table("dvr_settings")
        .insert(
            Values::new()
                .set("user_id", fixture.user_id)
                .set("playlist_id", fixture.playlist_id)
                .set("enabled", true)
                .set("storage_disk", "s3"),
        )
        .await?;
    let mut names: Vec<_> = local_disks().await?.into_keys().collect();
    names.sort();
    assert_eq!(names, ["cache", "dvr"]);
    Ok(())
}
