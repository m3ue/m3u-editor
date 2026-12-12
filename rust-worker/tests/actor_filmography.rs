//! Actor Filmography: an actor's TMDB details and credits, found by name, and the credits a
//! playlist has, each linking to its page.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use serde_json::json;

async fn user(email: &str) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", false)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

#[laravel::test]
async fn an_actor_s_credits_are_listed_and_scoped_to_a_playlist(app: Application) -> laravel::Result<()> {
    let _http = client::fake()
        .with("*/search/person*", json!({"results": [{"id": 31}]}))
        .with(
            "*/person/31/combined_credits*",
            json!({"cast": [
                {"id": 13, "media_type": "movie", "title": "Forrest Gump", "release_date": "1994-07-06", "character": "Forrest"},
                {"id": 1400, "media_type": "tv", "name": "Band of Brothers", "first_air_date": "2001-09-09", "poster_path": "/band.jpg"},
            ]}),
        )
        .with("*/person/31*", json!({"name": "Tom Hanks", "biography": "An actor.", "profile_path": "/tom.jpg"}));
    let bob = user("bob@example.com").await?;
    let eve = user("eve@example.com").await?;
    db::table("settings")
        .insert(
            Values::new()
                .set("group", "general")
                .set("name", "tmdb_api_key")
                .set("payload", db::raw!("'\"key\"'::json")),
        )
        .await?;
    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", bob.id),
            "id",
        )
        .await?;
    let series: i64 = db::table("series")
        .insert_get_id(
            Values::new()
                .set("name", "Band of Brothers")
                .set("tmdb_id", "1400")
                .set("user_id", bob.id)
                .set("playlist_id", playlist)
                .set("import_batch_no", "actor"),
            "id",
        )
        .await?;

    app.get("/actor-filmography?name=Tom%20Hanks")
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_inertia()
        .component("actor-filmography/Index")
        .equals("title", "Tom Hanks")
        .equals("person.name", "Tom Hanks")
        .equals("person.photo", "https://image.tmdb.org/t/p/w185/tom.jpg")
        .has_count("filmography", 2)
        .equals("filmography.0.title", "Band of Brothers")
        .equals("filmography.0.url", serde_json::Value::Null);

    // Scoped to the playlist, only what it has, opening its page
    app.get(format!("/actor-filmography?personId=31&playlistId={playlist}"))
        .acting_as(&bob)
        .await
        .assert_inertia()
        .has_count("filmography", 1)
        .equals("filmography.0.url", format!("/series/{series}/edit"));
    // Not another user's playlist
    app.get(format!("/actor-filmography?personId=31&playlistId={playlist}"))
        .acting_as(&eve)
        .await
        .assert_inertia()
        .has_count("filmography", 2);
    Ok(())
}
