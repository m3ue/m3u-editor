//! Watch history accounts (the editor's `WatchHistoryScrobbler`, `PushWatchHistoryProgress` and
//! `WatchHistorySyncService`): a Playlist Auth viewer's progress pushed to the attached Trakt,
//! SIMKL and MDBList accounts once it has gone quiet, and on-demand imports and exports.

use app::jobs::{PushWatchHistoryProgress, queue_watch_history_pushes};
use app::media::watch_history::{self, Client, SyncStats};
use app::models::{PlaylistAuth, ViewerWatchProgress, WatchHistoryIntegration, WatchHistorySyncState};
use app::support::app_time;
use app::support::settings::GeneralSettings;
use laravel::crypt;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::queue;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

struct Fixture {
    user_id: i64,
    playlist_id: i64,
    auth_id: i64,
    timezone: TimeZone,
}

impl Fixture {
    /// A playlist, a Playlist Auth assigned to it, and no viewer yet.
    async fn new() -> laravel::Result<Self> {
        let user_id: i64 = db::table("users")
            .insert_get_id(
                Values::new()
                    .set("name", "owner")
                    .set("email", laravel::str::uuid().to_string() + "@example.test")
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
        let auth_id: i64 = db::table("playlist_auths")
            .insert_get_id(
                Values::new()
                    .set("name", "Den")
                    .set("username", "whuser")
                    .set("password", "whpass")
                    .set("enabled", true)
                    .set("user_id", user_id),
                "id",
            )
            .await?;
        db::table("authenticatables")
            .insert(
                Values::new()
                    .set("playlist_auth_id", auth_id)
                    .set("authenticatable_type", "playlist")
                    .set("authenticatable_id", playlist_id),
            )
            .await?;
        let timezone = GeneralSettings::load().await?.timezone();
        Ok(Self {
            user_id,
            playlist_id,
            auth_id,
            timezone,
        })
    }

    async fn viewer(&self) -> laravel::Result<i64> {
        db::table("playlist_viewers")
            .insert_get_id(
                Values::new()
                    .set("ulid", laravel::str::ulid().to_string())
                    .set("name", "Den")
                    .set("is_admin", false)
                    .set("playlist_auth_id", self.auth_id)
                    .set("viewerable_type", "playlist")
                    .set("viewerable_id", self.playlist_id),
                "id",
            )
            .await
    }

    /// A signed-in account attached to the auth.
    async fn account(&self, provider: &str) -> laravel::Result<i64> {
        self.account_with(provider, |values| values).await
    }

    async fn account_with(&self, provider: &str, overrides: impl FnOnce(Values) -> Values) -> laravel::Result<i64> {
        let expires_at = Timestamp::from_second(app_time::now(&self.timezone).as_second() + 86_400)?;
        let id: i64 = db::table("watch_history_integrations")
            .insert_get_id(
                overrides(
                    Values::new()
                        .set("user_id", self.user_id)
                        .set("name", provider)
                        .set("provider", provider)
                        .set("enabled", true)
                        .set("push_progress", true)
                        .set("access_token", crypt::encrypt_string("access-1")?)
                        .set("refresh_token", crypt::encrypt_string("refresh-1")?)
                        .set("token_expires_at", app_time::column(expires_at, &TimeZone::UTC)),
                ),
                "id",
            )
            .await?;
        db::table("playlist_auth_watch_history_integration")
            .insert(
                Values::new()
                    .set("playlist_auth_id", self.auth_id)
                    .set("watch_history_integration_id", id),
            )
            .await?;
        Ok(id)
    }

    async fn movie(&self, tmdb_id: Option<&str>, imdb_id: Option<&str>) -> laravel::Result<i64> {
        db::table("channels")
            .insert_get_id(
                Values::new()
                    .set("user_id", self.user_id)
                    .set("playlist_id", self.playlist_id)
                    .set("title", "The Matrix")
                    .set("year", "1999")
                    .set("is_vod", true)
                    .set("enabled", true)
                    .set("tmdb_id", tmdb_id)
                    .set("imdb_id", imdb_id)
                    .set("info", json!({"duration_secs": 8160}))
                    .set("url", "https://provider.example.com/movie/1.mkv"),
                "id",
            )
            .await
    }

    async fn series(&self, tmdb_id: &str, tvdb_id: Option<&str>) -> laravel::Result<i64> {
        db::table("series")
            .insert_get_id(
                Values::new()
                    .set("user_id", self.user_id)
                    .set("playlist_id", self.playlist_id)
                    .set("name", "Breaking Bad")
                    .set("import_batch_no", "batch")
                    .set("enabled", true)
                    .set("tmdb_id", tmdb_id)
                    .set("tvdb_id", tvdb_id),
                "id",
            )
            .await
    }

    async fn episode(&self, series_id: i64, season: i32, number: i32) -> laravel::Result<i64> {
        let season_id: i64 = db::table("seasons")
            .insert_get_id(
                Values::new()
                    .set("name", format!("Season {season}"))
                    .set("import_batch_no", "batch")
                    .set("user_id", self.user_id)
                    .set("playlist_id", self.playlist_id)
                    .set("series_id", series_id),
                "id",
            )
            .await?;
        db::table("episodes")
            .insert_get_id(
                Values::new()
                    .set("user_id", self.user_id)
                    .set("playlist_id", self.playlist_id)
                    .set("series_id", series_id)
                    .set("season_id", season_id)
                    .set("import_batch_no", "batch")
                    .set("enabled", true)
                    .set("season", season)
                    .set("episode_num", number)
                    .set("info", json!({"duration_secs": 2820})),
                "id",
            )
            .await
    }

    /// A progress row, last saved `quiet_for` seconds ago.
    async fn progress(
        &self,
        viewer_id: i64,
        content_type: &str,
        stream_id: i64,
        quiet_for: i64,
        overrides: impl FnOnce(Values) -> Values,
    ) -> laravel::Result<ViewerWatchProgress> {
        let saved = app_time::column(
            Timestamp::from_second(app_time::now(&self.timezone).as_second() - quiet_for)?,
            &TimeZone::UTC,
        );
        let id: i64 = db::table("viewer_watch_progress")
            .insert_get_id(
                overrides(
                    Values::new()
                        .set("playlist_viewer_id", viewer_id)
                        .set("content_type", content_type)
                        .set("stream_id", stream_id)
                        .set("position_seconds", 1800)
                        .set("duration_seconds", 3600)
                        .set("completed", false)
                        .set("last_watched_at", saved)
                        .set("created_at", saved)
                        .set("updated_at", saved),
                ),
                "id",
            )
            .await?;
        progress(id).await
    }

    async fn client(&self, integration_id: i64) -> laravel::Result<Client> {
        let integration = WatchHistoryIntegration::query()
            .filter(WatchHistoryIntegration::id.eq(integration_id))
            .first()
            .await?
            .expect("integration");
        Ok(Client::new(integration, self.timezone.clone()).expect("provider"))
    }

    async fn sync(&self, integration_id: i64, mode: &str) -> laravel::Result<SyncStats> {
        let auth = PlaylistAuth::query()
            .filter(PlaylistAuth::id.eq(self.auth_id))
            .first()
            .await?
            .expect("auth");
        let mut client = self.client(integration_id).await?;
        watch_history::sync(&mut client, &auth, mode)
            .await
            .map_err(|error| laravel::Error::msg(error.to_string()))
    }
}

async fn progress(id: i64) -> laravel::Result<ViewerWatchProgress> {
    Ok(ViewerWatchProgress::query()
        .filter(ViewerWatchProgress::id.eq(id))
        .first()
        .await?
        .expect("progress"))
}

async fn integration(id: i64) -> laravel::Result<WatchHistoryIntegration> {
    Ok(WatchHistoryIntegration::query()
        .filter(WatchHistoryIntegration::id.eq(id))
        .first()
        .await?
        .expect("integration"))
}

async fn sync_states() -> laravel::Result<Vec<WatchHistorySyncState>> {
    WatchHistorySyncState::query()
        .order_by(WatchHistorySyncState::id)
        .get()
        .await
}

fn body(request: &client::Request) -> Value {
    serde_json::from_slice(request.body()).unwrap_or_default()
}

fn push(integration_id: i64, progress_id: i64) -> PushWatchHistoryProgress {
    PushWatchHistoryProgress {
        integration_id,
        progress_id,
    }
}

// --- Queueing ---

#[laravel::test]
async fn queues_one_delayed_push_per_attached_account_the_client_does_not_scrobble_to(
    _app: Application,
) -> laravel::Result<()> {
    let queue = queue::fake().only::<PushWatchHistoryProgress>();
    let fixture = Fixture::new().await?;
    let viewer = fixture.viewer().await?;
    let trakt = fixture.account("trakt").await?;
    let simkl = fixture.account("simkl").await?;
    // Not pushing progress, so never queued
    let _paused = fixture
        .account_with("mdblist", |values| values.set("push_progress", false))
        .await?;
    let movie = fixture.movie(Some("603"), None).await?;
    let row = fixture.progress(viewer, "vod", movie, 0, |values| values).await?;
    let live = fixture.progress(viewer, "live", movie, 0, |values| values).await?;

    queue_watch_history_pushes(&row, Some(fixture.auth_id), &["simkl".to_owned()]).await?;
    // A later save while the push is queued doesn't queue another
    queue_watch_history_pushes(&row, Some(fixture.auth_id), &[]).await?;
    queue_watch_history_pushes(&live, Some(fixture.auth_id), &[]).await?;
    queue_watch_history_pushes(&row, None, &[]).await?;

    let pushed: Vec<(i64, i64)> = queue
        .pushed::<PushWatchHistoryProgress>()
        .iter()
        .map(|pushed| (pushed.job().integration_id, pushed.job().progress_id))
        .collect();
    assert_eq!(pushed, vec![(trakt, row.id), (simkl, row.id)]);
    Ok(())
}

#[test]
fn reads_client_scrobblers_as_a_list_or_comma_separated() {
    assert_eq!(
        watch_history::parse_client_providers(Some(&json!(" Trakt, simkl ,"))),
        vec!["trakt", "simkl"]
    );
    assert_eq!(
        watch_history::parse_client_providers(Some(&json!(["MDBList"]))),
        vec!["mdblist"]
    );
    assert!(watch_history::parse_client_providers(None).is_empty());
}

// --- Pushing ---

#[laravel::test]
async fn waits_for_the_progress_row_to_go_quiet_before_pushing(_app: Application) -> laravel::Result<()> {
    let http = client::fake();
    let fixture = Fixture::new().await?;
    let trakt = fixture.account("trakt").await?;
    let movie = fixture.movie(Some("603"), Some("tt0133093")).await?;
    let row = fixture
        .progress(fixture.viewer().await?, "vod", movie, 10, |values| values)
        .await?;

    let delay = push(trakt, row.id).step().await?;

    assert!(delay.is_some_and(|delay| (50..=51).contains(&delay)), "{delay:?}");
    assert!(http.recorded().is_empty());
    Ok(())
}

#[laravel::test]
async fn sends_a_pause_with_the_position_once_playback_stops_part_way(_app: Application) -> laravel::Result<()> {
    let http = client::fake().with("api.trakt.tv/scrobble/pause", json!({"action": "pause"}));
    let fixture = Fixture::new().await?;
    let trakt = fixture.account("trakt").await?;
    let movie = fixture.movie(Some("603"), Some("tt0133093")).await?;
    let row = fixture
        .progress(fixture.viewer().await?, "vod", movie, 120, |values| values)
        .await?;

    assert_eq!(push(trakt, row.id).step().await?, None);

    http.assert_sent(|request| {
        let body = body(request);
        request.url() == "https://api.trakt.tv/scrobble/pause"
            && body["progress"] == json!(50.0)
            && body["movie"]["ids"] == json!({"tmdb": 603, "imdb": "tt0133093"})
            && body["movie"]["title"] == json!("The Matrix")
            && body["movie"]["year"] == json!(1999)
            && request.header("trakt-api-key").is_some()
            && request.header("Authorization") == Some("Bearer access-1")
    });
    let states = sync_states().await?;
    assert_eq!(states.len(), 1);
    assert!(!states[0].completed);
    assert_eq!(states[0].progress.to_f64(), Some(50.0));
    assert!(integration(trakt).await?.last_pushed_at.is_some());
    Ok(())
}

#[laravel::test]
async fn marks_a_finished_title_watched_once_and_again_after_a_rewatch(_app: Application) -> laravel::Result<()> {
    let http = client::fake()
        .with(
            "api.trakt.tv/scrobble/stop",
            client::response().status(201).json(json!({})),
        )
        .with(
            "api.trakt.tv/scrobble/pause",
            client::response().status(201).json(json!({})),
        );
    let fixture = Fixture::new().await?;
    let trakt = fixture.account("trakt").await?;
    let movie = fixture.movie(Some("603"), None).await?;
    let row = fixture
        .progress(fixture.viewer().await?, "vod", movie, 120, |values| {
            values.set("position_seconds", 3400).set("completed", true)
        })
        .await?;
    let tz = fixture.timezone.clone();
    let mut client = fixture.client(trakt).await?;
    let mut push = async |position: i32, completed: bool| {
        db::table("viewer_watch_progress")
            .filter(col("id").eq(row.id))
            .update(
                Values::new()
                    .set("position_seconds", position)
                    .set("completed", completed),
            )
            .await?;
        let row = progress(row.id).await?;
        watch_history::push(&mut client, &row, &tz)
            .await
            .map_err(|error| laravel::Error::msg(error.to_string()))
    };

    assert_eq!(push(3400, true).await?, "stop");
    assert_eq!(push(3400, true).await?, "unchanged");
    assert_eq!(push(900, false).await?, "pause");
    assert_eq!(push(3500, true).await?, "stop");

    assert_eq!(http.recorded().len(), 3);
    http.assert_sent(|request| request.url().ends_with("/scrobble/stop") && body(request)["progress"] == json!(94.44));
    Ok(())
}

#[laravel::test]
async fn sends_episodes_by_their_show_ids_with_season_and_episode_numbers(_app: Application) -> laravel::Result<()> {
    let http = client::fake().with("api.trakt.tv/scrobble/stop", 201);
    let fixture = Fixture::new().await?;
    let trakt = fixture.account("trakt").await?;
    let series = fixture.series("1396", Some("81189")).await?;
    let episode = fixture.episode(series, 2, 3).await?;
    let row = fixture
        .progress(fixture.viewer().await?, "episode", episode, 120, |values| {
            values.set("series_id", series).set("completed", true)
        })
        .await?;

    push(trakt, row.id).step().await?;

    http.assert_sent(|request| {
        let body = body(request);
        body["show"]["ids"] == json!({"tmdb": 1396, "tvdb": 81189})
            && body["episode"] == json!({"season": 2, "number": 3})
            && body["show"]["title"] == json!("Breaking Bad")
    });
    Ok(())
}

#[laravel::test]
async fn skips_titles_the_library_has_no_external_id_for(_app: Application) -> laravel::Result<()> {
    let http = client::fake();
    let fixture = Fixture::new().await?;
    let trakt = fixture.account("trakt").await?;
    let movie = fixture.movie(None, None).await?;
    let row = fixture
        .progress(fixture.viewer().await?, "vod", movie, 120, |values| {
            values.set("completed", true)
        })
        .await?;
    let mut client = fixture.client(trakt).await?;

    let action = watch_history::push(&mut client, &row, &fixture.timezone).await;

    assert_eq!(action.ok(), Some("unidentified"));
    assert!(http.recorded().is_empty());
    Ok(())
}

/// A progress row can name any id, so another user's title is never sent to the account.
#[laravel::test]
async fn never_sends_another_users_title(_app: Application) -> laravel::Result<()> {
    let http = trakt_history(json!([]), json!([]), json!([]));
    let fixture = Fixture::new().await?;
    let trakt = fixture.account("trakt").await?;
    let viewer = fixture.viewer().await?;
    let movie = fixture.movie(Some("603"), None).await?;
    let series = fixture.series("1396", None).await?;
    let episode = fixture.episode(series, 1, 2).await?;
    let stranger: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "stranger")
                .set("email", "stranger@example.test")
                .set("password", "secret"),
            "id",
        )
        .await?;
    for (table, id) in [("channels", movie), ("episodes", episode)] {
        db::table(table)
            .filter(col("id").eq(id))
            .update(Values::new().set("user_id", stranger))
            .await?;
    }
    let mut client = fixture.client(trakt).await?;
    for (content_type, id) in [("vod", movie), ("episode", episode)] {
        let row = fixture
            .progress(viewer, content_type, id, 120, |values| values.set("completed", true))
            .await?;
        let action = watch_history::push(&mut client, &row, &fixture.timezone).await;
        assert_eq!(action.ok(), Some("unidentified"), "{content_type}");
    }
    http.assert_nothing_sent();

    assert_eq!(fixture.sync(trakt, "export").await?.exported, 0);
    Ok(())
}

#[laravel::test]
async fn retries_after_the_simkl_write_lock(_app: Application) -> laravel::Result<()> {
    let _http = client::fake().with(
        "api.simkl.com/scrobble/*",
        client::response().status(400).json(json!({"error": "RATE_LIMIT"})),
    );
    let fixture = Fixture::new().await?;
    let simkl = fixture.account("simkl").await?;
    let movie = fixture.movie(Some("603"), None).await?;
    let row = fixture
        .progress(fixture.viewer().await?, "vod", movie, 120, |values| {
            values.set("completed", true)
        })
        .await?;

    assert_eq!(push(simkl, row.id).step().await?, Some(21));
    assert!(sync_states().await?.is_empty());
    Ok(())
}

#[laravel::test]
async fn waits_for_the_mdblist_daily_quota_to_reset(_app: Application) -> laravel::Result<()> {
    let reset = app_time::instant().as_second() + 600;
    let _http = client::fake().with(
        "api.mdblist.com/scrobble/*",
        client::response()
            .status(429)
            .header("X-RateLimit-Reset", &reset.to_string())
            .json(json!({"error": "rate limit"})),
    );
    let fixture = Fixture::new().await?;
    let mdblist = fixture.account("mdblist").await?;
    let movie = fixture.movie(Some("603"), None).await?;
    let row = fixture
        .progress(fixture.viewer().await?, "vod", movie, 120, |values| {
            values.set("completed", true)
        })
        .await?;

    let delay = push(mdblist, row.id).step().await?;

    assert!(delay.is_some_and(|delay| (590..=600).contains(&delay)), "{delay:?}");
    Ok(())
}

#[laravel::test]
async fn scrobbles_mdblist_episodes_with_the_season_nested_inside_the_show(_app: Application) -> laravel::Result<()> {
    let http = client::fake().with("api.mdblist.com/scrobble/*", json!({"action": "scrobble"}));
    let fixture = Fixture::new().await?;
    let mdblist = fixture.account("mdblist").await?;
    let viewer = fixture.viewer().await?;
    let movie = fixture.movie(Some("603"), None).await?;
    let series = fixture.series("1396", None).await?;
    let episode = fixture.episode(series, 1, 2).await?;
    let paused = fixture.progress(viewer, "vod", movie, 120, |values| values).await?;
    let finished = fixture
        .progress(viewer, "episode", episode, 120, |values| {
            values.set("series_id", series).set("completed", true)
        })
        .await?;

    push(mdblist, paused.id).step().await?;
    push(mdblist, finished.id).step().await?;

    http.assert_sent(|request| {
        let body = body(request);
        request.url() == "https://api.mdblist.com/scrobble/pause"
            && body["movie"]["ids"] == json!({"tmdb": 603})
            && body["progress"] == json!(50.0)
    });
    http.assert_sent(|request| {
        let body = body(request);
        request.url() == "https://api.mdblist.com/scrobble/stop"
            && body["show"]["ids"] == json!({"tmdb": 1396})
            && body["show"]["season"] == json!({"number": 1, "episode": {"number": 2}})
            && body.get("episode").is_none()
    });
    Ok(())
}

#[laravel::test]
async fn refreshes_an_expired_token_before_pushing(_app: Application) -> laravel::Result<()> {
    let http = client::fake()
        .with(
            "api.trakt.tv/oauth/token",
            json!({"access_token": "fresh-token", "refresh_token": "fresh-refresh", "expires_in": 86400}),
        )
        .with("api.trakt.tv/scrobble/stop", 201);
    let fixture = Fixture::new().await?;
    let expired = app_time::column(
        Timestamp::from_second(app_time::now(&fixture.timezone).as_second() - 60)?,
        &TimeZone::UTC,
    );
    let trakt = fixture
        .account_with("trakt", |values| values.set("token_expires_at", expired))
        .await?;
    let movie = fixture.movie(Some("603"), None).await?;
    let row = fixture
        .progress(fixture.viewer().await?, "vod", movie, 120, |values| {
            values.set("completed", true)
        })
        .await?;

    push(trakt, row.id).step().await?;

    let saved = integration(trakt).await?;
    assert_eq!(
        crypt::decrypt_string(saved.access_token.as_deref().unwrap_or_default())?,
        "fresh-token"
    );
    assert_eq!(
        crypt::decrypt_string(saved.refresh_token.as_deref().unwrap_or_default())?,
        "fresh-refresh"
    );
    http.assert_sent(|request| {
        let body = body(request);
        request.url().ends_with("/oauth/token")
            && body["refresh_token"] == json!("refresh-1")
            && body["grant_type"] == json!("refresh_token")
    });
    http.assert_sent(|request| {
        request.url().ends_with("/scrobble/stop") && request.header("Authorization") == Some("Bearer fresh-token")
    });
    Ok(())
}

#[laravel::test]
async fn signs_the_account_out_when_its_refresh_token_is_rejected(_app: Application) -> laravel::Result<()> {
    let _http = client::fake().with("api.trakt.tv/scrobble/stop", 401).with(
        "api.trakt.tv/oauth/token",
        client::response().status(400).json(json!({"error": "invalid_grant"})),
    );
    let fixture = Fixture::new().await?;
    let trakt = fixture.account("trakt").await?;
    let movie = fixture.movie(Some("603"), None).await?;
    let row = fixture
        .progress(fixture.viewer().await?, "vod", movie, 120, |values| {
            values.set("completed", true)
        })
        .await?;

    assert_eq!(push(trakt, row.id).step().await?, None);

    let saved = integration(trakt).await?;
    assert_eq!(saved.access_token, None);
    assert_eq!(saved.refresh_token, None);
    assert_eq!(
        saved.last_error.as_deref(),
        Some("Trakt rejected the saved sign-in. Reconnect the account.")
    );
    Ok(())
}

// --- Syncing ---

fn trakt_history(watched_movies: Value, watched_shows: Value, playback: Value) -> client::HttpFake {
    client::fake()
        .with("api.trakt.tv/sync/watched/movies", watched_movies)
        .with("api.trakt.tv/sync/watched/shows", watched_shows)
        .with("api.trakt.tv/sync/playback", playback)
        .with(
            "api.trakt.tv/sync/history",
            client::response()
                .status(201)
                .json(json!({"added": {"movies": 1, "episodes": 1}})),
        )
}

#[laravel::test]
async fn imports_watched_titles_and_resume_points_into_a_new_viewer_for_the_auth(
    _app: Application,
) -> laravel::Result<()> {
    let _http = trakt_history(
        json!([
            {"last_watched_at": "2026-10-01T20:00:00.000Z", "movie": {"title": "The Matrix", "ids": {"tmdb": 603}}},
            {"last_watched_at": "2026-10-02T20:00:00.000Z", "movie": {"title": "Not Here", "ids": {"tmdb": 999999}}},
        ]),
        json!([]),
        json!([
            {"progress": 25.0, "paused_at": "2026-10-05T20:00:00.000Z", "type": "episode",
                "episode": {"season": 1, "number": 2}, "show": {"title": "Breaking Bad", "ids": {"tmdb": 1396}}},
        ]),
    );
    let fixture = Fixture::new().await?;
    let trakt = fixture.account("trakt").await?;
    let movie = fixture.movie(Some("603"), None).await?;
    let series = fixture.series("1396", None).await?;
    let episode = fixture.episode(series, 1, 2).await?;

    let stats = fixture.sync(trakt, "import").await?;

    assert_eq!((stats.imported, stats.unmatched, stats.exported), (2, 1, 0));
    let viewers: Vec<i64> = db::table("playlist_viewers")
        .filter(col("playlist_auth_id").eq(fixture.auth_id))
        .pluck("id")
        .await?;
    assert_eq!(viewers.len(), 1);
    let rows = ViewerWatchProgress::query()
        .filter(ViewerWatchProgress::playlist_viewer_id.eq(viewers[0]))
        .order_by(ViewerWatchProgress::id)
        .get()
        .await?;
    let movie_row = rows.iter().find(|row| row.content_type == "vod").expect("movie row");
    let episode_row = rows
        .iter()
        .find(|row| row.content_type == "episode")
        .expect("episode row");
    assert_eq!(movie_row.stream_id, Some(movie));
    assert!(movie_row.completed);
    assert_eq!(movie_row.position_seconds, 8160);
    assert_eq!(movie_row.watch_count, 1);
    assert_eq!(episode_row.stream_id, Some(episode));
    assert!(!episode_row.completed);
    assert_eq!(episode_row.position_seconds, 705);
    assert_eq!(
        (episode_row.season_number, episode_row.episode_number),
        (Some(1), Some(2))
    );
    assert_eq!(episode_row.series_id, Some(series));
    // The account's UTC time kept as the same moment in the app's timezone
    let watched_at: Timestamp = "2026-10-01T20:00:00Z".parse().expect("instant");
    assert_eq!(
        movie_row.last_watched_at,
        app_time::wall_clock(watched_at, &fixture.timezone)
    );
    // Imported rows recorded as already on the account
    assert_eq!(sync_states().await?.len(), 2);
    assert!(integration(trakt).await?.last_synced_at.is_some());
    Ok(())
}

#[laravel::test]
async fn keeps_local_progress_that_is_newer_than_the_accounts(_app: Application) -> laravel::Result<()> {
    let _http = trakt_history(
        json!([{"last_watched_at": "2026-10-01T20:00:00.000Z", "movie": {"ids": {"tmdb": 603}}}]),
        json!([]),
        json!([]),
    );
    let fixture = Fixture::new().await?;
    let trakt = fixture.account("trakt").await?;
    let movie = fixture.movie(Some("603"), None).await?;
    let row = fixture
        .progress(fixture.viewer().await?, "vod", movie, 0, |values| {
            values.set("position_seconds", 100)
        })
        .await?;

    let stats = fixture.sync(trakt, "import").await?;

    assert_eq!(stats.unchanged, 1);
    assert!(!progress(row.id).await?.completed);
    Ok(())
}

#[laravel::test]
async fn replaces_local_movie_and_episode_progress_with_the_accounts(_app: Application) -> laravel::Result<()> {
    let _http = trakt_history(
        json!([{"last_watched_at": "2026-10-01T20:00:00.000Z", "movie": {"ids": {"tmdb": 603}}}]),
        json!([]),
        json!([]),
    );
    let fixture = Fixture::new().await?;
    let trakt = fixture.account("trakt").await?;
    let viewer = fixture.viewer().await?;
    let movie = fixture.movie(Some("603"), None).await?;
    let series = fixture.series("1396", None).await?;
    let episode = fixture.episode(series, 1, 2).await?;
    fixture
        .progress(viewer, "episode", episode, 0, |values| values.set("completed", true))
        .await?;
    let live = fixture.progress(viewer, "live", 12345, 0, |values| values).await?;

    let stats = fixture.sync(trakt, "replace").await?;

    assert_eq!((stats.cleared, stats.imported), (1, 1));
    let mut types: Vec<String> = db::table("viewer_watch_progress").pluck("content_type").await?;
    types.sort();
    assert_eq!(types, vec!["live", "vod"]);
    assert_eq!(progress(live.id).await?.stream_id, Some(12345));
    let _ = movie;
    Ok(())
}

#[laravel::test]
async fn exports_watched_titles_the_account_does_not_have_yet(_app: Application) -> laravel::Result<()> {
    // The account already has the movie
    let http = trakt_history(
        json!([{"last_watched_at": "2026-10-01T20:00:00.000Z", "movie": {"ids": {"tmdb": 603}}}]),
        json!([]),
        json!([]),
    );
    let fixture = Fixture::new().await?;
    let trakt = fixture.account("trakt").await?;
    let viewer = fixture.viewer().await?;
    let movie = fixture.movie(Some("603"), None).await?;
    let series = fixture.series("1396", None).await?;
    let episode = fixture.episode(series, 1, 2).await?;
    let watched = |values: Values| {
        values
            .set("completed", true)
            .set("last_watched_at", "2026-10-03 21:00:00")
    };
    fixture.progress(viewer, "vod", movie, 0, watched).await?;
    fixture.progress(viewer, "episode", episode, 0, watched).await?;

    let stats = fixture.sync(trakt, "export").await?;

    assert_eq!(stats.exported, 2);
    let watched_at = app_time::from_wall_clock("2026-10-03T21:00:00Z".parse().expect("instant"), &fixture.timezone);
    let zulu = watched_at
        .to_zoned_datetime(TimeZone::UTC)
        .strftime("%Y-%m-%dT%H:%M:%SZ")
        .to_string();
    http.assert_sent(|request| {
        request.url() == "https://api.trakt.tv/sync/history"
            && body(request)
                == json!({
                    "movies": [],
                    "shows": [{
                        "ids": {"tmdb": 1396},
                        "seasons": [{"number": 1, "episodes": [{"number": 2, "watched_at": zulu}]}],
                    }],
                })
    });
    // The episode now recorded as on the account
    assert_eq!(sync_states().await?.len(), 1);
    Ok(())
}

#[laravel::test]
async fn reads_simkl_watched_shows_and_movies_from_all_items(_app: Application) -> laravel::Result<()> {
    let http = client::fake()
        .with(
            "api.simkl.com/sync/all-items*",
            json!({
                "movies": [
                    {"status": "completed", "last_watched_at": "2026-09-01T10:00:00Z", "movie": {"title": "The Matrix", "ids": {"simkl": 1, "tmdb": "603"}}},
                    {"status": "plantowatch", "movie": {"ids": {"tmdb": "604"}}},
                ],
                "shows": [
                    {"show": {"title": "Breaking Bad", "ids": {"tmdb": "1396"}}, "seasons": [
                        {"number": 1, "episodes": [{"number": 2, "watched_at": "2026-09-02T10:00:00Z"}]},
                    ]},
                ],
            }),
        )
        .with("api.simkl.com/sync/playback*", json!([]));
    let fixture = Fixture::new().await?;
    let simkl = fixture.account("simkl").await?;
    fixture.movie(Some("603"), None).await?;
    let series = fixture.series("1396", None).await?;
    fixture.episode(series, 1, 2).await?;

    let stats = fixture.sync(simkl, "import").await?;

    assert_eq!(stats.imported, 2);
    http.assert_sent(|request| {
        let url = request.url();
        url.contains("/sync/all-items")
            && url.contains("client_id=")
            && url.contains("app-name=m3u-editor")
            && url.contains("episode_watched_at=yes")
    });
    Ok(())
}

#[laravel::test]
async fn imports_mdblist_history_across_pages_plus_resume_points(_app: Application) -> laravel::Result<()> {
    let _http = client::fake()
        .with(
            "api.mdblist.com/sync/watched?limit=1000&offset=0",
            json!({
                "movies": [{"last_watched_at": "2026-10-01T20:00:00.000Z", "movie": {"title": "The Matrix", "ids": {"tmdb": 603, "mdblist": "a0"}}}],
                "shows": [{"show": {"title": "Breaking Bad", "ids": {"tmdb": 1396}}, "watched_episodes": 1}],
                "seasons": [],
                "episodes": [],
                "pagination": {"offset": 0, "limit": 1000, "has_more": true},
            }),
        )
        .with(
            "api.mdblist.com/sync/watched?limit=1000&offset=1000",
            json!({
                "movies": [],
                "shows": [],
                "seasons": [],
                "episodes": [{"last_watched_at": "2026-10-02T21:00:00.000Z", "episode": {
                    "season": 1, "number": 2, "ids": {"tmdb": 62086},
                    "show": {"title": "Breaking Bad", "ids": {"tmdb": 1396, "imdb": "tt0903747"}},
                }}],
                "pagination": {"offset": 1000, "limit": 1000, "has_more": false},
            }),
        )
        .with("api.mdblist.com/sync/playback", json!([]));
    let fixture = Fixture::new().await?;
    let mdblist = fixture.account("mdblist").await?;
    fixture.movie(Some("603"), None).await?;
    let series = fixture.series("1396", None).await?;
    fixture.episode(series, 1, 2).await?;

    let stats = fixture.sync(mdblist, "import").await?;

    assert_eq!((stats.imported, stats.unmatched), (2, 0));
    let mut completed: Vec<String> = db::table("viewer_watch_progress")
        .filter(col("completed").eq(true))
        .pluck("content_type")
        .await?;
    completed.sort();
    assert_eq!(completed, vec!["episode", "vod"]);
    Ok(())
}

#[laravel::test]
async fn exports_mdblist_watched_titles_to_sync_watched(_app: Application) -> laravel::Result<()> {
    let http = client::fake()
        .with(
            "api.mdblist.com/sync/watched?*",
            json!({"movies": [], "shows": [], "seasons": [], "episodes": [], "pagination": {"has_more": false}}),
        )
        .with("api.mdblist.com/sync/playback", json!([]))
        .with(
            "api.mdblist.com/sync/watched",
            json!({"updated": {"movies": 1, "shows": 0, "seasons": 0, "episodes": 0}}),
        );
    let fixture = Fixture::new().await?;
    let mdblist = fixture.account("mdblist").await?;
    let movie = fixture.movie(Some("603"), None).await?;
    fixture
        .progress(fixture.viewer().await?, "vod", movie, 0, |values| {
            values.set("completed", true)
        })
        .await?;

    let stats = fixture.sync(mdblist, "export").await?;

    assert_eq!(stats.exported, 1);
    http.assert_sent(|request| {
        request.method() == "POST"
            && request.url() == "https://api.mdblist.com/sync/watched"
            && body(request)["movies"][0]["ids"] == json!({"tmdb": 603})
    });
    Ok(())
}

// The summary is translated, which needs the application
#[tokio::test]
async fn summarizes_what_a_sync_changed() {
    let application = app::configure().replace_env(laravel::config::Env::default()).create();
    application
        .scope(async || {
            let stats = SyncStats {
                imported: 2,
                unmatched: 1,
                exported: 3,
                ..SyncStats::default()
            };
            assert_eq!(
                app::jobs::watch_history_summary(&stats, "Trakt"),
                "2 added, 3 sent to Trakt, 1 not found in the library."
            );
            assert_eq!(
                app::jobs::watch_history_summary(&SyncStats::default(), "Trakt"),
                "Nothing to change."
            );
        })
        .await;
}
