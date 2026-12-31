//! What the public image and media routes pass on from other servers: never a page or script that
//! runs on the editor's own address, and never a request the address wasn't made for.

use app::support::url::signed_relative;
use laravel::db::{self, Values};
use laravel::http::client;
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use serde_json::json;

const PAGE: &str = "<html><script>alert(1)</script></html>";

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn owner() -> laravel::Result<i64> {
    insert(
        "users",
        Values::new()
            .set("name", "owner")
            .set("email", "owner@example.com")
            .set("password", "unused")
            .set("is_admin", true),
    )
    .await
}

async fn server(owner: i64, kind: &str) -> laravel::Result<i64> {
    insert(
        "media_server_integrations",
        Values::new()
            .set("name", kind)
            .set("type", kind)
            .set("host", "media.test")
            .set("port", 8096)
            .set("api_key", "key")
            .set("user_id", owner),
    )
    .await
}

/// A guide, and its address.
async fn guide(owner: i64, source: &str) -> laravel::Result<String> {
    let address = laravel::str::uuid().to_string();
    insert(
        "epgs",
        Values::new()
            .set("name", source)
            .set("uuid", address.as_str())
            .set("source_type", source)
            .set("sd_username", "sd")
            .set("sd_password", "sd")
            .set("sd_token", "the-token")
            .set("sd_token_expires_at", laravel::now() + 1.hours())
            .set("user_id", owner),
    )
    .await?;
    Ok(address)
}

/// Whether a browser that opens the answer on its own runs nothing in it.
fn is_inert(response: &TestResponse) -> bool {
    let header = |name: &str| {
        let value = response.headers().get(name).and_then(|value| value.to_str().ok());
        value.unwrap_or_default().to_owned()
    };
    header("content-security-policy").contains("sandbox") && header("x-content-type-options") == "nosniff"
}

#[laravel::test]
async fn an_image_passed_on_runs_nothing(app: Application) -> laravel::Result<()> {
    let _http = client::fake().with("*", client::response().header("Content-Type", "text/html").body(PAGE));
    let owner = owner().await?;
    let emby = server(owner, "emby").await?;
    let epg = guide(owner, "schedules_direct").await?;
    let name = laravel::str::uuid().simple().to_string();
    let logo = app::support::hash::base64_encode(format!("http://8.8.8.8/{name}.png").as_bytes());
    let logo = logo.trim_end_matches('=');
    for path in [
        signed_relative(&format!("/media-server/{emby}/image/{name}?v=1")),
        format!("/schedules-direct/{epg}/image/{name}.svg"),
        signed_relative(&format!("/dvr/artwork/poster/{logo}.jpg")),
    ] {
        // Fetched, then from the cache
        for _ in 0..2 {
            let response = app.get(&path).await;
            response.assert_ok();
            assert!(is_inert(&response), "{path}: {:?}", response.headers());
        }
    }
    Ok(())
}

#[laravel::test]
async fn a_stream_is_never_passed_on_as_a_page(app: Application) -> laravel::Result<()> {
    let _http = client::fake()
        .with(
            "*/page*",
            client::response()
                .header("Content-Type", "text/html; charset=utf-8")
                .body(PAGE),
        )
        .with(
            "*/drawing*",
            client::response()
                .header("Content-Type", "image/svg+xml")
                .body("<svg/>"),
        )
        .with(
            "*/list*",
            client::response()
                .header("Content-Type", "application/vnd.apple.mpegurl")
                .body("#EXTM3U"),
        )
        .with(
            "*/film*",
            client::response().header("Content-Type", "video/mp4").body("film"),
        );
    let owner = owner().await?;
    let aio = server(owner, "aiostreams").await?;
    let playlist = insert(
        "playlists",
        Values::new()
            .set("name", "Provider")
            .set("uuid", laravel::str::uuid())
            .set("user_id", owner),
    )
    .await?;
    for (file, kind) in [
        ("page", "application/octet-stream"),
        ("drawing", "application/octet-stream"),
        ("list", "application/vnd.apple.mpegurl"),
        ("film", "video/mp4"),
    ] {
        let movie = insert(
            "channels",
            Values::new()
                .set("title", file)
                .set("name", file)
                .set("is_vod", true)
                .set("user_id", owner)
                .set("playlist_id", playlist)
                .set("aio_integration_id", aio)
                .set(
                    "movie_data",
                    json!({"aiostreams": {"resolved_url": format!("http://8.8.8.8/{file}")}}),
                ),
        )
        .await?;
        let path = signed_relative(&format!("/aiostreams-media/{aio}/channel/{movie}/stream?v=1"));
        app.get(&path).await.assert_ok().assert_header("content-type", kind);
    }
    Ok(())
}

/// The address of a guide is in the links its readers get, so this route opens to them all: it
/// asks Schedules Direct for images alone, with the owner's token, which no answer shows.
#[laravel::test]
async fn a_schedules_direct_address_asks_for_images_alone(app: Application) -> laravel::Result<()> {
    let http = client::fake().with(
        "*",
        client::response().header("Content-Type", "image/jpeg").body("image"),
    );
    let owner = owner().await?;
    let epg = guide(owner, "schedules_direct").await?;
    for name in [
        "..",
        "%2E%2E",
        "..%2Flineups",
        "x%2F..%2F..%2Fstatus",
        "..%5Clineups",
        "x%3Fy",
        "x%23y",
    ] {
        app.get(format!("/schedules-direct/{epg}/image/{name}"))
            .await
            .assert_not_found();
        assert!(http.sent().is_empty(), "{name} asks for {}", http.sent()[0].url());
    }

    let name = format!("{}_v8_aa.jpg", laravel::str::uuid().simple());
    let image = app.get(format!("/schedules-direct/{epg}/image/{name}")).await;
    image.assert_ok();
    assert_eq!(http.sent().len(), 1);
    assert!(http.sent()[0].url().to_string().ends_with(&format!("/image/{name}")));
    assert!(!format!("{:?}", image.headers()).contains("the-token"));

    let other = guide(owner, "url").await?;
    app.get(format!("/schedules-direct/{other}/image/x.jpg"))
        .await
        .assert_status(400);
    app.get(format!("/schedules-direct/{}/image/x.jpg", laravel::str::uuid()))
        .await
        .assert_not_found();
    assert_eq!(http.sent().len(), 1);
    Ok(())
}
