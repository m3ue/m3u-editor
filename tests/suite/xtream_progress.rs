//! The Xtream API's viewer actions: whose items `update_progress` takes and what it answers with
//! (GHSA-cm82-9h7p-m778), and that recently watched and favorites only read the login's own
//! playlist.

use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use serde_json::{Value, json};

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

/// A user's playlist with one movie and one episode, and a playlist login for it.
struct Provider {
    login: String,
    owner: i64,
    playlist: i64,
    movie: i64,
    series: i64,
    season: i64,
    episode: i64,
}

impl Provider {
    async fn new(name: &str) -> laravel::Result<Self> {
        let owner = insert(
            "users",
            Values::new()
                .set("name", name)
                .set("email", format!("{name}@example.com"))
                .set("password", "unused"),
        )
        .await?;
        let playlist = insert(
            "playlists",
            Values::new()
                .set("name", name)
                .set("uuid", laravel::str::uuid())
                .set("user_id", owner),
        )
        .await?;
        let item = || {
            Values::new()
                .set("user_id", owner)
                .set("playlist_id", playlist)
                .set("import_batch_no", "batch")
        };
        let stream = "http://provider.test/provider-user/provider-pass/1.mkv";
        let movie = insert(
            "channels",
            item()
                .set("title", "Movie")
                .set("name", "Movie")
                .set("is_vod", true)
                .set("tmdb_id", "550")
                .set("url", stream),
        )
        .await?;
        let series = insert(
            "series",
            item()
                .set("name", "Show")
                .set("tmdb_id", "1396")
                .set("imdb_id", "tt0903747"),
        )
        .await?;
        let season = insert(
            "seasons",
            item()
                .set("name", "Season 1")
                .set("season_number", 1)
                .set("series_id", series),
        )
        .await?;
        let episode = insert(
            "episodes",
            item()
                .set("title", "Pilot")
                .set("episode_num", 1)
                .set("season", 1)
                .set("series_id", series)
                .set("season_id", season)
                .set("url", stream),
        )
        .await?;
        let auth = insert(
            "playlist_auths",
            Values::new()
                .set("name", name)
                .set("username", format!("{name}-tv"))
                .set("password", "secret")
                .set("enabled", true)
                .set("user_id", owner),
        )
        .await?;
        insert(
            "authenticatables",
            Values::new()
                .set("playlist_auth_id", auth)
                .set("authenticatable_type", "playlist")
                .set("authenticatable_id", playlist),
        )
        .await?;
        Ok(Self {
            login: format!("/player_api.php?username={name}-tv&password=secret"),
            owner,
            playlist,
            movie,
            series,
            season,
            episode,
        })
    }

    fn action(&self, action: &str) -> String {
        format!("{}&action={action}", self.login)
    }

    fn save(&self, content_type: &str, id: i64) -> String {
        let action = self.action("update_progress");
        format!("{action}&content_type={content_type}&stream_id={id}&position_seconds=60&duration_seconds=600")
    }

    /// The login's viewer, made on its first request.
    async fn viewer(&self, app: &Application) -> laravel::Result<i64> {
        app.get(self.action("get_viewers")).await.assert_ok();
        db::table("playlist_viewers")
            .filter(col("viewerable_type").eq("playlist") & col("viewerable_id").eq(self.playlist))
            .value("id")
            .await?
            .or_abort(404)
    }
}

impl Provider {
    /// Another episode of its series' season.
    async fn add_episode(&self, number: i32, title: &str) -> laravel::Result<i64> {
        insert(
            "episodes",
            Values::new()
                .set("user_id", self.owner)
                .set("playlist_id", self.playlist)
                .set("import_batch_no", "batch")
                .set("title", title)
                .set("episode_num", number)
                .set("season", 1)
                .set("series_id", self.series)
                .set("season_id", self.season)
                .set(
                    "url",
                    format!("http://provider.test/provider-user/provider-pass/{number}.mkv"),
                ),
        )
        .await
    }
}

/// A finished progress row, whatever it names.
async fn watched(viewer: i64, content_type: &str, stream_id: i64) -> laravel::Result<i64> {
    insert(
        "viewer_watch_progress",
        Values::new()
            .set("playlist_viewer_id", viewer)
            .set("content_type", content_type)
            .set("stream_id", stream_id)
            .set("position_seconds", 600)
            .set("duration_seconds", 600)
            .set("completed", true)
            .set("last_watched_at", laravel::now())
            .set("created_at", laravel::now())
            .set("updated_at", laravel::now()),
    )
    .await
}

async fn update(table: &str, id: i64, values: Values) -> laravel::Result<()> {
    db::table(table).filter(col("id").eq(id)).update(values).await?;
    Ok(())
}

#[laravel::test]
async fn saved_progress_never_carries_the_item_or_its_provider_login(app: Application) -> laravel::Result<()> {
    let alice = Provider::new("alice").await?;

    for (content_type, id) in [("vod", alice.movie), ("episode", alice.episode)] {
        let response = app.get(alice.save(content_type, id)).await;
        response.assert_ok().assert_json_path("stream_id", id);
        let body = response.json();
        assert!(body.get("channel").is_none() && body.get("episode").is_none(), "{body}");
        assert!(!body.to_string().contains("provider-pass"), "{body}");
    }
    // The movie's TMDB id is still kept, so its row can be relinked
    let tmdb_id: Option<i64> = db::table("viewer_watch_progress")
        .filter(col("content_type").eq("vod"))
        .value::<Option<i64>>("tmdb_id")
        .await?
        .flatten();
    assert_eq!(tmdb_id, Some(550));
    Ok(())
}

#[laravel::test]
async fn progress_is_saved_only_for_the_logins_own_playlist(app: Application) -> laravel::Result<()> {
    let alice = Provider::new("alice").await?;
    let bob = Provider::new("bob").await?;

    for (content_type, id) in [("vod", alice.movie), ("live", alice.movie), ("episode", alice.episode)] {
        let response = app.get(bob.save(content_type, id)).await;
        response.assert_status(404);
        assert_eq!(response.json(), json!({"error": "Item not found"}));
    }
    assert!(!db::table("viewer_watch_progress").exists().await?);

    // An item a sync replaced still saves: its row is relinked to the new one
    app.get(bob.save("vod", 999_999)).await.assert_ok();
    Ok(())
}

/// A row can name any id, so what it shows is looked up in the login's own playlist.
#[laravel::test]
async fn recently_watched_never_shows_another_users_item(app: Application) -> laravel::Result<()> {
    let alice = Provider::new("alice").await?;
    let bob = Provider::new("bob").await?;
    let viewer = bob.viewer(&app).await?;
    let movie = watched(viewer, "vod", alice.movie).await?;
    let episode = watched(viewer, "episode", alice.episode).await?;
    // An episode after it, which its series' "up next" would offer
    update(
        "viewer_watch_progress",
        episode,
        Values::new().set("series_id", alice.series),
    )
    .await?;
    alice.add_episode(2, "Second").await?;

    for query in ["", "&include_up_next=1", "&type=vod", "&type=episode&include_up_next=1"] {
        let response = app.get(bob.action("get_recently_watched") + query).await;
        assert_eq!(response.assert_ok().json(), json!([]), "{query}");
    }

    // A watched live channel stays listed, without the other user's name for it
    let live = watched(viewer, "live", alice.movie).await?;
    let listed = app.get(bob.action("get_recently_watched")).await.json();
    assert_eq!(listed.as_array().map(Vec::len), Some(1));
    assert_eq!((&listed[0]["id"], &listed[0]["title"]), (&json!(live), &json!(null)));

    // Nor is a row relinked to an item of theirs, though the ids match
    for (row, tmdb_id) in [(movie, 550), (episode, 62085)] {
        update("viewer_watch_progress", row, Values::new().set("tmdb_id", tmdb_id)).await?;
    }
    update("channels", bob.movie, Values::new().set("tmdb_id", "551")).await?;
    update("episodes", alice.episode, Values::new().set("tmdb_id", 62085)).await?;
    app.get(bob.action("get_recently_watched&type=vod")).await.assert_ok();
    app.get(bob.action("get_recently_watched&type=episode"))
        .await
        .assert_ok();
    let streams: Vec<Option<i64>> = db::table("viewer_watch_progress")
        .filter(col("id").is_in([movie, episode]))
        .order_by(col("id").asc())
        .pluck("stream_id")
        .await?;
    assert_eq!(streams, [Some(alice.movie), Some(alice.episode)]);
    Ok(())
}

#[laravel::test]
async fn recently_watched_lists_the_playlists_items_and_what_is_up_next(app: Application) -> laravel::Result<()> {
    let alice = Provider::new("alice").await?;
    let second = alice.add_episode(2, "Second").await?;
    update(
        "channels",
        alice.movie,
        Values::new()
            .set("logo", "http://art.test/movie.jpg")
            .set("year", "1999")
            .set(
                "info",
                json!({"plot": "Neo.", "genre": "Action", "duration": "02:16:00"}),
            ),
    )
    .await?;

    app.get(alice.save("vod", alice.movie)).await.assert_ok();
    let finished = format!(
        "{}&series_id={}&season_number=1&episode_number=1&completed=1",
        alice.save("episode", alice.episode),
        alice.series
    );
    app.get(finished).await.assert_ok();

    let listed = app
        .get(alice.action("get_recently_watched&include_up_next=1"))
        .await
        .assert_ok()
        .json();
    let find = |kind: &str, id: i64| {
        listed
            .as_array()
            .and_then(|rows| {
                rows.iter()
                    .find(|row| row["content_type"] == kind && row["stream_id"] == json!(id))
            })
            .cloned()
            .unwrap_or_default()
    };
    assert_eq!(listed.as_array().map(Vec::len), Some(3), "{listed}");
    let movie = find("vod", alice.movie);
    assert_eq!(movie["title"], "Movie");
    assert_eq!(movie["thumbnail_url"], "http://art.test/movie.jpg");
    assert_eq!((&movie["plot"], &movie["genre"]), (&json!("Neo."), &json!("Action")));
    assert_eq!((&movie["year"], &movie["runtime"]), (&json!(1999), &json!("02:16:00")));
    assert_eq!(
        (&movie["position_seconds"], &movie["completed"]),
        (&json!(60), &json!(false))
    );
    let episode = find("episode", alice.episode);
    assert_eq!(
        (&episode["title"], &episode["episode_title"]),
        (&json!("Show"), &json!("Pilot"))
    );
    assert_eq!(episode["completed"], true);
    let next = find("episode", second);
    assert_eq!(
        (&next["title"], &next["episode_title"]),
        (&json!("Show"), &json!("Second"))
    );
    assert_eq!((&next["up_next"], &next["episode_number"]), (&json!(true), &json!(2)));
    assert!(!listed.to_string().contains("provider-pass"), "{listed}");

    // Started, it's an entry of its own
    app.get(alice.save("episode", second)).await.assert_ok();
    let listed = app
        .get(alice.action("get_recently_watched&include_up_next=1"))
        .await
        .json();
    assert_eq!(listed.as_array().map(Vec::len), Some(3), "{listed}");
    assert!(!listed.to_string().contains("up_next"), "{listed}");
    Ok(())
}

/// A sync that replaces a movie gives it a new id. Its row follows to the same movie in the
/// login's playlist, never to another playlist's copy, which the login can't play.
#[laravel::test]
async fn a_replaced_item_is_relinked_within_the_logins_playlist(app: Application) -> laravel::Result<()> {
    let alice = Provider::new("alice").await?;
    let other = insert(
        "playlists",
        Values::new()
            .set("name", "Other")
            .set("uuid", laravel::str::uuid())
            .set("user_id", alice.owner),
    )
    .await?;
    app.get(alice.save("vod", alice.movie)).await.assert_ok();
    let stream = async || {
        db::table("viewer_watch_progress")
            .value::<Option<i64>>("stream_id")
            .await
            .map(Option::flatten)
    };

    // The movie, moved to the other playlist
    update("channels", alice.movie, Values::new().set("playlist_id", other)).await?;
    let listed = app.get(alice.action("get_recently_watched")).await.json();
    assert_eq!(listed, json!([]));
    assert_eq!(stream().await?, Some(alice.movie));

    let replacement = insert(
        "channels",
        Values::new()
            .set("user_id", alice.owner)
            .set("playlist_id", alice.playlist)
            .set("title", "Movie again")
            .set("is_vod", true)
            .set("tmdb_id", "550"),
    )
    .await?;
    let listed = app.get(alice.action("get_recently_watched")).await.json();
    assert_eq!(listed[0]["title"], "Movie again");
    assert_eq!(stream().await?, Some(replacement));
    Ok(())
}

/// A favorite keeps its title's ids from the playlist, never from another user's library.
#[laravel::test]
async fn favorites_take_their_ids_from_the_logins_own_playlist(app: Application) -> laravel::Result<()> {
    let alice = Provider::new("alice").await?;
    let bob = Provider::new("bob").await?;
    let toggle = |provider: &Provider, kind: &str, id: i64, on: bool| {
        provider.action(&format!(
            "toggle_favorite&content_type={kind}&stream_id={id}&favorited={}&tmdb_id=1&imdb_id=tt1",
            u8::from(on)
        ))
    };
    for (kind, id) in [("vod", alice.movie), ("series", alice.series), ("live", alice.movie)] {
        app.get(toggle(&alice, kind, id, true))
            .await
            .assert_ok()
            .assert_json_path("favorited", true);
        app.get(toggle(&bob, kind, id, true)).await.assert_ok();
    }

    // The client's own ids are never taken for them
    let favorite = async |provider: &Provider, kind: &str| {
        let listed = app
            .get(provider.action(&format!("get_favorites&content_type={kind}")))
            .await
            .json();
        assert_eq!(listed.as_array().map(Vec::len), Some(1), "{listed}");
        (listed[0]["tmdb_id"].clone(), listed[0]["imdb_id"].clone())
    };
    assert_eq!(favorite(&alice, "vod").await, (json!("550"), json!(null)));
    assert_eq!(favorite(&alice, "series").await, (json!("1396"), json!("tt0903747")));
    assert_eq!(favorite(&alice, "live").await, (json!(null), json!(null)));
    for kind in ["vod", "series", "live"] {
        assert_eq!(favorite(&bob, kind).await, (json!(null), json!(null)), "{kind}");
    }

    // A sync adds to them the same way
    let synced = app
        .post(bob.action("sync_favorites"))
        .json(json!({"favorites": [
            {"content_type": "vod", "stream_id": bob.movie, "tmdb_id": "1"},
            {"content_type": "series", "stream_id": alice.series},
            {"content_type": "aiostreams", "aio_item_id": "tt0133093", "title": "The Matrix"},
            {"content_type": "podcast", "stream_id": 1},
        ]}))
        .await
        .assert_ok()
        .json();
    assert_eq!(synced.as_array().map(Vec::len), Some(5), "{synced}");
    let ids = |kind: &str, key: &str, value: Value| {
        synced
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["content_type"] == kind && row[key] == value))
            .map(|row| (row["tmdb_id"].clone(), row["imdb_id"].clone()))
    };
    assert_eq!(
        ids("vod", "stream_id", json!(bob.movie)),
        Some((json!("550"), json!(null)))
    );
    assert_eq!(
        ids("series", "stream_id", json!(alice.series)),
        Some((json!(null), json!(null)))
    );
    assert_eq!(
        ids("aiostreams", "aio_item_id", json!("tt0133093")),
        Some((json!(null), json!("tt0133093")))
    );

    app.get(toggle(&alice, "vod", alice.movie, false))
        .await
        .assert_json_path("favorited", false);
    let left = app.get(alice.action("get_favorites")).await.json();
    assert_eq!(left.as_array().map(Vec::len), Some(2), "{left}");
    Ok(())
}
