//! The Xtream API's `update_progress`: whose items it takes, and what it answers with
//! (GHSA-cm82-9h7p-m778).

use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use serde_json::json;

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

/// A user's playlist with one movie and one episode, and a playlist login for it.
struct Provider {
    login: String,
    movie: i64,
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
        let series = insert("series", item().set("name", "Show")).await?;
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
            login: format!("/player_api.php?username={name}-tv&password=secret&action=update_progress"),
            movie,
            episode,
        })
    }

    fn save(&self, content_type: &str, id: i64) -> String {
        let login = &self.login;
        format!("{login}&content_type={content_type}&stream_id={id}&position_seconds=60&duration_seconds=600")
    }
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
