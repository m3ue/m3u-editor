//! The scheduler's hourly tasks: abandoned watch history sessions closed, network schedules
//! running out regenerated, and the AIOStreams entries that never resolved retried.

use app::jobs::{
    GenerateNetworkSchedule, NotifyAioStreamsResolutionComplete, ResolveAioStreamsChannel, ResolveAioStreamsEpisode,
};
use app::support::app_time;
use app::support::php_cache::CacheLock;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::queue;
use laravel::testing::prelude::*;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;

async fn user() -> laravel::Result<i64> {
    db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "Alice")
                .set("email", format!("{}@example.test", laravel::str::uuid()))
                .set("password", "unused"),
            "id",
        )
        .await
}

/// The editor's wall clock (UTC in tests), moved by this many hours, as a column holds it.
fn hours_from_now(hours: i64) -> DateTime {
    app_time::column(
        app_time::instant() + laravel::time::ToSpan::hours(hours),
        &TimeZone::UTC,
    )
}

#[laravel::test]
async fn sessions_open_for_a_day_are_closed_without_a_length(_app: Application) -> laravel::Result<()> {
    let alice = user().await?;
    let session = |client: &'static str, started: DateTime| {
        db::table("stream_watch_sessions").insert_get_id(
            Values::new()
                .set("user_id", alice)
                .set("content_type", "live")
                .set("proxy_stream_id", "stream")
                .set("proxy_client_id", client)
                .set("started_at", started),
            "id",
        )
    };
    let abandoned: i64 = session("old", hours_from_now(-25)).await?;
    let watching: i64 = session("new", hours_from_now(-2)).await?;

    assert_eq!(app::proxy::history::close_abandoned(&TimeZone::UTC).await?, 1);
    let reason = |id: i64| {
        db::table("stream_watch_sessions")
            .filter(col("id").eq(id))
            .value::<String>("end_reason")
    };
    assert_eq!(reason(abandoned).await?.as_deref(), Some("no_disconnect"));
    assert_eq!(reason(watching).await?, None);
    Ok(())
}

/// A proxy that restarted never reports its clients' disconnects, so the sessions on streams it
/// no longer has are closed without waiting a day, but only once it answers.
#[laravel::test]
async fn sessions_on_streams_the_proxy_dropped_are_closed(_app: Application) -> laravel::Result<()> {
    let alice = user().await?;
    let session = |stream: &'static str, started: DateTime| {
        db::table("stream_watch_sessions").insert_get_id(
            Values::new()
                .set("user_id", alice)
                .set("content_type", "live")
                .set("proxy_stream_id", stream)
                .set("proxy_client_id", stream)
                .set("started_at", started),
            "id",
        )
    };
    let dropped: i64 = session("dropped", hours_from_now(-2)).await?;
    let playing: i64 = session("playing", hours_from_now(-2)).await?;
    // Started after the proxy may have listed its streams
    let starting: i64 = session("starting", hours_from_now(0)).await?;
    let reason = |id: i64| {
        db::table("stream_watch_sessions")
            .filter(col("id").eq(id))
            .value::<String>("end_reason")
    };

    let http = client::fake().with("*/streams", client::response().status(500));
    assert_eq!(app::proxy::history::close_gone(&TimeZone::UTC).await?, 0);
    drop(http);

    let _http = client::fake().with("*/streams", json!({"streams": [{"stream_id": "playing"}]}));
    assert_eq!(app::proxy::history::close_gone(&TimeZone::UTC).await?, 1);
    assert_eq!(reason(dropped).await?.as_deref(), Some("no_disconnect"));
    assert_eq!(reason(playing).await?, None);
    assert_eq!(reason(starting).await?, None);
    Ok(())
}

#[laravel::test]
async fn network_schedules_running_out_are_regenerated(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<GenerateNetworkSchedule>();
    let alice = user().await?;
    let network = |values: Values| {
        db::table("networks").insert_get_id(
            values.set("name", "Channel").set("user_id", alice).set("enabled", true),
            "id",
        )
    };
    let generated = || Values::new().set("schedule_generated_at", hours_from_now(-1));
    let never: i64 = network(Values::new()).await?;
    let ending: i64 = network(generated()).await?;
    let covered: i64 = network(generated()).await?;
    // A sequential schedule unless set
    let manual: i64 = network(Values::new().set("schedule_type", "manual")).await?;
    let off: i64 = network(Values::new().set("auto_regenerate_schedule", false)).await?;
    for (id, ends_in) in [(ending, 5), (covered, 48)] {
        db::table("network_programmes")
            .insert(
                Values::new()
                    .set("network_id", id)
                    .set("title", "Show")
                    .set("start_time", hours_from_now(ends_in - 1))
                    .set("end_time", hours_from_now(ends_in))
                    .set("duration_seconds", 3600)
                    .set("contentable_type", "App\\Models\\Channel")
                    .set("contentable_id", 1),
            )
            .await?;
    }

    assert_eq!(app::network::scheduled::regenerate_due_schedules().await?, 2);
    for queued in [never, ending] {
        queue.assert_pushed_where::<GenerateNetworkSchedule>(|job| {
            job.options.network_id == queued && !job.options.force_reset && job.context["notify"] == false
        });
    }
    for skipped in [covered, manual, off] {
        queue.assert_not_pushed_where::<GenerateNetworkSchedule>(|job| job.options.network_id == skipped);
    }
    Ok(())
}

#[laravel::test]
async fn pending_aiostreams_entries_resolve_in_a_capped_batch(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let alice = user().await?;
    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "AIO")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", alice),
            "id",
        )
        .await?;
    let integration: i64 = db::table("media_server_integrations")
        .insert_get_id(
            Values::new()
                .set("name", "AIOStreams")
                .set("type", "aiostreams")
                .set("user_id", alice),
            "id",
        )
        .await?;
    let mut movies = Vec::new();
    for status in ["failed", "failed", "failed", "resolved"] {
        movies.push(
            db::table("channels")
                .insert_get_id(
                    Values::new()
                        .set("user_id", alice)
                        .set("playlist_id", playlist)
                        .set("is_custom", true)
                        .set("aio_integration_id", integration)
                        .set("aio_resolution_status", status),
                    "id",
                )
                .await?,
        );
    }
    let series = |integration: Option<i64>| {
        db::table("series").insert_get_id(
            Values::new()
                .set("name", "Show")
                .set("import_batch_no", "x")
                .set("user_id", alice)
                .set("playlist_id", playlist)
                .set("aio_integration_id", integration),
            "id",
        )
    };
    let integrated: i64 = series(Some(integration)).await?;
    let orphaned: i64 = series(None).await?;
    let mut episodes = Vec::new();
    for (series_id, status, air_hours) in [
        (integrated, "scheduled", -1),
        (integrated, "scheduled", 24),
        (orphaned, "failed", -1),
    ] {
        let season: i64 = db::table("seasons")
            .insert_get_id(
                Values::new()
                    .set("name", "Season 1")
                    .set("import_batch_no", "x")
                    .set("user_id", alice)
                    .set("playlist_id", playlist)
                    .set("series_id", series_id),
                "id",
            )
            .await?;
        episodes.push(
            db::table("episodes")
                .insert_get_id(
                    Values::new()
                        .set("import_batch_no", "x")
                        .set("user_id", alice)
                        .set("playlist_id", playlist)
                        .set("series_id", series_id)
                        .set("season_id", season)
                        .set("is_custom", true)
                        .set("aio_item_id", "tt1")
                        .set("aio_resolution_status", status)
                        .set("aio_air_date", hours_from_now(air_hours)),
                    "id",
                )
                .await?,
        );
    }
    // The test Redis outlives the database, whose ids restart
    for id in &movies {
        CacheLock::force_release(&format!(
            "laravel_unique_job:App\\Jobs\\ResolveAioStreamsChannel:resolve-aio-channel-{id}"
        ))
        .await;
    }
    for id in &episodes {
        CacheLock::force_release(&format!(
            "laravel_unique_job:App\\Jobs\\ResolveAioStreamsEpisode:resolve-aio-episode-{id}"
        ))
        .await;
    }

    // Two movies first (half of three), then the aired episode, then nothing more to take
    assert_eq!(app::media::aiostreams_pending::resolve_pending(3).await?, (2, 1));
    for movie in &movies[..2] {
        queue.assert_pushed_where::<ResolveAioStreamsChannel>(|job| job.channel_id == *movie);
    }
    queue.assert_pushed_where::<ResolveAioStreamsEpisode>(|job| job.episode_id == episodes[0]);
    queue.assert_pushed_times::<ResolveAioStreamsEpisode>(1);
    queue.assert_pushed_where::<NotifyAioStreamsResolutionComplete>(|job| {
        job.user_id == Some(alice) && job.channel_ids.len() == 2 && job.episode_ids == [episodes[0]]
    });
    Ok(())
}
