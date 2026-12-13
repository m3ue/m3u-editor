//! The playlist viewer's Request Content (`GuestRequestContent`, `ArrSearch` in guest mode and
//! `GuestQueueStatus`): the owner's guest-enabled servers only, a Playlist Auth's requests held
//! for approval, and its own requests with their download progress.

use laravel::crypt;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

struct Fixture {
    uuid: String,
    radarr: i64,
    sonarr: i64,
    viewer: i64,
}

async fn fixture() -> laravel::Result<Fixture> {
    let user_id: i64 = db::table("users")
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
    let playlist_id: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Family")
                .set("uuid", uuid.clone())
                .set("user_id", user_id)
                .set("sync_interval", "0 0 * * *"),
            "id",
        )
        .await?;
    db::table("playlist_request_settings")
        .insert(
            Values::new()
                .set("playlist_id", playlist_id)
                .set("user_id", user_id)
                .set("enabled", true),
        )
        .await?;
    let mut servers = Vec::new();
    for (kind, guest) in [("radarr", true), ("sonarr", false)] {
        let id: i64 = db::table("arr_integrations")
            .insert_get_id(
                Values::new()
                    .set("name", kind.to_uppercase())
                    .set("type", kind)
                    .set("url", format!("http://{kind}.test"))
                    .set("api_key", crypt::encrypt_string("arr-key")?)
                    .set("user_id", user_id)
                    .set("enabled", true)
                    .set("guest_enabled", guest)
                    .set("quality_profile_id", 1)
                    .set("root_folder_path", "/media"),
                "id",
            )
            .await?;
        servers.push(id);
    }
    let mut auths = Vec::new();
    for (username, requests) in [("viewer", true), ("other", false)] {
        let auth_id: i64 = db::table("playlist_auths")
            .insert_get_id(
                Values::new()
                    .set("name", username)
                    .set("username", username)
                    .set("password", "secret")
                    .set("enabled", true)
                    .set("request_enabled", requests)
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
        auths.push(auth_id);
    }
    Ok(Fixture {
        uuid,
        radarr: servers[0],
        sonarr: servers[1],
        viewer: auths[0],
    })
}

#[laravel::test]
async fn a_playlist_auth_requests_from_the_guest_servers_and_tracks_its_requests(
    app: Application,
) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let base = format!("/playlist/v/{}", fixture.uuid);
    let http = client::fake()
        .with(
            "radarr.test/api/v3/movie/lookup*",
            json!([{"tmdbId": 949, "title": "Heat", "titleSlug": "heat-949", "year": 1995}]),
        )
        .with(
            "sonarr.test/api/v3/series/lookup*",
            json!([{"tvdbId": 81189, "title": "Heat Wave", "titleSlug": "heat-wave"}]),
        )
        .with(
            "radarr.test/api/v3/queue*",
            json!({"records": [{
                "id": 1,
                "movie": {"title": "Heat", "tmdbId": 949},
                "status": "downloading",
                "size": 1000,
                "sizeleft": 250,
                "timeleft": "00:05:00",
                "protocol": "usenet",
            }]}),
        );

    // Signed out, the page goes back to Live TV
    app.get(format!("{base}/request-content"))
        .await
        .assert_redirect_to(format!("{base}/live"));

    let signed_in = app
        .post(format!("{base}/login"))
        .form([("username", "viewer"), ("password", "secret")])
        .await;
    app.get(format!("{base}/request-content"))
        .with_cookies_from(&signed_in)
        .await
        .assert_ok()
        .assert_inertia()
        .component("guest/RequestContent")
        .equals("servers", 1)
        .equals("tracks_requests", true)
        .equals("playlist", "Family");

    // Only the guest-enabled Radarr is searched
    let found = app
        .get(format!("{base}/request-content/search?q=heat"))
        .with_cookies_from(&signed_in)
        .await
        .assert_ok()
        .json();
    let results = found.as_array().cloned().unwrap_or_default();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["integrationId"], json!(fixture.radarr));

    // A server that isn't guest-enabled can't be requested from
    app.post(format!("{base}/request-content/request"))
        .with_cookies_from(&signed_in)
        .json(json!({"integration_id": fixture.sonarr, "item": {"title": "Heat Wave", "tvdbId": 81189}}))
        .await
        .assert_not_found();

    // The request waits for approval: nothing goes to Radarr
    app.post(format!("{base}/request-content/request"))
        .with_cookies_from(&signed_in)
        .json(json!({"integration_id": fixture.radarr, "item": results[0]}))
        .await
        .assert_ok()
        .assert_json_path("success", true);
    http.assert_not_sent(|request| request.method() == "POST");
    let (id, status, external_id, auth): (i64, String, Option<String>, Option<i64>) = db::table("media_requests")
        .select(["id", "status", "external_id", "playlist_auth_id"])
        .first()
        .await?
        .expect("the request was held");
    assert_eq!(status, "pending");
    assert_eq!(external_id.as_deref(), Some("949"));
    assert_eq!(auth, Some(fixture.viewer));

    let listed = app
        .get(format!("{base}/request-content/my-requests"))
        .with_cookies_from(&signed_in)
        .await
        .assert_ok()
        .json();
    assert_eq!(listed[0]["status"], json!("pending_approval"));
    assert_eq!(listed[0]["can_dismiss"], json!(false));

    // A pending request can't be dismissed
    app.delete(format!("{base}/request-content/my-requests/{id}"))
        .with_cookies_from(&signed_in)
        .await
        .assert_ok();
    assert_eq!(db::table("media_requests").count().await?, 1);

    // Approved, it follows the live queue
    db::table("media_requests")
        .filter(col("id").eq(id))
        .update(Values::new().set("status", "approved"))
        .await?;
    let listed: Value = app
        .get(format!("{base}/request-content/my-requests"))
        .with_cookies_from(&signed_in)
        .await
        .json();
    assert_eq!(listed[0]["status"], json!("downloading"));
    assert_eq!(listed[0]["progress"], json!(75));
    assert_eq!(listed[0]["protocol"], json!("usenet"));
    assert_eq!(listed[0]["can_dismiss"], json!(true));

    app.delete(format!("{base}/request-content/my-requests/{id}"))
        .with_cookies_from(&signed_in)
        .await
        .assert_ok();
    assert_eq!(db::table("media_requests").count().await?, 0);
    Ok(())
}

#[laravel::test]
async fn a_playlist_auth_without_requests_is_refused(app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let base = format!("/playlist/v/{}", fixture.uuid);
    let signed_in = app
        .post(format!("{base}/login"))
        .form([("username", "other"), ("password", "secret")])
        .await;
    app.get(format!("{base}/request-content"))
        .with_cookies_from(&signed_in)
        .await
        .assert_forbidden();
    app.get(format!("{base}/request-content/search?q=heat"))
        .with_cookies_from(&signed_in)
        .await
        .assert_forbidden();
    Ok(())
}
