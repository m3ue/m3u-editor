//! The Xtream API's `request_status`: a poll that finds the request imported completes it.

use std::future::IntoFuture;

use laravel::crypt;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

/// Two polls that both read the request as approved, while only one of them can move it to
/// completed, both answer it completed and dismissible (#1927).
#[laravel::test]
async fn concurrent_polls_both_answer_the_completed_request(app: Application) -> laravel::Result<()> {
    let now = laravel::now();
    let owner = insert(
        "users",
        Values::new()
            .set("name", "owner")
            .set("email", "owner@example.com")
            .set("password", "unused")
            // A `.test` server may resolve to a private address, which only an admin's may use
            .set("is_admin", true)
            .set("created_at", now.clone())
            .set("updated_at", now.clone()),
    )
    .await?;
    let playlist = insert(
        "playlists",
        Values::new()
            .set("name", "Provider")
            .set("uuid", laravel::str::uuid())
            .set("user_id", owner),
    )
    .await?;
    insert(
        "playlist_request_settings",
        Values::new()
            .set("playlist_id", playlist)
            .set("user_id", owner)
            .set("enabled", true),
    )
    .await?;
    let auth = insert(
        "playlist_auths",
        Values::new()
            .set("name", "Living Room")
            .set("username", "guest")
            .set("password", "secret")
            .set("user_id", owner)
            .set("request_enabled", true),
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
    let radarr = insert(
        "arr_integrations",
        Values::new()
            .set("name", "Radarr")
            .set("type", "radarr")
            .set("url", "http://radarr.test")
            .set("api_key", crypt::encrypt_string("arr-key")?)
            .set("user_id", owner)
            .set("enabled", true)
            .set("guest_enabled", true)
            .set("quality_profile_id", 1)
            .set("root_folder_path", "/movies"),
    )
    .await?;
    let request = insert(
        "media_requests",
        Values::new()
            .set("playlist_auth_id", auth)
            .set("arr_integration_id", radarr)
            .set("title", "Requested Movie")
            .set("external_id", "501")
            .set("request_type", "movie")
            .set("payload", db::Json(json!({"tmdbId": 501, "title": "Requested Movie"})))
            .set("status", "approved")
            .set("requested_at", now),
    )
    .await?;
    let _http = client::fake().with(
        "*queue*",
        json!({"records": [{
            "movie": {"tmdbId": 501, "title": "Requested Movie"},
            "status": "completed",
            "trackedDownloadState": "imported",
            "size": 1000,
            "sizeleft": 0,
        }]}),
    );

    let url = format!("/player_api.php?username=guest&password=secret&action=request_status&request_id={request}");
    let (first, second) = futures_util::join!(app.get(url.clone()).into_future(), app.get(url).into_future());
    for response in [first, second] {
        response.assert_ok();
        let body: Value = response.json();
        let polled = &body["data"]["request"];
        assert_eq!(polled["status"], json!("completed"), "{body}");
        assert_eq!(polled["can_dismiss"], json!(true), "{body}");
    }
    let status: Option<String> = db::table("media_requests")
        .filter(col("id").eq(request))
        .value("status")
        .await?;
    assert_eq!(status.as_deref(), Some("completed"));
    Ok(())
}
