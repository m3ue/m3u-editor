//! Download Queue (`DownloadQueue`, `ArrQueueMonitor`): webhook events merged with the live
//! queue, live items that leave it kept as completed snapshots, dismissing them, and approving
//! or rejecting a pending request.

use app::models::User;
use laravel::crypt;
use laravel::db::{self, Json, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use serde_json::json;

async fn user(email: &str, permissions: serde_json::Value) -> laravel::Result<User> {
    // `.test` hosts may resolve to private addresses
    app::support::settings::GeneralSettings::save(vec![("allow_private_addresses".into(), json!(true))]).await?;
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", false)
                .set("permissions", permissions)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

fn queue(records: serde_json::Value) -> serde_json::Value {
    json!({ "records": records })
}

#[laravel::test]
async fn the_queue_merges_events_live_items_and_requests(app: Application) -> laravel::Result<()> {
    let outsider = user("eve@example.com", json!([])).await?;
    app.get("/download-queue").acting_as(&outsider).await.assert_forbidden();

    let bob = user("bob@example.com", json!(["use_integrations"])).await?;
    let response = app.get("/download-queue").acting_as(&bob).await;
    let page = response.assert_ok().assert_inertia();
    page.component("download-queue/Index").equals("groups", json!([]));

    let sonarr: i64 = db::table("arr_integrations")
        .insert_get_id(
            Values::new()
                .set("name", "Sonarr")
                .set("type", "sonarr")
                .set("url", "http://sonarr.test")
                .set("api_key", crypt::encrypt_string("arr-key")?)
                .set("user_id", bob.id)
                .set("enabled", true)
                .set("quality_profile_id", 1)
                .set("root_folder_path", "/tv"),
            "id",
        )
        .await?;
    let now = laravel::now();
    db::table("arr_queue_events")
        .insert(
            Values::new()
                .set("arr_integration_id", sonarr)
                .set("user_id", bob.id)
                .set("download_id", "grabbed")
                .set("title", "Webhook Show")
                .set("event_type", "Grab")
                .set("status", "grabbing")
                .set("quality", "HDTV-720p")
                .set("size", 0)
                .set("progress", 0)
                .set("last_event_at", now.clone()),
        )
        .await?;
    let auth: i64 = db::table("playlist_auths")
        .insert_get_id(
            Values::new()
                .set("name", "Living Room")
                .set("username", "viewer")
                .set("password", "secret")
                .set("user_id", bob.id),
            "id",
        )
        .await?;
    let request: i64 = db::table("media_requests")
        .insert_get_id(
            Values::new()
                .set("playlist_auth_id", auth)
                .set("arr_integration_id", sonarr)
                .set("title", "Requested Show")
                .set("external_id", "77")
                .set("request_type", "series")
                .set("payload", Json(json!({"tvdbId": 77, "title": "Requested Show"})))
                .set("status", "pending")
                .set("requested_at", now),
            "id",
        )
        .await?;

    let http = client::fake().with(
        "*queue*",
        queue(json!([
            {
                "id": 1,
                "downloadId": "grabbed",
                "series": {"title": "Webhook Show", "tvdbId": 1},
                "status": "downloading",
                "size": 1000,
                "sizeleft": 250,
                "timeleft": "00:05:00",
                "protocol": "usenet",
                "indexer": "Indexer A",
                "episode": {"seasonNumber": 1, "episodeNumber": 2, "title": "Pilot"},
            },
            {
                "id": 2,
                "downloadId": "orphan",
                "series": {"title": "Live Show", "tvdbId": 2},
                "status": "downloading",
                "size": 2_147_483_648_i64,
                "sizeleft": 0,
                "quality": {"quality": {"name": "WEBDL-1080p"}},
                "trackedDownloadState": "importPending",
            },
        ])),
    );
    let response = app.get("/download-queue").acting_as(&bob).await;
    let page = response.assert_ok().assert_inertia();
    page.component("download-queue/Index")
        .equals("groups.0.name", "Sonarr")
        .equals("groups.0.error", false)
        // The webhook event, with the live progress
        .equals("groups.0.items.0.title", "Webhook Show")
        .equals("groups.0.items.0.status", "downloading")
        .equals("groups.0.items.0.progress", 75)
        .equals("groups.0.items.0.quality", "HDTV-720p")
        .equals("groups.0.items.0.episode", "S01E02 · Pilot")
        .equals("groups.0.items.0.source", "webhook")
        // The live item no event covers
        .equals("groups.0.items.1.title", "Live Show")
        .equals("groups.0.items.1.status", "import_pending")
        .equals("groups.0.items.1.formatted_size", "2.00 GB")
        .equals("groups.0.items.1.source", "live")
        // The pending request
        .equals("groups.0.items.2.status", "pending_approval")
        .equals("groups.0.items.2.requested_by", "Living Room")
        .equals("groups.0.items.2.media_request_id", request);
    drop(http);

    // A queue that can't be read says nothing about what left it: the server shows unreachable
    // with what the webhooks recorded, and nothing is marked completed
    let http = client::fake().with("*queue*", client::response().status(503));
    let response = app
        .get("/download-queue")
        .acting_as(&bob)
        .with_cookies_from(&response)
        .await;
    response
        .assert_ok()
        .assert_inertia()
        .equals("groups.0.error", true)
        .equals("groups.0.items.0.title", "Webhook Show");
    let snapshots: u64 = db::table("arr_queue_events")
        .filter(col("event_type").eq("CompletedSnapshot"))
        .count()
        .await?;
    assert_eq!(snapshots, 0);
    drop(http);

    // The orphan left the queue: it's recorded as completed
    let _http = client::fake().with("*queue*", queue(json!([])));
    let response = app
        .get("/download-queue")
        .acting_as(&bob)
        .with_cookies_from(&response)
        .await;
    let page = response.assert_ok().assert_inertia();
    page.component("download-queue/Index")
        .equals("groups.0.items.1.title", "Live Show")
        .equals("groups.0.items.1.status", "completed")
        .equals("groups.0.items.1.source", "snapshot")
        .equals("groups.0.items.1.can_dismiss", true);
    let snapshot = page.page().props["groups"][0]["items"][1]["event_id"]
        .as_i64()
        .unwrap_or_default();

    // Someone else can't dismiss it; its owner can
    app.delete(format!("/download-queue/events/{snapshot}"))
        .acting_as(&outsider)
        .await
        .assert_forbidden();
    app.delete(format!("/download-queue/events/{snapshot}"))
        .acting_as(&bob)
        .await
        .assert_redirect();
    let left: u64 = db::table("arr_queue_events").count().await?;
    assert_eq!(left, 1);

    // Rejected
    app.post(format!("/download-queue/requests/{request}/reject"))
        .acting_as(&bob)
        .await
        .assert_redirect();
    let status: String = db::table("media_requests")
        .filter(col("id").eq(request))
        .value("status")
        .await?
        .unwrap_or_default();
    assert_eq!(status, "rejected");
    let reviewer: Option<i64> = db::table("media_requests")
        .filter(col("id").eq(request))
        .value("reviewed_by_user_id")
        .await?
        .flatten();
    assert_eq!(reviewer, Some(bob.id));
    Ok(())
}
