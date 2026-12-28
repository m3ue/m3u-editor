//! AIOStreams resolution (the editor's `ResolveAioStreamsChannel`, `ResolveAioStreamsEpisode`
//! and `NotifyAioStreamsResolutionComplete`): an AIOStreams movie or episode's best streams
//! stored behind the media proxy with a hidden failover chain, match profiles and manual picks
//! honored, empty answers retried, and one summary once a batch settles.

use app::jobs::{
    AddAioStreamsItemsToLibrary, AioStreamsBulkAdded, AioStreamsResolved, NotifyAioStreamsResolutionComplete,
    ResolveAioStreamsChannel, ResolveAioStreamsEpisode,
};
use app::media::aiostreams_candidates::stream_key;
use app::support::php_cache::CacheLock;
use std::sync::atomic::{AtomicI64, Ordering};

use laravel::db::{self, AssertSqlSafe, Values, col};
use laravel::http::client;
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

struct Fixture {
    user_id: i64,
    playlist_id: i64,
    integration_id: i64,
}

/// Where each test's channel and episode ids start: every test database numbers its rows from
/// 1, and the resolve jobs' unique locks, named by those ids, are in the Redis the tests running
/// beside each other share, so a lock one test holds would drop another's push.
static FIRST_IDS: AtomicI64 = AtomicI64::new(0);

async fn fixture() -> laravel::Result<Fixture> {
    let first = 100_000 + FIRST_IDS.fetch_add(1, Ordering::Relaxed) * 1_000;
    // Sequences have no query builder form
    db::default_connection()?
        .query(AssertSqlSafe(format!(
            "SELECT setval('channels_id_seq', {first}), setval('episodes_id_seq', {first})"
        )))
        .unprepared()
        .await?;
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", laravel::str::uuid().to_string() + "@example.test")
                .set("password", "secret")
                // A `.test` server may resolve to a private address, which only an admin's may use
                .set("is_admin", true)
                // The Media Servers' pages are for users who may use integrations
                .set("permissions", serde_json::json!(["use_integrations"])),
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
    let integration_id: i64 = db::table("media_server_integrations")
        .insert_get_id(
            Values::new()
                .set("name", "Test AIOStreams")
                .set("type", "aiostreams")
                .set("enabled", true)
                .set("manifest_url", "https://aiostreams.test/abc/manifest.json")
                .set("playlist_id", playlist_id)
                .set("user_id", user_id),
            "id",
        )
        .await?;
    Ok(Fixture {
        user_id,
        playlist_id,
        integration_id,
    })
}

impl Fixture {
    async fn movie(&self, item_id: &str, overrides: impl FnOnce(Values) -> Values) -> laravel::Result<i64> {
        db::table("channels")
            .insert_get_id(
                overrides(
                    Values::new()
                        .set("user_id", self.user_id)
                        .set("playlist_id", self.playlist_id)
                        .set("title", "The Odyssey")
                        .set("is_custom", true)
                        .set("is_vod", true)
                        .set("enabled", true)
                        .set("aio_integration_id", self.integration_id)
                        .set("aio_item_id", item_id)
                        .set("aio_type", "movie")
                        .set("aio_resolution_status", "pending"),
                ),
                "id",
            )
            .await
    }

    async fn series(&self) -> laravel::Result<i64> {
        db::table("series")
            .insert_get_id(
                Values::new()
                    .set("user_id", self.user_id)
                    .set("playlist_id", self.playlist_id)
                    .set("name", "The Show")
                    .set("import_batch_no", "batch")
                    .set("enabled", true)
                    .set("is_custom", true)
                    .set("aio_integration_id", self.integration_id),
                "id",
            )
            .await
    }

    async fn episode(
        &self,
        series_id: i64,
        item_id: &str,
        overrides: impl FnOnce(Values) -> Values,
    ) -> laravel::Result<i64> {
        let season_id: i64 = db::table("seasons")
            .insert_get_id(
                Values::new()
                    .set("name", "Season 1")
                    .set("import_batch_no", "batch")
                    .set("user_id", self.user_id)
                    .set("playlist_id", self.playlist_id)
                    .set("series_id", series_id),
                "id",
            )
            .await?;
        db::table("episodes")
            .insert_get_id(
                overrides(
                    Values::new()
                        .set("user_id", self.user_id)
                        .set("playlist_id", self.playlist_id)
                        .set("series_id", series_id)
                        .set("season_id", season_id)
                        .set("import_batch_no", "batch")
                        .set("enabled", true)
                        .set("is_custom", true)
                        .set("season", 1)
                        .set("episode_num", 1)
                        .set("aio_item_id", item_id)
                        .set("aio_resolution_status", "pending"),
                ),
                "id",
            )
            .await
    }

    async fn profile(&self, rules: Value) -> laravel::Result<i64> {
        db::table("aio_streams_match_profiles")
            .insert_get_id(
                Values::new()
                    .set("user_id", self.user_id)
                    .set("name", "Profile")
                    .set("rules", rules),
                "id",
            )
            .await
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

fn streams(entries: &[(&str, &str)]) -> Value {
    json!({
        "streams": entries
            .iter()
            .map(|(name, url)| json!({"name": name, "url": url}))
            .collect::<Vec<_>>()
    })
}

async fn resolve_channel(channel_id: i64) -> laravel::Result<AioStreamsResolved> {
    ResolveAioStreamsChannel { channel_id, attempt: 1 }.run().await
}

async fn resolve_episode(episode_id: i64) -> laravel::Result<AioStreamsResolved> {
    ResolveAioStreamsEpisode { episode_id, attempt: 1 }.run().await
}

/// A row's column, read past the failover-clone scope.
async fn column<T: laravel::db::Decode + Send + 'static>(table: &str, id: i64, name: &str) -> laravel::Result<T> {
    Ok(db::table(table)
        .filter(col("id").eq(id))
        .value::<T>(name)
        .await?
        .expect("row"))
}

async fn channel_failovers(channel_id: i64) -> laravel::Result<Vec<i64>> {
    db::table("channel_failovers")
        .filter(col("channel_id").eq(channel_id))
        .order_by("sort")
        .pluck("channel_failover_id")
        .await
}

async fn episode_failovers(episode_id: i64) -> laravel::Result<Vec<i64>> {
    db::table("episode_failovers")
        .filter(col("episode_id").eq(episode_id))
        .order_by("sort")
        .pluck("episode_failover_id")
        .await
}

fn resolved_url(data: &Value) -> Option<&str> {
    data.pointer("/aiostreams/resolved_url").and_then(Value::as_str)
}

// --- Movies ---

#[laravel::test]
async fn resolves_the_top_candidates_into_a_hidden_failover_chain(app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let http = client::fake().with(
        "https://aiostreams.test/abc/stream/movie/tt1234567.json*",
        streams(&[
            ("Movie.720p", "https://example.com/720p.mkv"),
            ("Movie.2160p.HDR10", "https://example.com/2160p.mkv"),
            ("Movie.1080p", "https://example.com/1080p.mkv"),
            ("Movie.480p", "https://example.com/480p.mkv"),
        ]),
    );
    let channel_id = fixture.movie("tt1234567", |values| values).await?;

    assert_eq!(resolve_channel(channel_id).await?, AioStreamsResolved::Applied);

    // The resolved URL is kept internal, behind the media proxy keyed by the row's own id
    let url: String = column("channels", channel_id, "url").await?;
    assert!(url.contains(&format!(
        "/aiostreams-media/{}/channel/{channel_id}/stream",
        fixture.integration_id
    )));
    let movie_data: Value = column("channels", channel_id, "movie_data").await?;
    assert_eq!(resolved_url(&movie_data), Some("https://example.com/2160p.mkv"));
    let status: String = column("channels", channel_id, "aio_resolution_status").await?;
    assert_eq!(status, "resolved");
    let extension: String = column("channels", channel_id, "container_extension").await?;
    assert_eq!(extension, "mkv");

    // Three candidates by default: the primary and two hidden clones, each behind its own URL
    let clones = channel_failovers(channel_id).await?;
    assert_eq!(clones.len(), 2);
    let clone_url: String = column("channels", clones[0], "url").await?;
    assert!(clone_url.contains(&format!(
        "/aiostreams-media/{}/channel/{}/stream",
        fixture.integration_id, clones[0]
    )));
    let clone_data: Value = column("channels", clones[0], "movie_data").await?;
    assert_eq!(resolved_url(&clone_data), Some("https://example.com/1080p.mkv"));
    let hidden: bool = column("channels", clones[0], "is_aio_failover_clone").await?;
    assert!(hidden);
    let enabled: bool = column("channels", clones[0], "enabled").await?;
    assert!(!enabled);
    drop(http);

    // A provider error answers as an error, not as playable media
    let _http = client::fake().with(
        "https://example.com/*",
        client::response().status(404).body("Not Found"),
    );
    let path = &url[url.find("/aiostreams-media/").unwrap_or_default()..];
    let response = app.get(path).await;
    response.assert_status(404);
    assert!(
        response
            .header("content-type")
            .is_some_and(|value| value.contains("json"))
    );
    Ok(())
}

#[laravel::test]
async fn retries_an_empty_answer_then_marks_the_movie_failed(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let queue = queue::fake().only::<ResolveAioStreamsChannel>();
    let _http = client::fake().with("https://aiostreams.test/*", json!({"streams": []}));
    let channel_id = fixture.movie("tt1234567", |values| values).await?;
    let lock = format!("laravel_unique_job:App\\Jobs\\ResolveAioStreamsChannel:resolve-aio-channel-{channel_id}");
    CacheLock::force_release(&lock).await;

    assert_eq!(resolve_channel(channel_id).await?, AioStreamsResolved::Retrying);
    let pushed = queue.pushed::<ResolveAioStreamsChannel>();
    assert_eq!(pushed.len(), 1);
    assert_eq!((pushed[0].channel_id, pushed[0].attempt), (channel_id, 2));
    assert_eq!(pushed[0].delay().as_secs(), 20);
    let status: String = column("channels", channel_id, "aio_resolution_status").await?;
    assert_eq!(status, "pending");

    let last = ResolveAioStreamsChannel { channel_id, attempt: 3 }.run().await?;
    assert_eq!(last, AioStreamsResolved::Failed);
    let status: String = column("channels", channel_id, "aio_resolution_status").await?;
    assert_eq!(status, "failed");
    CacheLock::force_release(&lock).await;
    Ok(())
}

// --- Episodes ---

#[laravel::test]
async fn resolves_an_episode_and_re_enables_it(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let _http = client::fake().with(
        "https://aiostreams.test/abc/stream/series/tt1:1:1.json*",
        streams(&[
            ("Episode.720p", "https://example.com/720p.mkv"),
            ("Episode.2160p.HDR10", "https://example.com/2160p.mkv"),
            ("Episode.1080p", "https://example.com/1080p.mkv"),
        ]),
    );
    let series_id = fixture.series().await?;
    // Disabled while it hadn't aired yet
    let episode_id = fixture
        .episode(series_id, "tt1:1:1", |values| {
            values.set("enabled", false).set("aio_resolution_status", "scheduled")
        })
        .await?;

    assert_eq!(resolve_episode(episode_id).await?, AioStreamsResolved::Applied);

    let url: String = column("episodes", episode_id, "url").await?;
    assert!(url.contains(&format!(
        "/aiostreams-media/{}/episode/{episode_id}/stream",
        fixture.integration_id
    )));
    let info: Value = column("episodes", episode_id, "info").await?;
    assert_eq!(resolved_url(&info), Some("https://example.com/2160p.mkv"));
    let extension: String = column("episodes", episode_id, "container_extension").await?;
    assert_eq!(extension, "mkv");
    let enabled: bool = column("episodes", episode_id, "enabled").await?;
    assert!(enabled);

    let clones = episode_failovers(episode_id).await?;
    assert_eq!(clones.len(), 2);
    let clone_url: String = column("episodes", clones[0], "url").await?;
    assert!(clone_url.contains(&format!(
        "/aiostreams-media/{}/episode/{}/stream",
        fixture.integration_id, clones[0]
    )));
    let hidden: bool = column("episodes", clones[0], "is_aio_failover_clone").await?;
    assert!(hidden);
    Ok(())
}

#[laravel::test]
async fn retries_an_empty_answer_then_marks_the_episode_failed(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let queue = queue::fake().only::<ResolveAioStreamsEpisode>();
    let _http = client::fake().with("https://aiostreams.test/*", json!({"streams": []}));
    let series_id = fixture.series().await?;
    let episode_id = fixture.episode(series_id, "tt1:1:1", |values| values).await?;
    let lock = format!("laravel_unique_job:App\\Jobs\\ResolveAioStreamsEpisode:resolve-aio-episode-{episode_id}");
    CacheLock::force_release(&lock).await;

    assert_eq!(resolve_episode(episode_id).await?, AioStreamsResolved::Retrying);
    let pushed = queue.pushed::<ResolveAioStreamsEpisode>();
    assert_eq!(pushed.len(), 1);
    assert_eq!((pushed[0].episode_id, pushed[0].attempt), (episode_id, 2));

    let last = ResolveAioStreamsEpisode { episode_id, attempt: 3 }.run().await?;
    assert_eq!(last, AioStreamsResolved::Failed);
    let status: String = column("episodes", episode_id, "aio_resolution_status").await?;
    assert_eq!(status, "failed");
    CacheLock::force_release(&lock).await;
    Ok(())
}

// --- Match profiles ---

/// An English 4K remux, a French 1080p release and a Russian voice-over 4K release.
fn profile_streams() -> Value {
    let gib: i64 = 1_073_741_824;
    json!({"streams": [
        {"name": "4K", "url": "https://debrid.test/en-4k", "behaviorHints": {"filename": "The.Odyssey.2026.2160p.UHD.Remux.HEVC-GRP.mkv", "videoSize": 80 * gib}},
        {"name": "1080p", "url": "https://debrid.test/fr-1080", "behaviorHints": {"filename": "The.Odyssey.2026.MULTi.VFQ.1080p.WEB-DL.mkv", "videoSize": 4 * gib}},
        {"name": "4K", "url": "https://debrid.test/ru-4k", "behaviorHints": {"filename": "Одиссея (2026) 2160p BDRemux | D, P, A", "videoSize": 90 * gib}},
    ]})
}

async fn resolved_movie_url(channel_id: i64) -> laravel::Result<Option<String>> {
    resolve_channel(channel_id).await?;
    let movie_data: Option<Value> = db::table("channels")
        .filter(col("id").eq(channel_id))
        .value("movie_data")
        .await?;
    Ok(movie_data.as_ref().and_then(resolved_url).map(str::to_owned))
}

#[laravel::test]
async fn ranks_by_the_built_in_order_without_a_profile(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let _http = client::fake().with("https://aiostreams.test/abc/stream/*", profile_streams());
    let channel_id = fixture.movie("tt1", |values| values).await?;

    // Largest 2160p first: the voice-over release, exactly what profiles are for
    assert_eq!(
        resolved_movie_url(channel_id).await?.as_deref(),
        Some("https://debrid.test/ru-4k")
    );
    Ok(())
}

#[laravel::test]
async fn applies_the_integration_movie_default_and_a_title_override(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let _http = client::fake().with("https://aiostreams.test/abc/stream/*", profile_streams());
    let english = fixture
        .profile(json!({"languages": ["en", "original"], "require_language": true}))
        .await?;
    let french = fixture
        .profile(json!({"languages": ["fr"], "require_language": true}))
        .await?;
    db::table("media_server_integrations")
        .filter(col("id").eq(fixture.integration_id))
        .update(Values::new().set("aiostreams_movie_profile_id", english))
        .await?;
    let default_movie = fixture.movie("tt1", |values| values).await?;
    let overridden = fixture
        .movie("tt1", |values| values.set("aio_match_profile_id", french))
        .await?;

    assert_eq!(
        resolved_movie_url(default_movie).await?.as_deref(),
        Some("https://debrid.test/en-4k")
    );
    assert_eq!(channel_failovers(default_movie).await?.len(), 1);
    assert_eq!(
        resolved_movie_url(overridden).await?.as_deref(),
        Some("https://debrid.test/fr-1080")
    );
    Ok(())
}

#[laravel::test]
async fn resolves_an_episode_with_its_series_override(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let _http = client::fake().with("https://aiostreams.test/abc/stream/*", profile_streams());
    let series_default = fixture.profile(json!({"resolutions": [1080]})).await?;
    let english = fixture
        .profile(json!({"languages": ["en", "original"], "require_language": true}))
        .await?;
    db::table("media_server_integrations")
        .filter(col("id").eq(fixture.integration_id))
        .update(Values::new().set("aiostreams_series_profile_id", series_default))
        .await?;
    let series_id = fixture.series().await?;
    let episode_id = fixture.episode(series_id, "tt2:1:1", |values| values).await?;

    resolve_episode(episode_id).await?;
    let info: Value = column("episodes", episode_id, "info").await?;
    assert_eq!(resolved_url(&info), Some("https://debrid.test/fr-1080"));

    db::table("series")
        .filter(col("id").eq(series_id))
        .update(Values::new().set("aio_match_profile_id", english))
        .await?;
    resolve_episode(episode_id).await?;
    let info: Value = column("episodes", episode_id, "info").await?;
    assert_eq!(resolved_url(&info), Some("https://debrid.test/en-4k"));
    Ok(())
}

#[laravel::test]
async fn falls_back_to_the_best_stream_when_nothing_matches(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let _http = client::fake().with("https://aiostreams.test/abc/stream/*", profile_streams());
    let german = fixture
        .profile(json!({"languages": ["de"], "require_language": true}))
        .await?;
    let channel_id = fixture
        .movie("tt1", |values| values.set("aio_match_profile_id", german))
        .await?;

    assert!(resolved_movie_url(channel_id).await?.is_some());
    let status: String = column("channels", channel_id, "aio_resolution_status").await?;
    assert_ne!(status, "failed");
    Ok(())
}

#[laravel::test]
async fn leaves_the_title_unresolved_when_the_profile_says_so(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let _http = client::fake().with("https://aiostreams.test/abc/stream/*", profile_streams());
    let german = fixture
        .profile(json!({"languages": ["de"], "require_language": true, "when_no_match": "leave_unresolved"}))
        .await?;
    let channel_id = fixture
        .movie("tt1", |values| values.set("aio_match_profile_id", german))
        .await?;

    assert_eq!(resolved_movie_url(channel_id).await?, None);
    let status: String = column("channels", channel_id, "aio_resolution_status").await?;
    assert_eq!(status, "failed");
    Ok(())
}

#[laravel::test]
async fn keeps_the_number_of_streams_the_profile_asks_for(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let _http = client::fake().with("https://aiostreams.test/abc/stream/*", profile_streams());
    let single = fixture.profile(json!({"max_candidates": 1})).await?;
    let channel_id = fixture
        .movie("tt1", |values| values.set("aio_match_profile_id", single))
        .await?;

    resolve_channel(channel_id).await?;
    assert!(channel_failovers(channel_id).await?.is_empty());
    let status: String = column("channels", channel_id, "aio_resolution_status").await?;
    assert_eq!(status, "resolved");
    Ok(())
}

#[laravel::test]
async fn keeps_a_manual_pick_the_profile_would_exclude(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let _http = client::fake().with("https://aiostreams.test/abc/stream/*", profile_streams());
    let english = fixture
        .profile(json!({"languages": ["en", "original"], "require_language": true}))
        .await?;
    let picked = stream_key(&profile_streams()["streams"][2]);
    let channel_id = fixture
        .movie("tt1", |values| {
            values
                .set("aio_match_profile_id", english)
                .set("movie_data", json!({"aiostreams": {"manual_keys": [picked]}}))
        })
        .await?;

    assert_eq!(
        resolved_movie_url(channel_id).await?.as_deref(),
        Some("https://debrid.test/ru-4k")
    );
    Ok(())
}

#[laravel::test]
async fn ignores_another_users_profile(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let _http = client::fake().with("https://aiostreams.test/abc/stream/*", profile_streams());
    let stranger: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "stranger")
                .set("email", "stranger@example.test")
                .set("password", "secret"),
            "id",
        )
        .await?;
    let french = db::table("aio_streams_match_profiles")
        .insert_get_id(
            Values::new()
                .set("user_id", stranger)
                .set("name", "Theirs")
                .set("rules", json!({"languages": ["fr"], "require_language": true})),
            "id",
        )
        .await?;
    let channel_id = fixture
        .movie("tt1", |values| values.set("aio_match_profile_id", french))
        .await?;

    assert_eq!(
        resolved_movie_url(channel_id).await?.as_deref(),
        Some("https://debrid.test/ru-4k")
    );
    Ok(())
}

// --- Manual picks ---

fn manual_streams() -> Vec<Value> {
    [
        ("Movie 2160p Voice Over", "movie.2160p.vo.mkv"),
        ("Movie 1080p Original", "movie.1080p.orig.mkv"),
        ("Movie 720p Original", "movie.720p.orig.mkv"),
    ]
    .into_iter()
    .map(|(name, filename)| {
        json!({
            "name": name,
            "description": format!("{name}\nEnglish"),
            "url": format!("https://debrid.test/{filename}"),
            "behaviorHints": {"filename": filename},
        })
    })
    .collect()
}

#[laravel::test]
async fn keeps_a_manual_pick_when_re_resolved(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let streams = manual_streams();
    let _http = client::fake().with(
        "https://aiostreams.test/abc/stream/movie/tt1234567.json*",
        json!({"streams": streams}),
    );
    let picked = stream_key(&streams[1]);
    let channel_id = fixture
        .movie("tt1234567", |values| {
            values
                .set("aio_resolution_status", "resolved")
                .set("movie_data", json!({"aiostreams": {"manual_keys": [picked]}}))
        })
        .await?;

    resolve_channel(channel_id).await?;
    let movie_data: Value = column("channels", channel_id, "movie_data").await?;
    assert_eq!(
        resolved_url(&movie_data),
        Some("https://debrid.test/movie.1080p.orig.mkv")
    );
    assert_eq!(movie_data["aiostreams"]["manual_keys"], json!([picked]));
    assert!(channel_failovers(channel_id).await?.is_empty());
    Ok(())
}

#[laravel::test]
async fn drops_a_manual_pick_no_longer_offered(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let _http = client::fake().with(
        "https://aiostreams.test/abc/stream/movie/tt1234567.json*",
        json!({"streams": manual_streams()}),
    );
    let channel_id = fixture
        .movie("tt1234567", |values| {
            values.set("aio_resolution_status", "resolved").set(
                "movie_data",
                json!({"aiostreams": {"manual_keys": [app::support::hash::sha1("gone")]}}),
            )
        })
        .await?;

    resolve_channel(channel_id).await?;
    let movie_data: Value = column("channels", channel_id, "movie_data").await?;
    assert!(movie_data["aiostreams"].get("manual_keys").is_none());
    assert_eq!(
        resolved_url(&movie_data),
        Some("https://debrid.test/movie.2160p.vo.mkv")
    );
    assert_eq!(channel_failovers(channel_id).await?.len(), 2);
    Ok(())
}

// --- The summary ---

fn notify(
    channel_ids: Vec<i64>,
    episode_ids: Vec<i64>,
    fixture: &Fixture,
    context: &str,
    attempt: u32,
) -> NotifyAioStreamsResolutionComplete {
    NotifyAioStreamsResolutionComplete {
        channel_ids,
        episode_ids,
        user_id: Some(fixture.user_id),
        context: context.to_owned(),
        attempt,
    }
}

#[laravel::test]
async fn sends_one_summary_once_every_movie_settles(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let mut ids = Vec::new();
    for status in ["resolved", "partial", "failed"] {
        ids.push(
            fixture
                .movie("tt1", |values| values.set("aio_resolution_status", status))
                .await?,
        );
    }

    assert_eq!(notify(ids, vec![], &fixture, "Test Movie", 1).step().await?, None);
    assert_eq!(
        fixture.bell().await?,
        vec![(
            "AIOStreams sync complete: Test Movie".to_owned(),
            "3 movies fetched | 2 resolved | 1 failed".to_owned()
        )]
    );
    Ok(())
}

#[laravel::test]
async fn words_a_series_summary_in_episodes(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let series_id = fixture.series().await?;
    let mut ids = Vec::new();
    for _ in 0..2 {
        ids.push(
            fixture
                .episode(series_id, "tt1:1:1", |values| {
                    values.set("aio_resolution_status", "resolved")
                })
                .await?,
        );
    }

    notify(vec![], ids, &fixture, "The Show", 1).step().await?;
    let bell = fixture.bell().await?;
    assert_eq!(bell[0].1, "2 episodes fetched | 2 resolved | 0 failed");
    Ok(())
}

#[laravel::test]
async fn waits_while_items_are_pending_then_gives_up(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let pending = fixture.movie("tt1", |values| values).await?;
    let resolved = fixture
        .movie("tt1", |values| values.set("aio_resolution_status", "resolved"))
        .await?;

    assert_eq!(
        notify(vec![pending], vec![], &fixture, "Batch", 1).step().await?,
        Some(15)
    );
    assert!(fixture.bell().await?.is_empty());

    assert_eq!(
        notify(vec![pending, resolved], vec![], &fixture, "Batch", 20)
            .step()
            .await?,
        None
    );
    let bell = fixture.bell().await?;
    assert_eq!(bell[0].1, "2 movies fetched | 1 resolved | 0 failed | 1 still pending");
    Ok(())
}

#[laravel::test]
async fn sends_nothing_for_an_empty_batch(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    assert_eq!(notify(vec![], vec![], &fixture, "Nothing", 1).step().await?, None);
    assert!(fixture.bell().await?.is_empty());
    Ok(())
}

// --- Bulk add ---

fn bulk_add_http() -> client::HttpFake {
    client::fake()
        .with(
            "https://aiostreams.test/abc/meta/movie/tt1.json*",
            json!({"meta": {"id": "tt1", "name": "Bulk Movie", "releaseInfo": "2020"}}),
        )
        .with(
            "https://aiostreams.test/abc/meta/series/tt2.json*",
            json!({"meta": {
                "id": "tt2",
                "name": "Bulk Series",
                "videos": [
                    {"season": 0, "episode": 1, "title": "Special", "released": "2019-01-01"},
                    {"season": 1, "episode": 1, "title": "S1E1", "released": "2020-01-01"},
                    {"season": 2, "episode": 1, "title": "S2E1", "released": "2021-01-01"},
                    {"season": 2, "episode": 2, "title": "S2E2", "released": "2099-01-01"},
                    {"season": 3, "episode": 1, "title": "S3E1", "released": "2099-06-01"},
                ],
            }}),
        )
        // A missing title, and the Stremio addon fallback it tries
        .with("*", client::response().status(404))
}

impl Fixture {
    async fn without_tmdb(&self) -> laravel::Result<()> {
        db::table("media_server_integrations")
            .filter(col("id").eq(self.integration_id))
            .update(Values::new().set("aiostreams_tmdb_enrich", false))
            .await?;
        Ok(())
    }

    fn bulk_add(
        &self,
        items: Value,
        profile_id: Option<i64>,
        include_latest_season: bool,
    ) -> AddAioStreamsItemsToLibrary {
        AddAioStreamsItemsToLibrary {
            integration_id: self.integration_id,
            items: serde_json::from_value(items).expect("items"),
            profile_id,
            include_latest_season,
        }
    }
}

/// The resolve locks a bulk add took, so the next run's resolves queue again.
async fn release_resolve_locks(added: &AioStreamsBulkAdded) {
    for id in &added.channel_ids {
        CacheLock::force_release(&format!(
            "laravel_unique_job:App\\Jobs\\ResolveAioStreamsChannel:resolve-aio-channel-{id}"
        ))
        .await;
    }
    for id in &added.episode_ids {
        CacheLock::force_release(&format!(
            "laravel_unique_job:App\\Jobs\\ResolveAioStreamsEpisode:resolve-aio-episode-{id}"
        ))
        .await;
    }
}

#[laravel::test]
async fn bulk_adds_movies_and_series_with_the_latest_aired_season(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    fixture.without_tmdb().await?;
    let queue = queue::fake();
    let _http = bulk_add_http();
    let profile = fixture.profile(json!({})).await?;

    let added = fixture
        .bulk_add(
            json!([
                {"type": "movie", "id": "tt1"},
                {"type": "series", "id": "tt2"},
                {"type": "movie", "id": "missing"},
            ]),
            Some(profile),
            true,
        )
        .run()
        .await?
        .expect("the integration");
    release_resolve_locks(&added).await;

    let movie_profile: Option<i64> = db::table("channels")
        .filter(col("aio_item_id").eq("tt1"))
        .value("aio_match_profile_id")
        .await?;
    assert_eq!(movie_profile, Some(profile));
    let year: String = db::table("channels")
        .filter(col("aio_item_id").eq("tt1"))
        .value("year")
        .await?
        .expect("the movie");
    assert_eq!(year, "2020");
    let (series_id, series_profile): (i64, Option<i64>) = db::table("series")
        .select(["id", "aio_match_profile_id"])
        .filter(col("aio_item_id").eq("tt2"))
        .first()
        .await?
        .expect("the series");
    assert_eq!(series_profile, Some(profile));
    // Season 3 hasn't started airing, so season 2 is the latest; its unaired episode waits
    let episodes: Vec<(String, String)> = db::table("episodes")
        .select(["aio_item_id", "aio_resolution_status"])
        .filter(col("series_id").eq(series_id))
        .order_by("episode_num")
        .get()
        .await?;
    assert_eq!(
        episodes,
        vec![
            ("tt2:2:1".to_owned(), "pending".to_owned()),
            ("tt2:2:2".to_owned(), "scheduled".to_owned())
        ]
    );
    let season_name: String = db::table("seasons")
        .filter(col("series_id").eq(series_id))
        .value("name")
        .await?
        .expect("the season");
    assert_eq!(season_name, "Season 02");

    assert_eq!(queue.pushed::<ResolveAioStreamsEpisode>().len(), 1);
    assert_eq!(queue.pushed::<ResolveAioStreamsChannel>().len(), 1);
    let summary = queue.pushed::<NotifyAioStreamsResolutionComplete>();
    assert_eq!(summary.len(), 1);
    assert_eq!(summary[0].channel_ids, added.channel_ids);
    assert_eq!(summary[0].episode_ids.len(), 1);
    assert_eq!(
        fixture.bell().await?[0].1,
        "2 titles added | 1 could not be loaded from AIOStreams"
    );
    Ok(())
}

#[laravel::test]
async fn bulk_adds_only_the_series_without_the_latest_season(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    fixture.without_tmdb().await?;
    let _queue = queue::fake();
    let _http = bulk_add_http();

    fixture
        .bulk_add(json!([{"type": "series", "id": "tt2"}]), None, false)
        .run()
        .await?;

    assert_eq!(
        db::table("series").filter(col("aio_item_id").eq("tt2")).count().await?,
        1
    );
    assert_eq!(db::table("episodes").count().await?, 0);
    Ok(())
}

#[laravel::test]
async fn bulk_add_skips_titles_in_the_library_and_foreign_profiles(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    fixture.without_tmdb().await?;
    let _queue = queue::fake();
    let _http = bulk_add_http();
    let stranger: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "stranger")
                .set("email", "stranger@example.test")
                .set("password", "secret"),
            "id",
        )
        .await?;
    let theirs: i64 = db::table("aio_streams_match_profiles")
        .insert_get_id(
            Values::new()
                .set("user_id", stranger)
                .set("name", "Not mine")
                .set("rules", json!({})),
            "id",
        )
        .await?;
    let job = fixture.bulk_add(json!([{"type": "movie", "id": "tt1"}]), Some(theirs), false);

    let first = job.run().await?.expect("the integration");
    release_resolve_locks(&first).await;
    let second = job.run().await?.expect("the integration");

    assert_eq!((second.added, second.skipped), (0, 1));
    let profiles: Vec<Option<i64>> = db::table("channels")
        .filter(col("aio_item_id").eq("tt1"))
        .pluck("aio_match_profile_id")
        .await?;
    assert_eq!(profiles, vec![None]);
    assert_eq!(fixture.bell().await?[1].1, "0 titles added | 1 already in library");
    Ok(())
}

// --- The manual picker ---

#[laravel::test]
async fn a_manual_pick_is_listed_then_stored_in_the_users_order(app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let _http = client::fake().with(
        "https://aiostreams.test/abc/stream/*",
        json!({"streams": [
            {"name": "Movie.720p", "url": "https://example.com/720p.mkv", "description": "720p\nsmall"},
            {"name": "Movie.2160p.HDR10", "url": "https://example.com/2160p.mkv"},
            {"name": "Movie.1080p", "url": "https://example.com/1080p.mkv"},
        ]}),
    );
    let owner = app::models::User::query()
        .filter(col("id").eq(fixture.user_id))
        .first()
        .await?
        .expect("owner");
    let channel_id = fixture
        .movie("tt7654321", |values| values.set("aio_resolution_status", "resolved"))
        .await?;
    let key = |url: &str| stream_key(&json!({"url": url}));

    // The matcher's pick first and checked, in rank order, then the rest
    let picker = format!("/media-server-integrations/aio-movies/{channel_id}/streams");
    app.get(picker.as_str())
        .acting_as(&owner)
        .await
        .assert_ok()
        .assert_json_count(3)
        .assert_json_path("0.key", key("https://example.com/2160p.mkv"))
        .assert_json_path("0.selected", true)
        .assert_json_path("0.details", "")
        .assert_json_path("2.name", "Movie.720p")
        .assert_json_path("2.details", "720p\nsmall")
        .assert_json_path("2.tags", "720p · Audio: untagged");

    // Nothing picked asks for one; the pick (720p, then 2160p) is stored as manual
    let rescan = format!("/media-server-integrations/aio-movies/{channel_id}/rescan");
    app.post(rescan.as_str())
        .acting_as(&owner)
        .json(json!({"mode": "manual", "candidates": []}))
        .await
        .assert_unprocessable();
    app.post(rescan.as_str())
        .acting_as(&owner)
        .json(json!({"mode": "manual", "candidates": [key("https://example.com/720p.mkv"), key("https://example.com/2160p.mkv")]}))
        .await
        .assert_redirect();
    let movie_data: Value = column("channels", channel_id, "movie_data").await?;
    assert_eq!(resolved_url(&movie_data), Some("https://example.com/720p.mkv"));
    assert_eq!(
        movie_data.pointer("/aiostreams/manual_keys"),
        Some(&json!([
            key("https://example.com/720p.mkv"),
            key("https://example.com/2160p.mkv")
        ]))
    );
    assert_eq!(channel_failovers(channel_id).await?.len(), 1);

    // The parked list is used up: a second apply asks for a fresh rescan
    app.post(rescan.as_str())
        .acting_as(&owner)
        .json(json!({"mode": "manual", "candidates": [key("https://example.com/1080p.mkv")]}))
        .await
        .assert_redirect();
    let movie_data: Value = column("channels", channel_id, "movie_data").await?;
    assert_eq!(resolved_url(&movie_data), Some("https://example.com/720p.mkv"));

    // The episodes' picker reads its series' integration
    let series_id = fixture.series().await?;
    let episode_id = fixture.episode(series_id, "tt7654321:1:1", |values| values).await?;
    app.get(format!("/episodes/{episode_id}/streams"))
        .acting_as(&owner)
        .await
        .assert_ok()
        .assert_json_count(3);
    app.post(format!("/episodes/{episode_id}/rescan"))
        .acting_as(&owner)
        .json(json!({"mode": "manual", "candidates": [key("https://example.com/1080p.mkv")]}))
        .await
        .assert_redirect();
    let info: Value = column("episodes", episode_id, "info").await?;
    assert_eq!(resolved_url(&info), Some("https://example.com/1080p.mkv"));
    Ok(())
}
