//! The playlist viewer's Actor Filmography (`GuestActorFilmography`): the actor's credits the
//! playlist's VOD and Series pages show, each opening its page there, and the cast on those
//! pages linking to it.

use laravel::db::{self, Values};
use laravel::http::client;
use laravel::testing::prelude::*;
use serde_json::json;

#[laravel::test]
async fn a_guest_sees_the_credits_its_playlist_has(app: Application) -> laravel::Result<()> {
    let _http = client::fake()
        .with(
            "*/person/31/combined_credits*",
            json!({"cast": [
                {"id": 13, "media_type": "movie", "title": "Forrest Gump", "release_date": "1994-07-06"},
                {"id": 1400, "media_type": "tv", "name": "Band of Brothers", "first_air_date": "2001-09-09"},
                {"id": 99, "media_type": "movie", "title": "Elsewhere"},
            ]}),
        )
        .with("*/person/31*", json!({"name": "Tom Hanks", "biography": "An actor."}));
    db::table("settings")
        .insert(
            Values::new()
                .set("group", "general")
                .set("name", "tmdb_api_key")
                .set("payload", db::raw!("'\"key\"'::json")),
        )
        .await?;
    let owner: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "Owner")
                .set("email", "owner@example.com")
                .set("password", "unused")
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    let uuid = laravel::str::uuid().to_string();
    let mut playlists = Vec::new();
    for (name, playlist_uuid) in [("Family", uuid.clone()), ("Other", laravel::str::uuid().to_string())] {
        let id: i64 = db::table("playlists")
            .insert_get_id(
                Values::new()
                    .set("name", name)
                    .set("uuid", playlist_uuid)
                    .set("user_id", owner)
                    .set("sync_interval", "0 0 * * *"),
                "id",
            )
            .await?;
        playlists.push(id);
    }
    let auth: i64 = db::table("playlist_auths")
        .insert_get_id(
            Values::new()
                .set("name", "viewer")
                .set("username", "viewer")
                .set("password", "secret")
                .set("enabled", true)
                .set("user_id", owner),
            "id",
        )
        .await?;
    db::table("authenticatables")
        .insert(
            Values::new()
                .set("playlist_auth_id", auth)
                .set("authenticatable_type", "playlist")
                .set("authenticatable_id", playlists[0]),
        )
        .await?;
    let series: i64 = db::table("series")
        .insert_get_id(
            Values::new()
                .set("name", "Band of Brothers")
                .set("tmdb_id", "1400")
                .set("enabled", true)
                .set("user_id", owner)
                .set("playlist_id", playlists[0])
                .set("import_batch_no", "actor")
                .set(
                    "metadata",
                    json!({"cast_list": [{"id": 31, "name": "Tom Hanks", "character": "Captain"}]}),
                ),
            "id",
        )
        .await?;
    let movie: i64 = db::table("channels")
        .insert_get_id(
            Values::new()
                .set("name", "Forrest Gump")
                .set("title", "Forrest Gump")
                .set("tmdb_id", "13")
                .set("is_vod", true)
                .set("enabled", true)
                .set("user_id", owner)
                .set("playlist_id", playlists[0]),
            "id",
        )
        .await?;
    // Another playlist's movie isn't the guest's
    db::table("channels")
        .insert(
            Values::new()
                .set("name", "Elsewhere")
                .set("title", "Elsewhere")
                .set("tmdb_id", "99")
                .set("is_vod", true)
                .set("enabled", true)
                .set("user_id", owner)
                .set("playlist_id", playlists[1]),
        )
        .await?;
    let base = format!("/playlist/v/{uuid}");

    app.get(format!("{base}/actor-filmography?personId=31"))
        .await
        .assert_redirect_to(format!("{base}/live"));

    let signed_in = app
        .post(format!("{base}/login"))
        .form([("username", "viewer"), ("password", "secret")])
        .await;
    let link = format!("{base}/actor-filmography?personId=31&name=Tom+Hanks");
    app.get(format!("{base}/series/{series}"))
        .with_cookies_from(&signed_in)
        .await
        .assert_inertia()
        .equals("media.cast_list.0.url", link.as_str());
    app.get(link)
        .with_cookies_from(&signed_in)
        .await
        .assert_ok()
        .assert_inertia()
        .component("guest/ActorFilmography")
        .equals("title", "Tom Hanks")
        .equals("person.name", "Tom Hanks")
        .has_count("filmography", 2)
        .equals("filmography.0.url", format!("{base}/series/{series}"))
        .equals("filmography.1.url", format!("{base}/vod/{movie}"));
    Ok(())
}
