//! Pairing a TV by code (`/api/device/code`, then `/api/device/token` until it's approved), and the
//! webhook Radarr and Sonarr tell the download queue about their downloads.

use laravel::broadcast;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use serde_json::{Value, json};

fn at(time: &str) -> Timestamp {
    time.parse().expect("a time")
}

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn owner() -> laravel::Result<i64> {
    let user = Values::new()
        .set("name", "owner")
        .set("email", "owner@example.com")
        .set("password", "unused");
    insert("users", user).await
}

/// A pairing's code, and what the TV asks with it.
async fn pair(app: &Application) -> laravel::Result<String> {
    let codes = app.post("/api/device/code").await.assert_ok().json();
    let user_code = codes["user_code"].as_str().expect("a code");
    assert_eq!((user_code.len(), &user_code[4..5]), (9, "-"));
    assert_eq!(
        codes["verification_uri"],
        format!("http://localhost/pdt?code={user_code}")
    );
    assert_eq!((&codes["interval"], &codes["expires_in"]), (&json!(5), &json!(600)));
    Ok(codes["device_code"].as_str().expect("a device code").to_owned())
}

async fn poll(app: &Application, code: &str) -> Value {
    let request = app.post("/api/device/token").json(json!({"device_code": code}));
    request.await.assert_ok().json()
}

async fn decide(code: &str, values: Values) -> laravel::Result<()> {
    db::table("device_authorizations")
        .filter(col("device_code").eq(code))
        .update(values)
        .await?;
    Ok(())
}

#[laravel::test]
async fn a_tv_is_paired_once_approved(app: Application) -> laravel::Result<()> {
    app.travel_to(at("2026-12-02T12:00:00Z"));
    let owner = owner().await?;
    let mut logins = Vec::new();
    for username in ["den", "attic"] {
        let auth = Values::new()
            .set("name", username.to_uppercase())
            .set("username", username)
            .set("password", format!("{username}-secret"))
            .set("user_id", owner);
        logins.push(insert("playlist_auths", auth).await?);
    }

    let code = pair(&app).await?;
    assert_eq!(poll(&app, &code).await, json!({"status": "pending", "interval": 5}));
    // Asked again before its interval, it's to slow down
    assert_eq!(poll(&app, &code).await, json!({"status": "slow_down", "interval": 10}));
    app.travel_to(at("2026-12-02T12:00:11Z"));
    assert_eq!(poll(&app, &code).await, json!({"status": "pending", "interval": 10}));

    // The logins it was granted, handed out once, in the order they were picked
    let granted = Values::new()
        .set("status", "approved")
        .set("playlist_auth_ids", json!([logins[1], logins[0], 999_999]));
    decide(&code, granted).await?;
    assert_eq!(
        poll(&app, &code).await,
        json!({
            "status": "approved",
            "username": "attic",
            "password": "attic-secret",
            "playlists": [
                {"name": "ATTIC", "username": "attic", "password": "attic-secret"},
                {"name": "DEN", "username": "den", "password": "den-secret"},
            ],
        })
    );
    assert_eq!(poll(&app, &code).await, json!({"status": "pending"}));

    let refused = pair(&app).await?;
    decide(&refused, Values::new().set("status", "denied")).await?;
    assert_eq!(poll(&app, &refused).await, json!({"status": "denied"}));
    let late = pair(&app).await?;
    let granted = Values::new()
        .set("status", "approved")
        .set("playlist_auth_id", logins[0]);
    decide(&late, granted).await?;
    app.travel_to(at("2026-12-02T12:10:12Z"));
    assert_eq!(poll(&app, &late).await, json!({"status": "expired"}));
    assert_eq!(db::table("device_authorizations").count().await?, 0);

    app.post("/api/device/token")
        .header("Accept", "application/json")
        .await
        .assert_status(422);
    app::support::settings::GeneralSettings::save(vec![("device_pairing_enabled".into(), json!(false))]).await?;
    app.post("/api/device/code").await.assert_status(404);
    app.post("/api/device/token").await.assert_status(404);
    Ok(())
}

#[laravel::test]
async fn an_arr_apps_downloads_fill_the_queue(app: Application) -> laravel::Result<()> {
    let broadcasts = broadcast::fake();
    let owner = owner().await?;
    let integration = insert(
        "arr_integrations",
        Values::new()
            .set("name", "Movies")
            .set("type", "radarr")
            .set("url", "http://radarr.example")
            .set("api_key", "unused")
            .set("webhook_secret", "hook-secret")
            .set("user_id", owner),
    )
    .await?;
    let told = |secret: &str, body: Value| {
        let request = app.post(format!("/api/webhooks/arr/{secret}")).json(body);
        async move { request.await.status().as_u16() }
    };
    let queue = || {
        db::table("arr_queue_events")
            .select(["title", "status", "quality", "progress"])
            .filter(col("arr_integration_id").eq(integration) & col("user_id").eq(owner))
            .get::<(String, String, Option<String>, i16)>()
    };
    let movie = json!({"title": "Heat", "tmdbId": 949});
    let added = json!({"eventType": "MovieAdded", "movie": movie});
    assert_eq!(told("wrong", added.clone()).await, 404);
    assert_eq!(told("hook-secret", json!({"eventType": "Test"})).await, 204);
    assert!(broadcasts.broadcast_named("queue.updated").is_empty());

    // One row a movie: monitored, then downloading, then imported
    for _ in 0..2 {
        assert_eq!(told("hook-secret", added.clone()).await, 204);
        assert_eq!(queue().await?, [("Heat".to_owned(), "monitored".to_owned(), None, 0)]);
    }
    let grabbed = json!({
        "eventType": "Grab",
        "movie": movie,
        "downloadId": "abc",
        "release": {"releaseTitle": "Heat.1995.2160p", "size": 100, "quality": {"quality": {"name": "Bluray-2160p"}}},
    });
    assert_eq!(told("hook-secret", grabbed).await, 204);
    let quality = Some("Bluray-2160p".to_owned());
    assert_eq!(
        queue().await?,
        [("Heat".to_owned(), "grabbing".to_owned(), quality.clone(), 0)]
    );
    let imported = json!({
        "eventType": "Download",
        "movie": movie,
        "downloadId": "abc",
        "movieFile": {"quality": {"quality": {"name": "Bluray-2160p"}}},
    });
    assert_eq!(told("hook-secret", imported).await, 204);
    assert_eq!(
        queue().await?,
        [("Heat".to_owned(), "imported".to_owned(), quality, 100)]
    );
    // Each told to its owner's open queue
    let updates = broadcasts.broadcast_named("queue.updated");
    assert_eq!(updates.len(), 4);
    assert_eq!(updates[0].channels, [format!("private-arr-queue.{owner}")]);
    Ok(())
}
