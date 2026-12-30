//! The public proxies' guards: the logo proxy's SVG sanitizing (GHSA-3f8j-m3wq-r28h), media
//! proxy URLs in channels resolving only when signed and the owner's (GHSA-h853-4wfw-63wv),
//! and the AIOStreams relay held to the private network guard (GHSA-mgc8-w788-hqxf).

use app::http::input::Input;
use app::proxy::controller::{self, Played, ProxyCall};
use app::proxy::streams::StreamRequest;
use app::proxy::upstream;
use app::support::settings::GeneralSettings;
use laravel::db::{self, Values};
use laravel::http::client;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

const EVIL_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg"><script>document.title="XSS-RAN"</script><rect width="1" height="1"/></svg>"#;

async fn guard_user(email: &str, is_admin: bool) -> laravel::Result<i64> {
    db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", is_admin)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await
}

async fn integration(user_id: i64, kind: &str) -> laravel::Result<i64> {
    db::table("media_server_integrations")
        .insert_get_id(
            Values::new()
                .set("name", kind)
                .set("type", kind)
                .set("host", "dav.test")
                .set("port", 8080)
                .set("user_id", user_id)
                .set("webdav_username", "victimdav")
                .set("webdav_password", "S3cretDavPw"),
            "id",
        )
        .await
}

fn logo_url(remote: &str) -> String {
    let encoded = app::support::hash::base64_encode(remote.as_bytes())
        .replace('+', "-")
        .replace('/', "_")
        .replace('=', "");
    format!("/logo-proxy/{encoded}/x.svg")
}

async fn stream_request() -> laravel::Result<StreamRequest> {
    let settings = GeneralSettings::load().await?;
    Ok(StreamRequest {
        input: Input::default(),
        ip: None,
        user_agent: None,
        root_url: "http://localhost".into(),
        scheme_and_host: "http://localhost".into(),
        base_url: "http://localhost".into(),
        timezone: settings.timezone(),
        settings,
        requested_channel_id: None,
        requested_episode_id: None,
    })
}

#[laravel::test]
async fn an_svg_logo_is_sanitized_whatever_its_content_type_says(app: Application) -> laravel::Result<()> {
    let _http = client::fake()
        .with(
            "http://8.8.8.8/charset.svg",
            client::response()
                .header("Content-Type", "image/svg+xml; charset=utf-8")
                .body(EVIL_SVG),
        )
        .with(
            "http://8.8.8.8/upper.svg",
            client::response()
                .header("Content-Type", "IMAGE/SVG+XML")
                .body(EVIL_SVG),
        )
        .with(
            "http://8.8.8.8/png.svg",
            client::response().header("Content-Type", "image/png").body(EVIL_SVG),
        );

    for remote in [
        "http://8.8.8.8/charset.svg",
        "http://8.8.8.8/upper.svg",
        "http://8.8.8.8/png.svg",
    ] {
        // Fetched, then again from the cache, which sniffs the stored bytes
        for _ in 0..2 {
            let response = app.get(logo_url(remote)).await;
            response
                .assert_ok()
                .assert_header("content-type", "image/svg+xml")
                .assert_header(
                    "content-security-policy",
                    "default-src 'none'; style-src 'unsafe-inline'; sandbox",
                )
                .assert_header("x-content-type-options", "nosniff")
                .assert_see("<rect")
                .assert_dont_see("<script")
                .assert_dont_see("XSS-RAN");
        }
    }
    Ok(())
}

/// Anyone can name the URL the logo proxy fetches, so a file over the limit is dropped, not kept.
#[laravel::test]
async fn an_oversized_logo_is_the_placeholder(app: Application) -> laravel::Result<()> {
    let png = |size: usize| {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.resize(size, 0);
        client::response().header("Content-Type", "image/png").body(bytes)
    };
    let http = client::fake()
        .with("http://8.8.8.8/large.png", png(5 * 1024 * 1024 + 1))
        .with("http://8.8.8.8/missing.png", png(64).status(404))
        .with(
            "http://8.8.8.8/private.png",
            client::response()
                .status(302)
                .header("Location", "http://127.0.0.1/a.png"),
        )
        .with(
            "http://8.8.8.8/moved.png",
            client::response().status(302).header("Location", "/small.png"),
        )
        .with("http://8.8.8.8/small.png", png(64))
        .prevent_stray_requests();

    // Only a fetched logo is sandboxed
    for refused in ["large", "missing", "private"] {
        let response = app.get(logo_url(&format!("http://8.8.8.8/{refused}.png"))).await;
        response
            .assert_ok()
            .assert_header("content-type", "image/png")
            .assert_header_missing("content-security-policy");
    }
    http.assert_not_sent(|request| request.url().contains("127.0.0.1"));
    for served in ["small", "moved"] {
        app.get(logo_url(&format!("http://8.8.8.8/{served}.png")))
            .await
            .assert_ok()
            .assert_header("content-type", "image/png")
            .assert_header("x-content-type-options", "nosniff");
    }
    Ok(())
}

#[laravel::test]
async fn a_webdav_url_resolves_only_when_signed_and_the_owners(_app: Application) -> laravel::Result<()> {
    let alice = guard_user("alice@example.com", true).await?;
    let mallory = guard_user("mallory@example.com", false).await?;
    let dav = integration(alice, "webdav").await?;
    let item = app::support::hash::base64_encode(b"/private/secret.m3u8");
    let path = format!("/webdav-media/{dav}/stream/{item}?v=1");
    let signed = format!("http://localhost{}", app::support::url::signed_relative(&path));
    let request = stream_request().await?;

    // Alice's synced URL, her stream: the file with her server's credentials
    let (url, headers) = upstream::resolve(&signed, Some(alice), &request)
        .await?
        .expect("the owner's signed URL resolves");
    assert_eq!(url, "http://dav.test:8080/private/secret.m3u8");
    let token = app::support::hash::base64_encode(b"victimdav:S3cretDavPw");
    assert_eq!(
        headers,
        vec![json!({"header": "Authorization", "value": format!("Basic {token}")})]
    );

    // The path typed into another user's channel, signed or not, and on any host
    let forged = format!("http://attacker.invalid/webdav-media/{dav}/stream/{item}");
    assert_eq!(upstream::resolve(&forged, Some(mallory), &request).await?, None);
    assert_eq!(upstream::resolve(&signed, Some(mallory), &request).await?, None);
    // Nor an unsigned or tampered one of the owner's
    assert_eq!(upstream::resolve(&forged, Some(alice), &request).await?, None);
    let tampered = signed.replace(&item, &app::support::hash::base64_encode(b"/other.m3u8"));
    assert_eq!(upstream::resolve(&tampered, Some(alice), &request).await?, None);
    assert_eq!(upstream::resolve(&signed, None, &request).await?, None);
    Ok(())
}

async fn aio_channel(user_id: i64, aio: i64, resolved_url: &str) -> laravel::Result<String> {
    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Movies")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user_id)
                .set("url", "https://example.com/list.m3u")
                .set("sync_interval", "0 0 * * *"),
            "id",
        )
        .await?;
    let movie_data: Value = json!({"aiostreams": {"resolved_url": resolved_url}});
    let channel: i64 = db::table("channels")
        .insert_get_id(
            Values::new()
                .set("title", "Heat")
                .set("name", "Heat")
                .set("url", "http://localhost/placeholder")
                .set("user_id", user_id)
                .set("playlist_id", playlist)
                .set("aio_integration_id", aio)
                .set("movie_data", movie_data),
            "id",
        )
        .await?;
    Ok(app::support::url::signed_relative(&format!(
        "/aiostreams-media/{aio}/channel/{channel}/stream?v=1"
    )))
}

#[laravel::test]
async fn the_aiostreams_relay_reaches_only_public_addresses(app: Application) -> laravel::Result<()> {
    let http = client::fake()
        .with(
            "http://8.8.8.8/redir",
            client::response()
                .status(302)
                .header("Location", "http://127.0.0.1:9999/secret.txt"),
        )
        .with("http://8.8.8.8/movie.mkv", client::response().body("PUBLIC-MOVIE"))
        .with(
            "http://127.0.0.1:9999/*",
            client::response().body("INTERNAL-ONLY-SECRET"),
        );
    let user = guard_user("user@example.com", false).await?;
    let aio = integration(user, "aiostreams").await?;

    let direct = aio_channel(user, aio, "http://127.0.0.1:9999/secret.txt").await?;
    app.get(direct)
        .await
        .assert_status(403)
        .assert_dont_see("INTERNAL-ONLY-SECRET");
    http.assert_nothing_sent();

    // A public URL that redirects inward: the redirect isn't followed
    let redirect = aio_channel(user, aio, "http://8.8.8.8/redir").await?;
    app.get(redirect)
        .await
        .assert_status(403)
        .assert_dont_see("INTERNAL-ONLY-SECRET");
    http.assert_sent_count(1);

    let public = aio_channel(user, aio, "http://8.8.8.8/movie.mkv").await?;
    app.get(public).await.assert_ok().assert_see("PUBLIC-MOVIE");
    Ok(())
}

#[laravel::test]
async fn an_admins_aiostreams_relay_reaches_the_local_network(app: Application) -> laravel::Result<()> {
    let _http = client::fake().with(
        "http://192.168.1.20:7000/*",
        client::response().body("LOCAL-ADDON-STREAM"),
    );
    let admin = guard_user("admin@example.com", true).await?;
    let aio = integration(admin, "aiostreams").await?;

    let local = aio_channel(admin, aio, "http://192.168.1.20:7000/movie.mkv").await?;
    app.get(local).await.assert_ok().assert_see("LOCAL-ADDON-STREAM");
    Ok(())
}

// A profile's FFmpeg arguments run on the proxy's host, so only an admin's go unchecked
#[laravel::test]
async fn the_proxy_restricts_profiles_an_admin_did_not_write(_app: Application) -> laravel::Result<()> {
    for (email, is_admin) in [("user@example.com", false), ("admin@example.com", true)] {
        let http = client::fake()
            .with("*/transcode", json!({"stream_id": "abc"}))
            .with("*", json!({"streams": []}));
        let owner = guard_user(email, is_admin).await?;
        let profile: i64 = db::table("stream_profiles")
            .insert_get_id(
                Values::new()
                    .set("user_id", owner)
                    .set("name", "Mine")
                    .set("backend", "ffmpeg")
                    .set("format", "ts")
                    .set("args", "-i {input_url} -f mpegts {output_args}"),
                "id",
            )
            .await?;
        let playlist: i64 = db::table("playlists")
            .insert_get_id(
                Values::new()
                    .set("name", "Live")
                    .set("uuid", laravel::str::uuid().to_string())
                    .set("user_id", owner)
                    .set("url", "https://example.com/list.m3u")
                    .set("sync_interval", "0 0 * * *"),
                "id",
            )
            .await?;
        let channel: i64 = db::table("channels")
            .insert_get_id(
                Values::new()
                    .set("title", "News")
                    .set("name", "News")
                    .set("url", "http://8.8.8.8/news.ts")
                    .set("user_id", owner)
                    .set("playlist_id", playlist)
                    .set("stream_profile_id", profile),
                "id",
            )
            .await?;

        let call = ProxyCall {
            id: channel,
            uuid: None,
            username: None,
            playlist_auth_id: None,
            client_profile: None,
        };
        let played = controller::channel(stream_request().await?, call, true).await;
        assert!(matches!(played, Played::Redirect { .. }));
        http.assert_sent(|request| {
            let body: Value = serde_json::from_slice(request.body()).unwrap_or_default();
            request.url().ends_with("/transcode") && body["restrict_profile"] == json!(!is_admin)
        });
    }
    Ok(())
}
