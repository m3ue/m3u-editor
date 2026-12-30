//! The Stream Monitor: the proxy's streams on the user's playlists and their network
//! broadcasts, Trigger Failover and Remove Stream, kept to the user's own streams.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use serde_json::json;

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn user(email: &str, permissions: serde_json::Value) -> laravel::Result<User> {
    let id = insert(
        "users",
        Values::new()
            .set("name", email)
            .set("email", email)
            .set("password", "unused")
            .set("permissions", permissions)
            .set("created_at", laravel::now())
            .set("updated_at", laravel::now()),
    )
    .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

fn proxy(channel_id: i64) -> client::HttpFake {
    client::fake()
        .with(
            "*/streams",
            json!({"streams": [
                {
                    "stream_id": "abcdef1234567890",
                    "original_url": "http://provider.test/live/1.ts",
                    "current_url": "http://provider.test/live/2.ts",
                    "stream_type": "ts",
                    "is_active": true,
                    "client_count": 1,
                    "total_bytes_served": 2048,
                    "total_segments_served": 3,
                    "created_at": "2026-12-11T10:00:00",
                    "has_failover": true,
                    "error_count": 0,
                    "failover_urls": ["http://provider.test/live/2.ts"],
                    "failover_resolver_url": "http://editor.test/api/failover?api_token=shared-token",
                    "current_failover_index": 1,
                    "failover_attempts": 1,
                    "metadata": {"type": "channel", "id": channel_id, "playlist_uuid": "mine"},
                },
                {
                    "stream_id": "someone-else",
                    "original_url": "http://other.test/1.ts",
                    "current_url": "http://other.test/1.ts",
                    "stream_type": "ts",
                    "is_active": true,
                    "client_count": 4,
                    "total_bytes_served": 0,
                    "created_at": "2026-12-11T10:00:00",
                    "metadata": {"type": "channel", "id": 1, "playlist_uuid": "theirs"},
                },
            ]}),
        )
        .with(
            "*/clients",
            json!({"clients": [{
                "stream_id": "abcdef1234567890",
                "ip_address": "10.0.0.2",
                "username": "viewer",
                "user_agent": "VLC",
                "created_at": "2026-12-11T10:00:00",
                "last_access": "2026-12-11T10:00:00",
                "bytes_served": 1536,
                "is_connected": true,
            }]}),
        )
        .with(
            "*/broadcast",
            json!({"broadcasts": [
                {"network_id": "6b1f8a3e-0000-4000-8000-000000000001", "status": "running", "bytes_written": 0, "metadata": {}},
                {"network_id": "not-mine", "status": "running", "metadata": {}},
            ]}),
        )
        .with("*/streams/abcdef1234567890/failover", json!({"ok": true}))
        .with("*/broadcast/6b1f8a3e-0000-4000-8000-000000000001/stop", json!({"ok": true}))
        .prevent_stray_requests()
}

#[laravel::test]
async fn monitoring_and_managing_the_users_streams(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", json!(["use_proxy"])).await?;
    let playlist = insert(
        "playlists",
        Values::new()
            .set("name", "Provider")
            .set("uuid", "mine")
            .set("user_id", alice.id),
    )
    .await?;
    let backup = insert(
        "channels",
        Values::new()
            .set("name", "Backup One")
            .set("url", "http://provider.test/live/2.ts")
            .set("user_id", alice.id)
            .set("playlist_id", playlist),
    )
    .await?;
    let channel = insert(
        "channels",
        Values::new()
            .set("name", "News")
            .set("url", "http://provider.test/live/1.ts")
            .set("user_id", alice.id)
            .set("playlist_id", playlist),
    )
    .await?;
    insert(
        "channel_failovers",
        Values::new()
            .set("channel_id", channel)
            .set("channel_failover_id", backup)
            .set("sort", 1)
            .set("user_id", alice.id),
    )
    .await?;
    insert(
        "networks",
        Values::new()
            .set("name", "Movies 24/7")
            .set("uuid", "6b1f8a3e-0000-4000-8000-000000000001")
            .set("user_id", alice.id)
            .set("broadcast_requested", true),
    )
    .await?;
    let http = proxy(channel);

    app.get("/m3u-proxy-stream-monitor")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("monitor.connection_error", serde_json::Value::Null)
        .has_count("monitor.streams", 2)
        .equals("monitor.streams.0.stream_id", "abcdef1234567890")
        .equals("monitor.streams.0.status", "active")
        .equals("monitor.streams.0.playlist_name", "Provider")
        .equals("monitor.streams.0.using_failover", true)
        // Without the shared proxy token (GHSA-q52h-mfg2-rpcm)
        .equals(
            "monitor.streams.0.failover_resolver_url",
            "http://editor.test/api/failover",
        )
        .equals("monitor.streams.0.clients.0.bytes_received", "1.5 KB")
        .equals(
            "monitor.streams.1.stream_id",
            "broadcast:6b1f8a3e-0000-4000-8000-000000000001",
        )
        .equals("monitor.streams.1.title", "Movies 24/7")
        .equals("monitor.total_clients", 1);

    app.post("/m3u-proxy-stream-monitor/failover")
        .acting_as(&alice)
        .json(json!({"stream_id": "abcdef1234567890"}))
        .await
        .assert_redirect();
    // Someone else's stream is left alone
    app.post("/m3u-proxy-stream-monitor/stop")
        .acting_as(&alice)
        .json(json!({"stream_id": "someone-else"}))
        .await
        .assert_redirect();
    app.post("/m3u-proxy-stream-monitor/stop")
        .acting_as(&alice)
        .json(json!({"stream_id": "broadcast:6b1f8a3e-0000-4000-8000-000000000001"}))
        .await
        .assert_redirect();
    assert!(
        !http
            .sent()
            .iter()
            .any(|request| request.url().ends_with("/streams/someone-else"))
    );
    assert!(
        http.sent()
            .iter()
            .any(|request| request.url().ends_with("/streams/abcdef1234567890/failover"))
    );
    let requested: bool = db::table("networks")
        .filter(col("uuid").eq("6b1f8a3e-0000-4000-8000-000000000001"))
        .value("broadcast_requested")
        .await?
        .expect("the network");
    assert!(!requested);

    let bob = user("bob@example.com", json!([])).await?;
    app.get("/m3u-proxy-stream-monitor")
        .acting_as(&bob)
        .await
        .assert_status(403);
    Ok(())
}
