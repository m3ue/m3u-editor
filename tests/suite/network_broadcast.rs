//! A network's HLS broadcast (`NetworkBroadcastService`): the start payload, the worker's tick,
//! boot recovery, the proxy's callbacks, stopping, and the HLS routes in front of the proxy.

use app::jobs::GenerateNetworkSchedule;
use app::models::BroadcastNetwork;
use app::network::broadcast::Broadcaster;
use app::support::app_time;
use app::support::settings::GeneralSettings;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::queue;
use laravel::testing::prelude::*;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use laravel::time::{SignedDuration, Timestamp};
use serde_json::Value;

const CHANNEL: &str = "App\\Models\\Channel";

struct Fixture {
    user_id: i64,
    timezone: TimeZone,
}

impl Fixture {
    async fn new() -> laravel::Result<Self> {
        let user_id = db::table("users")
            .insert_get_id(
                Values::new()
                    .set("name", "owner")
                    .set("email", laravel::str::uuid().to_string() + "@example.test")
                    .set("password", "secret")
                    // A `.test` server may resolve to a private address, which only an admin's may use
                    .set("is_admin", true),
                "id",
            )
            .await?;
        let settings = GeneralSettings::load().await?;
        Ok(Self {
            user_id,
            timezone: app_time::timezone(Some(&settings.timezone_name())),
        })
    }

    /// Now plus `seconds`, as the editor stores it.
    fn at(&self, seconds: i64) -> DateTime {
        let at: Timestamp = app_time::instant()
            .checked_add(SignedDuration::from_secs(seconds))
            .expect("in range");
        app_time::column(at, &self.timezone)
    }

    async fn integration(&self, kind: &str) -> laravel::Result<i64> {
        db::table("media_server_integrations")
            .insert_get_id(
                Values::new()
                    .set("name", "Home Server")
                    .set("type", kind)
                    .set("host", "media.test")
                    .set("port", 8096)
                    .set("api_key", "server-key")
                    .set("user_id", self.user_id),
                "id",
            )
            .await
    }

    /// An enabled, broadcasting network, changed by `change`.
    async fn network(
        &self,
        integration_id: Option<i64>,
        change: impl FnOnce(Values) -> Values,
    ) -> laravel::Result<i64> {
        let values = Values::new()
            .set("name", "Movies 24/7")
            .set("uuid", laravel::str::uuid())
            .set("user_id", self.user_id)
            .set("enabled", true)
            .set("broadcast_enabled", true)
            .set("media_server_integration_id", integration_id);
        db::table("networks").insert_get_id(change(values), "id").await
    }

    async fn vod(&self, item_id: &str) -> laravel::Result<i64> {
        db::table("channels")
            .insert_get_id(
                Values::new()
                    .set("user_id", self.user_id)
                    .set("title", "A Movie")
                    .set("is_vod", true)
                    .set("info", json!({"media_server_id": item_id})),
                "id",
            )
            .await
    }

    /// A programme of the VOD running from `from` to `to` seconds from now.
    async fn programme(&self, network_id: i64, vod_id: i64, from: i64, to: i64) -> laravel::Result<i64> {
        db::table("network_programmes")
            .insert_get_id(
                Values::new()
                    .set("network_id", network_id)
                    .set("title", format!("Programme {from}"))
                    .set("start_time", self.at(from))
                    .set("end_time", self.at(to))
                    .set("duration_seconds", (to - from) as i32)
                    .set("contentable_type", CHANNEL)
                    .set("contentable_id", vod_id),
                "id",
            )
            .await
    }

    /// An Emby network airing a programme that started ten minutes ago, with one next.
    async fn airing(&self, change: impl FnOnce(Values) -> Values) -> laravel::Result<i64> {
        let integration = self.integration("emby").await?;
        let network = self.network(Some(integration), change).await?;
        let vod = self.vod("item-1").await?;
        self.programme(network, vod, -600, 1200).await?;
        let next = self.vod("item-2").await?;
        self.programme(network, next, 1200, 3000).await?;
        Ok(network)
    }

    async fn bell(&self) -> laravel::Result<Vec<(String, String)>> {
        db::table("notifications")
            .select([
                db::raw!("data::json->>'title'").alias("title"),
                db::raw!("data::json->>'body'").alias("body"),
            ])
            .filter(col("notifiable_id").eq(self.user_id))
            .get()
            .await
    }
}

async fn reload(id: i64) -> laravel::Result<BroadcastNetwork> {
    Ok(Broadcaster::find(id).await?.expect("the network"))
}

/// The proxy: a start answering `start_status`, broadcasts reported running or not, and the
/// live playlist when given.
fn proxy_with(start_status: u16, running: bool, playlist: Option<&str>) -> client::HttpFake {
    let mut fake = client::fake();
    if let Some(playlist) = playlist {
        fake = fake.with("/broadcast/*/live.m3u8", client::response().body(playlist.to_owned()));
    }
    fake.with(
        "/broadcast/*/start",
        client::response()
            .status(start_status)
            .json(json!({"status": "running", "ffmpeg_pid": 4242, "detail": "ffmpeg refused"})),
    )
    .with(
        "/broadcast/*/status",
        if running {
            client::response().json(json!({"status": "running"}))
        } else {
            client::response().status(404)
        },
    )
    .with("/broadcast/*/stop", json!({"final_segment_number": 7}))
    .with("/broadcast/*", json!({"status": "deleted"}))
    .with("/health", json!({"status": "ok"}))
    .with("/Items*", json!({"Items": []}))
    .prevent_stray_requests()
}

fn proxy(start_status: u16) -> client::HttpFake {
    proxy_with(start_status, false, None)
}

fn start_payload(http: &client::HttpFake) -> Value {
    http.sent()
        .into_iter()
        .find(|request| request.url().ends_with("/start"))
        .expect("a broadcast start")
        .json()
        .expect("a JSON body")
}

#[laravel::test]
async fn a_members_broadcast_is_held_to_what_their_streams_may_reach(_app: Application) -> laravel::Result<()> {
    let http = proxy(200);
    let fixture = Fixture::new().await?;
    db::table("users")
        .filter(col("id").eq(fixture.user_id))
        .update(Values::new().set("is_admin", false))
        .await?;
    let id = fixture.airing(|values| values.set("broadcast_requested", true)).await?;
    db::table("media_server_integrations")
        .filter(col("user_id").eq(fixture.user_id))
        .update(Values::new().set("host", "93.184.216.34"))
        .await?;

    let service = Broadcaster::load().await?;
    let mut network = reload(id).await?;
    assert!(service.start_now(&mut network).await?);

    let origins = app::support::network_guard::stream_origins(Some(fixture.user_id)).await;
    assert!(origins.is_some());
    let payload = start_payload(&http);
    assert_eq!(payload["private_origins"], json!(origins));
    assert_eq!(payload["next_stream_config"]["private_origins"], json!(origins));
    Ok(())
}

#[laravel::test]
async fn starts_the_current_programme_at_its_position(_app: Application) -> laravel::Result<()> {
    let http = proxy(200);
    let fixture = Fixture::new().await?;
    let id = fixture
        .airing(|values| {
            values
                .set("transcode_mode", "direct")
                .set("preferred_audio_track", "jpn")
                .set("preferred_subtitle_track", "eng")
                .set("broadcast_requested", true)
        })
        .await?;

    let service = Broadcaster::load().await?;
    let mut network = reload(id).await?;
    assert!(service.start_now(&mut network).await?);

    let payload = start_payload(&http);
    let seek = payload["seek_seconds"].as_i64().expect("a seek");
    assert!((599..=601).contains(&seek), "seeked {seek}");
    let url = payload["stream_url"].as_str().expect("a URL");
    assert!(url.starts_with("http://media.test:8096/Videos/item-1/stream.ts?api_key=server-key"));
    assert!(url.contains("&static=true"));
    assert!(url.contains("&StartTimeTicks="));
    assert_eq!(payload["transcode"], json!(false));
    assert_eq!(payload["preferred_audio_language"], json!("jpn"));
    assert_eq!(payload["subtitles_enabled"], json!(true));
    assert_eq!(payload["subtitle_language"], json!("eng"));
    assert_eq!(payload["subtitle_seek_seconds"], json!(seek));
    assert_eq!(payload["output_dir"], Value::Null);
    assert_eq!(payload["segment_start_number"], json!(0));
    assert_eq!(payload["add_discontinuity"], json!(false));
    assert_eq!(payload["audio_bitrate"], json!(192));
    // An admin's network has no limit on where FFmpeg's redirects lead
    assert_eq!(payload.get("private_origins"), None);
    assert!(
        payload["callback_url"]
            .as_str()
            .is_some_and(|url| url.ends_with("/api/m3u-proxy/broadcast/callback"))
    );
    // The next programme is ready for the proxy's own transition
    let next = &payload["next_stream_config"];
    assert_eq!(next["seek_seconds"], json!(0));
    assert_eq!(next["duration_seconds"], json!(1800));
    assert!(
        next["stream_url"]
            .as_str()
            .is_some_and(|url| url.contains("/Videos/item-2/"))
    );

    let network = reload(id).await?;
    assert_eq!(network.broadcast_pid, Some(4242));
    assert!(network.broadcast_started_at.is_some());
    assert_eq!(network.broadcast_initial_offset_seconds, Some(seek as i32));
    assert!(network.broadcast_programme_id.is_some());
    assert_eq!(network.broadcast_error, None);
    Ok(())
}

#[laravel::test]
async fn server_transcodes_seek_on_the_media_server_only(_app: Application) -> laravel::Result<()> {
    let http = proxy(200);
    let fixture = Fixture::new().await?;
    let id = fixture
        .airing(|values| {
            values
                .set("transcode_mode", "server")
                .set("video_bitrate", 4000)
                .set("video_resolution", "1280x720")
                .set("preferred_audio_track", "0:3")
                .set("preferred_subtitle_track", "eng")
        })
        .await?;

    let service = Broadcaster::load().await?;
    let mut network = reload(id).await?;
    assert!(service.start_now(&mut network).await?);

    let payload = start_payload(&http);
    assert_eq!(payload["seek_seconds"], json!(0));
    assert_eq!(payload["transcode"], json!(false));
    // The media server picks the tracks, and its transcode drops subtitles
    assert_eq!(payload["preferred_audio_language"], Value::Null);
    assert_eq!(payload["subtitles_enabled"], json!(false));
    let url = payload["stream_url"].as_str().expect("a URL");
    assert!(url.contains("AudioStreamIndex=3"), "{url}");
    assert!(
        url.contains("VideoBitrate=4000&AudioBitrate=192&MaxWidth=1280&MaxHeight=720"),
        "{url}"
    );
    assert!(!url.contains("static=true"));
    assert!(!url.contains("VideoCodec=copy"));
    Ok(())
}

#[laravel::test]
async fn forwards_a_content_override_position_outside_server_mode(_app: Application) -> laravel::Result<()> {
    let http = proxy(200);
    let fixture = Fixture::new().await?;
    let integration = fixture.integration("local").await?;
    let id = fixture
        .network(Some(integration), |values| {
            values
                .set("transcode_mode", "direct")
                .set("preferred_audio_track", "eng")
        })
        .await?;
    let vod = fixture.vod("bW92aWUubWt2").await?;
    fixture.programme(id, vod, -60, 600).await?;
    db::table("network_content")
        .insert(
            Values::new()
                .set("network_id", id)
                .set("contentable_type", CHANNEL)
                .set("contentable_id", vod)
                .set("preferred_audio_track", "1:7")
                .set("preferred_subtitle_track", "0:4"),
        )
        .await?;

    let service = Broadcaster::load().await?;
    let mut network = reload(id).await?;
    assert!(service.start_now(&mut network).await?);

    let payload = start_payload(&http);
    assert_eq!(payload["preferred_audio_language"], json!("1"));
    // The first subtitle stream ("0") still turns subtitles on
    assert_eq!(payload["subtitles_enabled"], json!(true));
    assert_eq!(payload["subtitle_language"], json!("0"));
    let url = payload["stream_url"].as_str().expect("a URL");
    assert!(
        url.contains(&format!(
            "/local-media/{integration}/stream/bW92aWUubWt2?v=1&signature="
        )),
        "{url}"
    );
    Ok(())
}

#[laravel::test]
async fn a_proxy_error_ends_the_request_unless_booting(_app: Application) -> laravel::Result<()> {
    let _http = proxy(500);
    let fixture = Fixture::new().await?;
    let service = Broadcaster::load().await?;

    let id = fixture.airing(|values| values.set("broadcast_requested", true)).await?;
    let mut network = reload(id).await?;
    assert!(!service.start_requested(&mut network).await?);
    let network = reload(id).await?;
    assert!(!network.broadcast_requested);
    assert_eq!(network.broadcast_error.as_deref(), Some("Proxy error: ffmpeg refused"));

    // During boot recovery the next tick retries
    let booting = fixture
        .airing(|values| {
            values
                .set("broadcast_requested", true)
                .set("broadcast_boot_recovery_until", fixture.at(120))
        })
        .await?;
    let mut network = reload(booting).await?;
    assert!(!service.start_requested(&mut network).await?);
    assert!(reload(booting).await?.broadcast_requested);
    Ok(())
}

#[laravel::test]
async fn an_unreachable_proxy_is_retried_on_the_next_tick(_app: Application) -> laravel::Result<()> {
    let _http = client::fake()
        .with("/broadcast/*/start", client::failed_connection())
        .with("/broadcast/*/status", client::response().status(404))
        .with("/Items*", json!({"Items": []}))
        .prevent_stray_requests();
    let fixture = Fixture::new().await?;
    let id = fixture.airing(|values| values.set("broadcast_requested", true)).await?;

    let service = Broadcaster::load().await?;
    let mut network = reload(id).await?;
    assert!(!service.start_requested(&mut network).await?);

    let network = reload(id).await?;
    assert!(network.broadcast_requested);
    assert!(
        network
            .broadcast_error
            .is_some_and(|error| error.starts_with("Failed to connect to proxy: "))
    );
    Ok(())
}

#[laravel::test]
async fn nothing_scheduled_ends_the_request_unless_booting(_app: Application) -> laravel::Result<()> {
    let _http = proxy(200);
    let fixture = Fixture::new().await?;
    let service = Broadcaster::load().await?;

    let id = fixture
        .network(None, |values| values.set("broadcast_requested", true))
        .await?;
    let mut network = reload(id).await?;
    assert!(!service.start_requested(&mut network).await?);
    let network = reload(id).await?;
    assert!(!network.broadcast_requested);
    assert_eq!(
        network.broadcast_error.as_deref(),
        Some("No programme scheduled to broadcast.")
    );

    let booting = fixture
        .network(None, |values| {
            values
                .set("broadcast_requested", true)
                .set("broadcast_boot_recovery_until", fixture.at(120))
        })
        .await?;
    let mut network = reload(booting).await?;
    assert!(!service.start_requested(&mut network).await?);
    let network = reload(booting).await?;
    assert!(network.broadcast_requested);
    assert_eq!(
        network.broadcast_error.as_deref(),
        Some("Waiting for schedule data (boot recovery)...")
    );
    Ok(())
}

#[laravel::test]
async fn boot_recovery_marks_broadcasting_networks_to_start_again(_app: Application) -> laravel::Result<()> {
    let http = proxy(200);
    let fixture = Fixture::new().await?;
    let stale = fixture
        .network(None, |values| {
            values
                .set("broadcast_pid", 99)
                .set("broadcast_started_at", fixture.at(-3600))
                .set("broadcast_fail_count", 3)
                .set("broadcast_segment_sequence", 120)
        })
        .await?;
    let disabled = fixture
        .network(None, |values| values.set("broadcast_enabled", false))
        .await?;

    let service = Broadcaster::load().await?;
    assert_eq!(service.perform_boot_recovery(None).await?, 1);

    let network = reload(stale).await?;
    assert!(network.broadcast_requested);
    assert_eq!(network.broadcast_pid, None);
    assert_eq!(network.broadcast_started_at, None);
    assert_eq!(network.broadcast_fail_count, 0);
    assert_eq!(network.broadcast_segment_sequence, 0);
    let until = network.broadcast_boot_recovery_until.expect("a grace period");
    assert!(until >= fixture.at(230) && until <= fixture.at(250));
    assert!(!reload(disabled).await?.broadcast_requested);

    let uuid = network.uuid_string();
    http.assert_sent(|request| request.url().ends_with(&format!("/broadcast/{uuid}/stop")));
    http.assert_sent(|request| request.method() == "DELETE" && request.url().ends_with(&format!("/broadcast/{uuid}")));
    Ok(())
}

#[laravel::test]
async fn ticks_restart_what_was_asked_for(_app: Application) -> laravel::Result<()> {
    let _http = proxy(200);
    let fixture = Fixture::new().await?;
    let service = Broadcaster::load().await?;

    let requested = fixture.airing(|values| values.set("broadcast_requested", true)).await?;
    let mut network = reload(requested).await?;
    let tick = service.tick(&mut network).await?;
    assert_eq!(tick.action, "started");
    assert!(tick.success);
    assert_eq!(reload(requested).await?.broadcast_pid, Some(4242));

    let idle = fixture.airing(|values| values).await?;
    let mut network = reload(idle).await?;
    assert_eq!(service.tick(&mut network).await?.action, "idle");

    let locked = fixture
        .airing(|values| {
            values
                .set("broadcast_requested", true)
                .set("broadcast_restart_locked", true)
        })
        .await?;
    let mut network = reload(locked).await?;
    assert_eq!(service.tick(&mut network).await?.action, "restart_locked");

    // An on-demand broadcast waits for a viewer
    let on_demand = fixture
        .airing(|values| values.set("broadcast_requested", true).set("broadcast_on_demand", true))
        .await?;
    let mut network = reload(on_demand).await?;
    assert_eq!(service.tick(&mut network).await?.action, "waiting_for_connection");
    Ok(())
}

#[laravel::test]
async fn idle_on_demand_broadcasts_stop_but_keep_their_place(_app: Application) -> laravel::Result<()> {
    let http = proxy_with(200, true, None);
    let fixture = Fixture::new().await?;
    let id = fixture
        .airing(|values| {
            values
                .set("broadcast_requested", true)
                .set("broadcast_on_demand", true)
                .set("broadcast_pid", 77)
                .set("broadcast_started_at", fixture.at(-300))
                .set("broadcast_last_connection_at", fixture.at(-600))
        })
        .await?;

    let service = Broadcaster::load().await?;
    let mut network = reload(id).await?;
    assert_eq!(
        service.tick(&mut network).await?.action,
        "stopped_waiting_for_connection"
    );

    let network = reload(id).await?;
    assert!(network.broadcast_requested);
    assert_eq!(network.broadcast_pid, None);
    assert!(network.broadcast_programme_id.is_some());
    let offset = network.broadcast_initial_offset_seconds.expect("an offset");
    assert!((599..=601).contains(&offset), "kept {offset}");
    http.assert_sent(|request| request.url().ends_with("/stop"));

    // Inside the startup grace the local pid counts as running
    let starting = fixture
        .airing(|values| {
            values
                .set("broadcast_requested", true)
                .set("broadcast_on_demand", true)
                .set("broadcast_pid", 78)
                .set("broadcast_started_at", fixture.at(-5))
        })
        .await?;
    let mut network = reload(starting).await?;
    assert_eq!(service.tick(&mut network).await?.action, "monitoring");
    Ok(())
}

#[laravel::test]
async fn stopping_clears_the_broadcast(_app: Application) -> laravel::Result<()> {
    let http = proxy(200);
    let fixture = Fixture::new().await?;
    let id = fixture
        .airing(|values| {
            values
                .set("broadcast_requested", true)
                .set("broadcast_pid", 77)
                .set("broadcast_started_at", fixture.at(-30))
                .set("broadcast_fail_count", 2)
                .set("broadcast_transcode_session_id", "session-1")
                .set("broadcast_segment_sequence", 50)
        })
        .await?;

    let service = Broadcaster::load().await?;
    let mut network = reload(id).await?;
    assert!(service.stop(&mut network, false, false).await?);

    let network = reload(id).await?;
    assert!(!network.broadcast_requested);
    assert_eq!(network.broadcast_pid, None);
    assert_eq!(network.broadcast_started_at, None);
    assert_eq!(network.broadcast_fail_count, 0);
    assert_eq!(network.broadcast_transcode_session_id, None);
    assert_eq!(network.broadcast_segment_sequence, 0);
    let uuid = network.uuid_string();
    http.assert_sent(|request| request.method() == "DELETE" && request.url().ends_with(&format!("/broadcast/{uuid}")));
    Ok(())
}

#[laravel::test]
async fn fatal_exit_codes_and_spent_retries_stop_retrying(_app: Application) -> laravel::Result<()> {
    let _http = proxy(200);
    let fixture = Fixture::new().await?;
    let service = Broadcaster::load().await?;

    let fatal = fixture.airing(|values| values.set("broadcast_requested", true)).await?;
    let mut network = reload(fatal).await?;
    service
        .handle_broadcast_failed(
            &mut network,
            &json!({"error": "ffmpeg: not found", "exit_code": 127, "final_segment_number": 9}),
        )
        .await?;
    let network = reload(fatal).await?;
    assert!(!network.broadcast_requested);
    assert_eq!(network.broadcast_fail_count, 1);
    assert_eq!(network.broadcast_last_exit_code, Some(127));
    assert_eq!(network.broadcast_segment_sequence, 9);
    assert_eq!(
        network.broadcast_error.as_deref(),
        Some("Fatal error (exit code 127): ffmpeg: not found. Retries disabled - check your m3u-proxy container.")
    );

    let spent = fixture
        .airing(|values| values.set("broadcast_requested", true).set("broadcast_fail_count", 4))
        .await?;
    let mut network = reload(spent).await?;
    service
        .handle_broadcast_failed(&mut network, &json!({"error": "Input error", "exit_code": 1}))
        .await?;
    let network = reload(spent).await?;
    assert!(!network.broadcast_requested);
    assert_eq!(
        network.broadcast_error.as_deref(),
        Some("Failed after 5 retries (last exit code 1): Input error")
    );
    Ok(())
}

#[laravel::test]
async fn detail_and_boot_recovery_failures_only_record_the_error(_app: Application) -> laravel::Result<()> {
    let _http = proxy(200);
    let fixture = Fixture::new().await?;
    let service = Broadcaster::load().await?;

    let detail = fixture
        .airing(|values| {
            values
                .set("broadcast_requested", true)
                .set("broadcast_pid", 5)
                .set("broadcast_started_at", fixture.at(-30))
        })
        .await?;
    let mut network = reload(detail).await?;
    service
        .handle_broadcast_failed(
            &mut network,
            &json!({"error": "Server returned 400 Bad Request", "error_type": "input_error"}),
        )
        .await?;
    let network = reload(detail).await?;
    assert_eq!(network.broadcast_fail_count, 0);
    assert_eq!(network.broadcast_pid, Some(5));
    assert_eq!(
        network.broadcast_error.as_deref(),
        Some("Server returned 400 Bad Request")
    );

    let booting = fixture
        .airing(|values| {
            values
                .set("broadcast_requested", true)
                .set("broadcast_boot_recovery_until", fixture.at(120))
        })
        .await?;
    let mut network = reload(booting).await?;
    service
        .handle_broadcast_failed(&mut network, &json!({"error": "Exit 8", "exit_code": 8}))
        .await?;
    let network = reload(booting).await?;
    assert_eq!(network.broadcast_fail_count, 0);
    assert_eq!(network.broadcast_last_exit_code, Some(8));
    assert!(network.broadcast_requested);
    Ok(())
}

#[laravel::test]
async fn an_auto_transition_records_the_next_programme(_app: Application) -> laravel::Result<()> {
    let http = proxy(200);
    let fixture = Fixture::new().await?;
    let integration = fixture.integration("emby").await?;
    let id = fixture
        .network(Some(integration), |values| {
            values
                .set("broadcast_requested", true)
                .set("broadcast_pid", 10)
                .set("broadcast_restart_locked", true)
                .set("broadcast_discontinuity_sequence", 2)
        })
        .await?;
    let vod = fixture.vod("item-1").await?;
    // The callback arrives a moment before the wall clock reaches the end
    let ended = fixture.programme(id, vod, -1800, 2).await?;
    let next = fixture.programme(id, vod, 2, 1800).await?;
    db::table("networks")
        .filter(col("id").eq(id))
        .update(Values::new().set("broadcast_programme_id", ended))
        .await?;

    let service = Broadcaster::load().await?;
    let mut network = reload(id).await?;
    service
        .handle_programme_ended(
            &mut network,
            &json!({"final_segment_number": 300, "auto_transitioned": true, "new_pid": 11}),
        )
        .await?;

    let network = reload(id).await?;
    assert_eq!(network.broadcast_pid, Some(11));
    assert_eq!(network.broadcast_programme_id, Some(next));
    assert_eq!(network.broadcast_initial_offset_seconds, Some(0));
    assert_eq!(network.broadcast_segment_sequence, 301);
    assert_eq!(network.broadcast_discontinuity_sequence, 3);
    assert!(!network.broadcast_restart_locked);
    // The proxy already started it
    assert!(!http.sent().iter().any(|request| request.url().ends_with("/start")));
    Ok(())
}

#[laravel::test]
async fn a_programme_end_starts_the_next_and_releases_the_lock(_app: Application) -> laravel::Result<()> {
    let http = proxy(200);
    let fixture = Fixture::new().await?;
    let id = fixture
        .airing(|values| {
            values
                .set("broadcast_requested", true)
                .set("broadcast_pid", 10)
                .set("broadcast_started_at", fixture.at(-600))
        })
        .await?;

    let service = Broadcaster::load().await?;
    let mut network = reload(id).await?;
    service
        .handle_programme_ended(&mut network, &json!({"final_segment_number": 40}))
        .await?;

    let payload = start_payload(&http);
    assert_eq!(payload["segment_start_number"], json!(41));
    assert_eq!(payload["add_discontinuity"], json!(true));
    let network = reload(id).await?;
    assert_eq!(network.broadcast_pid, Some(4242));
    assert_eq!(network.broadcast_discontinuity_sequence, 1);
    assert!(!network.broadcast_restart_locked);
    Ok(())
}

#[laravel::test]
async fn the_panels_start_notifies_the_owner(_app: Application) -> laravel::Result<()> {
    let _http = proxy(500);
    let fixture = Fixture::new().await?;
    let id = fixture.airing(|values| values.set("broadcast_requested", true)).await?;

    app::jobs::ControlNetworkBroadcast {
        network_id: id,
        action: "start_now".into(),
        uuid: None,
        notify: true,
    }
    .dispatch_sync()
    .await?;

    assert_eq!(
        fixture.bell().await?,
        vec![("Failed to Start".to_string(), "Proxy error: ffmpeg refused".to_string())]
    );
    Ok(())
}

#[laravel::test]
async fn serves_the_live_playlist_through_the_editor(app: Application) -> laravel::Result<()> {
    let _http = proxy_with(
        200,
        false,
        Some("#EXTM3U\n#EXTINF:6.0,\nlive000001.ts\n#EXTINF:6.0,\nlive000002.ts\n"),
    );
    let fixture = Fixture::new().await?;
    let id = fixture
        .airing(|values| {
            values
                .set("broadcast_pid", 10)
                .set("broadcast_started_at", fixture.at(-600))
        })
        .await?;
    let uuid = reload(id).await?.uuid_string();

    let response = app.get(format!("/network/{uuid}/live.m3u8")).await;
    response
        .assert_ok()
        .assert_header("Content-Type", "application/vnd.apple.mpegurl")
        .assert_see(&format!("/network/{uuid}/live000001.ts"));

    app.get(format!("/network/{uuid}/live000002.ts"))
        .await
        .assert_redirect_contains(&format!("/m3u-proxy/broadcast/{uuid}/segment/live000002.ts"));

    let off = fixture
        .network(None, |values| values.set("broadcast_enabled", false))
        .await?;
    let off_uuid = reload(off).await?.uuid_string();
    app.get(format!("/network/{off_uuid}/live.m3u8"))
        .await
        .assert_status(404)
        .assert_see("Broadcast not enabled for this network");
    Ok(())
}

#[laravel::test]
async fn the_first_playlist_request_starts_an_on_demand_broadcast(app: Application) -> laravel::Result<()> {
    let http = proxy_with(
        200,
        false,
        Some("#EXTM3U\nlive000001.ts\nlive000002.ts\nlive000003.ts\n"),
    );
    let fixture = Fixture::new().await?;
    let id = fixture
        .airing(|values| values.set("broadcast_requested", true).set("broadcast_on_demand", true))
        .await?;
    let uuid = reload(id).await?.uuid_string();

    app.get(format!("/network/{uuid}/live.m3u8")).await.assert_ok();

    http.assert_sent(|request| request.url().ends_with(&format!("/broadcast/{uuid}/start")));
    let network = reload(id).await?;
    assert_eq!(network.broadcast_pid, Some(4242));
    assert!(network.broadcast_last_connection_at.is_some());
    Ok(())
}

#[laravel::test]
async fn a_fresh_pid_is_trusted_during_the_startup_grace(_app: Application) -> laravel::Result<()> {
    let _http = proxy(200);
    let fixture = Fixture::new().await?;
    let service = Broadcaster::load().await?;

    // The proxy doesn't know the broadcast yet, but it only just started
    let starting = fixture
        .network(None, |values| {
            values
                .set("broadcast_pid", 7654)
                .set("broadcast_started_at", fixture.at(-5))
        })
        .await?;
    assert!(service.is_process_running(&reload(starting).await?).await);

    let gone = fixture
        .network(None, |values| {
            values
                .set("broadcast_pid", 7654)
                .set("broadcast_started_at", fixture.at(-300))
        })
        .await?;
    assert!(!service.is_process_running(&reload(gone).await?).await);
    Ok(())
}

#[laravel::test]
async fn ensure_queues_a_missing_schedule_which_restarts_the_broadcast(app: Application) -> laravel::Result<()> {
    let _http = proxy(200);
    let queue = queue::fake().only::<GenerateNetworkSchedule>();
    let fixture = Fixture::new().await?;
    let id = fixture
        .network(None, |values| {
            values
                .set("broadcast_enabled", false)
                .set("schedule_type", "sequential")
        })
        .await?;

    app.command(&format!("network:broadcast:ensure {id}"))
        .await
        .assert_successful();

    assert!(reload(id).await?.broadcast_enabled);
    queue.assert_pushed_where::<GenerateNetworkSchedule>(|job| {
        job.options.network_id == id
            && !job.options.force_reset
            && job.context["restart_broadcast"] == json!(true)
            && job.context["notify"] == json!(false)
    });
    Ok(())
}

#[laravel::test]
async fn ensure_restarts_a_scheduled_network_straight_away(app: Application) -> laravel::Result<()> {
    let _http = proxy(200);
    let queue = queue::fake().only::<GenerateNetworkSchedule>();
    let fixture = Fixture::new().await?;
    let id = fixture.airing(|values| values.set("broadcast_enabled", false)).await?;
    let uuid = reload(id).await?.uuid_string();

    app.command(&format!("network:broadcast:ensure {uuid}"))
        .await
        .assert_successful();

    assert_eq!(reload(id).await?.broadcast_pid, Some(4242));
    queue.assert_nothing_pushed();
    Ok(())
}

#[laravel::test]
async fn ensure_fails_when_nothing_can_be_broadcast(app: Application) -> laravel::Result<()> {
    // Issue #1730: a manual schedule has nothing to generate, and the start finds no programme
    let _http = proxy(200);
    let fixture = Fixture::new().await?;
    let id = fixture
        .network(None, |values| {
            values.set("broadcast_enabled", false).set("schedule_type", "manual")
        })
        .await?;

    app.command(&format!("network:broadcast:ensure {id}"))
        .await
        .assert_failed();

    let network = reload(id).await?;
    assert_eq!(network.broadcast_pid, None);
    assert_eq!(network.broadcast_started_at, None);
    Ok(())
}

#[laravel::test]
async fn heal_restarts_a_dead_broadcast_from_its_reference(app: Application) -> laravel::Result<()> {
    let http = proxy(200);
    let fixture = Fixture::new().await?;
    let id = fixture
        .airing(|values| {
            values
                .set("broadcast_pid", 999_999)
                .set("broadcast_started_at", fixture.at(-300))
        })
        .await?;

    app.command("network:broadcast:heal --dry-run")
        .await
        .assert_successful();
    assert_eq!(reload(id).await?.broadcast_pid, Some(999_999));

    app.command("network:broadcast:heal").await.assert_successful();
    let network = reload(id).await?;
    assert_eq!(network.broadcast_pid, Some(4242));
    assert!(network.broadcast_started_at.is_some());
    assert!(
        start_payload(&http)["seek_seconds"]
            .as_i64()
            .is_some_and(|seek| seek > 0)
    );
    Ok(())
}

/// GHSA-hfj4-3rvv-295f: the PHP app listed every enabled network of a user, or of a media
/// server, by its sequential id and with no auth, which let anyone walk the ids and collect each
/// network's UUID stream URL. Those lists aren't served; a network playlist lists networks
/// behind the playlist's own auth.
#[laravel::test]
async fn networks_are_not_listed_by_user_or_media_server_id(app: Application) -> laravel::Result<()> {
    let fixture = Fixture::new().await?;
    let integration = fixture.integration("jellyfin").await?;
    let id = fixture.network(Some(integration), |values| values).await?;
    let uuid = reload(id).await?.uuid_string();

    for path in [
        format!("/networks/{}/playlist.m3u", fixture.user_id),
        format!("/networks/{}/epg.xml", fixture.user_id),
        format!("/media-integration/{integration}/networks/playlist.m3u"),
        format!("/media-integration/{integration}/networks/epg.xml"),
    ] {
        // Nothing answers it: a 404, or the UI's own `/networks` pages sending a guest to sign in
        let response = app.get(&path).await;
        let status = response.status().as_u16();
        assert!(status == 404 || status == 302, "{path} answered {status}");
        assert!(!response.text().contains(&uuid), "{path} leaked the network's UUID");
    }

    // The network's own URL, by its UUID, still answers
    app.get(format!("/network/{uuid}/playlist.m3u"))
        .await
        .assert_ok()
        .assert_see(&format!("/network/{uuid}/"));
    Ok(())
}

/// The routes have no auth, so only a network's UUID names it: its sequential id, which anyone
/// can count through, doesn't.
#[laravel::test]
async fn a_network_is_named_by_its_uuid_only(app: Application) -> laravel::Result<()> {
    let _http = proxy_with(200, true, Some("#EXTM3U\n#EXTINF:6.0,\nlive000001.ts\n"));
    let fixture = Fixture::new().await?;
    let id = fixture
        .airing(|values| {
            values
                .set("broadcast_pid", 10)
                .set("broadcast_started_at", fixture.at(-600))
        })
        .await?;
    let uuid = reload(id).await?.uuid_string();

    for file in [
        "playlist.m3u",
        "now-playing",
        "epg.xml",
        "epg.xml.gz",
        "live.m3u8",
        "live000001.ts",
        "hls-variant/live000001.ts",
    ] {
        let named = app.get(format!("/network/{uuid}/{file}")).await.status().as_u16();
        assert!(matches!(named, 200 | 302), "{file} answered {named} by UUID");
        for value in [id.to_string(), "movies".to_owned()] {
            let response = app.get(format!("/network/{value}/{file}")).await;
            assert_eq!(response.status().as_u16(), 404, "/network/{value}/{file}");
            assert!(!response.text().contains(&uuid), "{file} leaked the network's UUID");
        }
    }
    app.get(format!("/network/{id}/stream.ts")).await.assert_status(404);
    Ok(())
}

/// Without a media server of its own, a network streams from the one its content's cover names,
/// when that is the content owner's.
#[laravel::test]
async fn a_cover_naming_another_users_server_does_not_borrow_it(_app: Application) -> laravel::Result<()> {
    for own in [false, true] {
        let http = proxy(200);
        let fixture = Fixture::new().await?;
        let other = Fixture::new().await?;
        let integration = if own { &fixture } else { &other }.integration("emby").await?;
        let network = fixture.network(None, |values| values).await?;
        let vod = fixture.vod("item-1").await?;
        db::table("channels")
            .filter(col("id").eq(vod))
            .update(Values::new().set(
                "info",
                json!({"media_server_id": "item-1", "cover_big": format!("/media-server/{integration}/image/1")}),
            ))
            .await?;
        fixture.programme(network, vod, -600, 1200).await?;

        let mut network = reload(network).await?;
        Broadcaster::load().await?.start_now(&mut network).await?;
        let started = http.sent().iter().any(|request| request.url().ends_with("/start"));
        assert_eq!(started, own);
    }
    Ok(())
}

/// `/network/{uuid}/stream.ts` finds its media server as the broadcast does.
#[laravel::test]
async fn a_stream_does_not_borrow_another_users_server(app: Application) -> laravel::Result<()> {
    for own in [false, true] {
        let http = client::fake()
            .with("/streams", json!({"stream_id": "network-stream"}))
            .prevent_stray_requests();
        let fixture = Fixture::new().await?;
        let other = Fixture::new().await?;
        let integration = if own { &fixture } else { &other }.integration("emby").await?;
        let network = fixture
            .network(None, |values| {
                values
                    .set("broadcast_pid", 10)
                    .set("broadcast_started_at", fixture.at(-600))
            })
            .await?;
        let vod = fixture.vod("item-1").await?;
        db::table("channels")
            .filter(col("id").eq(vod))
            .update(Values::new().set(
                "info",
                json!({"media_server_id": "item-1", "cover_big": format!("/media-server/{integration}/image/1")}),
            ))
            .await?;
        fixture.programme(network, vod, -600, 1200).await?;

        let uuid = reload(network).await?.uuid_string();
        let response = app
            .get(format!("/network/{uuid}/stream.ts"))
            .header("Accept", "application/json")
            .await;
        if own {
            response.assert_redirect_contains("network-stream");
            let payload: Value = http.sent()[0].json()?;
            assert!(payload["url"].as_str().is_some_and(|url| url.contains("server-key")));
        } else {
            response
                .assert_status(404)
                .assert_json_path("message", "No media server integration configured");
            assert!(http.sent().is_empty());
        }
    }
    Ok(())
}
