//! The HDHomeRun page (`GET /{uuid}/hdhr`, `resources/views/hdhr.html`): how to add the tuner to
//! Plex, with the playlist's name and URLs escaped as Blade's `{{ }}` escaped them.

use laravel::db::{self, Values};
use laravel::testing::prelude::*;
use serde_json::json;

#[laravel::test]
async fn the_page_names_the_playlist_and_its_tuner_and_guide_urls(app: Application) -> laravel::Result<()> {
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "Owner")
                .set("email", "owner@example.com")
                .set("password", "unused")
                .set("permissions", json!([]))
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    let uuid = laravel::str::uuid().to_string();
    db::table("playlists")
        .insert(
            Values::new()
                .set("name", "News & <Sports>")
                .set("uuid", uuid.clone())
                .set("user_id", user_id)
                .set("url", "https://example.com/list.m3u"),
        )
        .await?;

    let response = app.get(format!("/{uuid}/hdhr")).await;
    response
        .assert_ok()
        .assert_header("content-type", "text/html; charset=utf-8");
    let body = response.text();
    assert!(body.contains(r#"<h1>How to Add "News &amp; &lt;Sports&gt;" HDHomeRun Tuner to Plex</h1>"#));
    assert!(
        body.contains(&format!("<strong>http://localhost/{uuid}/hdhr</strong>")),
        "{body}"
    );
    assert!(body.contains(&format!("<strong>http://localhost/{uuid}/epg.xml</strong>")));
    assert!(body.contains("Now your M3U Editor HDHomeRun tuner"));
    Ok(())
}

#[laravel::test]
async fn the_page_shows_the_login_that_opened_it(app: Application) -> laravel::Result<()> {
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "Owner")
                .set("email", "owner@example.com")
                .set("password", "unused"),
            "id",
        )
        .await?;
    let uuid = laravel::str::uuid().to_string();
    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Den TV")
                .set("uuid", uuid.clone())
                .set("user_id", user_id),
            "id",
        )
        .await?;
    for name in ["first", "second"] {
        let auth: i64 = db::table("playlist_auths")
            .insert_get_id(
                Values::new()
                    .set("name", name)
                    .set("username", name)
                    .set("password", format!("{name}-secret"))
                    .set("user_id", user_id),
                "id",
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
    for (name, other) in [("first", "second"), ("second", "first")] {
        let page = app
            .get(format!("/{uuid}/hdhr?username={name}&password={name}-secret"))
            .await
            .assert_ok()
            .text();
        assert!(page.contains(&format!("{name}-secret")), "{page}");
        assert!(!page.contains(other), "{page}");
    }
    Ok(())
}
