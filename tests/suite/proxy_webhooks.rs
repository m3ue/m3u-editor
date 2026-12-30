//! The proxy's webhooks: who may post them, and the watch history they keep, a session for each
//! player on a stream from its connecting to its leaving.

use app::support::settings::GeneralSettings;
use laravel::db::{self, Values, col};
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use laravel::time::{Timestamp, ToSpan};
use serde_json::{Value, json};

fn now() -> Timestamp {
    "2026-12-20T12:00:00Z".parse().expect("a time")
}

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

fn app_with_proxy_token() -> Application {
    app::testing::configure()
        .with_env("M3U_PROXY_TOKEN", "proxy-token")
        .create()
}

async fn post(app: &Application, event: &str, stream: &str, data: Value) -> TestResponse {
    app.post("/api/m3u-proxy/webhooks")
        .header("X-API-Token", "proxy-token")
        .json(json!({ "event_type": event, "stream_id": stream, "data": data }))
        .await
}

/// A session as it was left: who watched what, how it ended, its length and its bytes.
type Session = (String, Option<String>, Option<String>, Option<i32>, Option<i64>);

async fn sessions() -> laravel::Result<Vec<Session>> {
    db::table("stream_watch_sessions")
        .select([
            "proxy_client_id",
            "title",
            "end_reason",
            "duration_seconds",
            "bytes_served",
        ])
        .order_by(col("id").asc())
        .get()
        .await
}

#[laravel::test(app = app_with_proxy_token)]
async fn a_webhook_needs_the_proxys_token(app: Application) -> laravel::Result<()> {
    let event = json!({ "event_type": "stream_stopped", "stream_id": "s1", "data": {} });
    for token in [None, Some("other")] {
        let request = app.post("/api/m3u-proxy/webhooks").json(event.clone());
        match token {
            Some(token) => request.header("X-API-Token", token),
            None => request,
        }
        .await
        .assert_status(401);
    }
    post(&app, "stream_stopped", "s1", json!({}))
        .await
        .assert_ok()
        .assert_exact_json(json!({ "status": "ok" }));
    Ok(())
}

#[laravel::test]
async fn no_webhook_is_taken_without_a_token_to_check(app: Application) -> laravel::Result<()> {
    post(&app, "stream_stopped", "s1", json!({})).await.assert_status(401);
    Ok(())
}

#[laravel::test(app = app_with_proxy_token)]
async fn records_who_watched_what(app: Application) -> laravel::Result<()> {
    app.travel_to(now());
    let owner = insert(
        "users",
        Values::new()
            .set("name", "owner")
            .set("email", "owner@example.com")
            .set("password", "unused"),
    )
    .await?;
    let uuid = laravel::str::uuid().to_string();
    let playlist = insert(
        "playlists",
        Values::new()
            .set("name", "Provider")
            .set("uuid", uuid.as_str())
            .set("user_id", owner),
    )
    .await?;
    let auth = insert(
        "playlist_auths",
        Values::new()
            .set("name", "Den")
            .set("username", "den")
            .set("password", "secret")
            .set("user_id", owner),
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
    let film = insert(
        "channels",
        Values::new()
            .set("title", "Film")
            .set("name", "film.mkv")
            .set("is_vod", true)
            .set("year", "1999")
            .set("user_id", owner)
            .set("playlist_id", playlist),
    )
    .await?;
    let connected = |client: &str, bytes: i64| {
        json!({
            "client_id": client,
            "username": "den",
            "ip_address": "192.0.2.1",
            "user_agent": "Player/1.0",
            "bytes_served": bytes,
            "metadata": { "type": "channel", "id": film, "playlist_uuid": uuid, "transcoding": "true" },
        })
    };

    // Off by default
    post(&app, "client_connected", "s1", connected("tv", 0))
        .await
        .assert_ok();
    assert_eq!(sessions().await?, []);
    GeneralSettings::save(vec![("proxy_track_watch_history".into(), json!(true))]).await?;

    post(&app, "client_connected", "s1", connected("tv", 10))
        .await
        .assert_ok();
    type Watched = (
        i64,
        String,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i16>,
        Option<String>,
        bool,
    );
    let session: Option<Watched> = db::table("stream_watch_sessions")
        .select([
            "user_id",
            "content_type",
            "channel_id",
            "playlist_id",
            "playlist_auth_id",
            "year",
            "ip_address",
            "is_transcoded",
        ])
        .first()
        .await?;
    assert_eq!(
        session,
        Some((
            owner,
            "vod".into(),
            Some(film),
            Some(playlist),
            Some(auth),
            Some(1999),
            Some("192.0.2.1".into()),
            true,
        ))
    );
    // The same player again is the same session; others have their own
    app.travel_to(now() + 5.minutes());
    post(&app, "client_connected", "s1", connected("tv", 500))
        .await
        .assert_ok();
    post(&app, "client_connected", "s1", connected("phone", 0))
        .await
        .assert_ok();
    post(&app, "client_connected", "s1", connected("tablet", 7))
        .await
        .assert_ok();
    // A recording's or a network's stream isn't history, nor is a channel that's gone
    for metadata in [
        json!({ "type": "network", "id": 1 }),
        json!({ "type": "channel", "id": 999_999 }),
    ] {
        post(
            &app,
            "client_connected",
            "s2",
            json!({ "client_id": "tv", "metadata": metadata }),
        )
        .await
        .assert_ok();
    }

    app.travel_to(now() + 30.minutes());
    post(
        &app,
        "client_disconnected",
        "s1",
        json!({ "client_id": "tv", "bytes_served": 9000 }),
    )
    .await
    .assert_ok();
    // Reported under a related stream's id
    post(&app, "client_disconnected", "s1-hls", json!({ "client_id": "phone" }))
        .await
        .assert_ok();
    app.travel_to(now() + 35.minutes());
    post(&app, "stream_stopped", "s1", json!({})).await.assert_ok();
    let film = Some("Film".to_owned());
    let left = Some("disconnected".to_owned());
    assert_eq!(
        sessions().await?,
        [
            ("tv".into(), film.clone(), left.clone(), Some(1800), Some(9000)),
            ("phone".into(), film.clone(), left, Some(1500), Some(0)),
            (
                "tablet".into(),
                film,
                Some("stream_stopped".into()),
                Some(1800),
                Some(7)
            ),
        ]
    );
    Ok(())
}
