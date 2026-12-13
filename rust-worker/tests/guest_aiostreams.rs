//! The playlist viewer's AIOStreams (`GuestAioStreams`): the playlist's AIOStreams server's
//! catalogs, search and details, for the logins allowed AIOStreams.

use app::support::php_cache;
use laravel::db::{self, Values};
use laravel::http::client;
use laravel::testing::prelude::*;
use serde_json::json;

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

#[laravel::test]
async fn a_playlist_auth_browses_the_playlists_aiostreams_catalogs(app: Application) -> laravel::Result<()> {
    let _http = client::fake()
        .with(
            "https://aiostreams.test/abc/catalog/movie/top.json",
            json!({"metas": [{"id": "tt1", "type": "movie", "name": "Heat"}]}),
        )
        .with(
            "https://aiostreams.test/abc/meta/movie/tt1.json*",
            json!({"meta": {"id": "tt1", "name": "Heat", "releaseInfo": "1995"}}),
        )
        .with("*", client::response().status(404));
    let owner = insert(
        "users",
        Values::new()
            .set("name", "Owner")
            .set("email", "owner@example.com")
            .set("password", "unused")
            .set("created_at", laravel::now())
            .set("updated_at", laravel::now()),
    )
    .await?;
    let aio = insert(
        "media_server_integrations",
        Values::new()
            .set("name", "Addon")
            .set("type", "aiostreams")
            .set("user_id", owner)
            .set("enabled", true)
            .set("manifest_url", "https://aiostreams.test/abc/manifest.json")
            .set("aiostreams_tmdb_enrich", false)
            .set("aiostreams_enable_all_catalogs", true)
            .set(
                "aiostreams_catalogs",
                json!([{"id": "top", "type": "movie", "name": "Top Movies", "searchable": true}]),
            ),
    )
    .await?;
    php_cache::forget_many(&[
        format!("aiostreams_row_{aio}_top_movie"),
        format!("aiostreams:browse-meta:{aio}:movie:tt1"),
    ])
    .await;
    let uuid = laravel::str::uuid().to_string();
    let playlist = insert(
        "playlists",
        Values::new()
            .set("name", "Family")
            .set("uuid", uuid.clone())
            .set("user_id", owner)
            .set("sync_interval", "0 0 * * *")
            .set("aiostreams_integration_id", aio),
    )
    .await?;
    for (username, allowed) in [("viewer", true), ("other", false)] {
        let auth = insert(
            "playlist_auths",
            Values::new()
                .set("name", username)
                .set("username", username)
                .set("password", "secret")
                .set("enabled", true)
                .set("aiostreams_enabled", allowed)
                .set("user_id", owner),
        )
        .await?;
        db::table("authenticatables")
            .insert(
                Values::new()
                    .set("playlist_auth_id", auth)
                    .set("authenticatable_type", "playlist")
                    .set("authenticatable_id", playlist),
            )
            .await?;
    }
    let base = format!("/playlist/v/{uuid}");

    app.get(format!("{base}/aiostreams"))
        .await
        .assert_redirect_to(format!("{base}/live"));

    let other = app
        .post(format!("{base}/login"))
        .form([("username", "other"), ("password", "secret")])
        .await;
    app.get(format!("{base}/aiostreams"))
        .with_cookies_from(&other)
        .await
        .assert_forbidden();

    let viewer = app
        .post(format!("{base}/login"))
        .form([("username", "viewer"), ("password", "secret")])
        .await;
    app.get(format!("{base}/aiostreams"))
        .with_cookies_from(&viewer)
        .await
        .assert_ok()
        .assert_inertia()
        .component("guest/AioStreams")
        .has_count("catalogs", 1)
        .equals("catalogs.0.id", "top");
    app.get(format!("{base}/aiostreams/catalog?type=movie&id=top"))
        .with_cookies_from(&viewer)
        .await
        .assert_ok()
        .assert_json_path("items.0.name", "Heat");
    app.get(format!("{base}/aiostreams/detail?type=movie&id=tt1"))
        .with_cookies_from(&viewer)
        .await
        .assert_ok()
        .assert_json_path("meta.name", "Heat");
    // Only the server's own catalogs are fetched
    app.get(format!("{base}/aiostreams/catalog?type=movie&id=elsewhere"))
        .with_cookies_from(&viewer)
        .await
        .assert_not_found();
    Ok(())
}
