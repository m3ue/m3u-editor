//! The sidebar's count badges, shared with every page: the Download Queue's requests awaiting
//! approval and the items in the Sonarr and Radarr queues, and the Stream Monitor's open streams.
//! They're live: a change pushes the new counts to the user's channel.

use std::time::Duration;

use app::models::User;
use app::support::settings::GeneralSettings;
use laravel::broadcast;
use laravel::crypt;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;

async fn arr(user: &User, kind: &str) -> laravel::Result<i64> {
    db::table("arr_integrations")
        .insert_get_id(
            Values::new()
                .set("name", kind)
                .set("type", kind)
                .set("url", format!("http://{kind}.test"))
                .set("api_key", crypt::encrypt_string("key")?)
                .set("enabled", true)
                .set("user_id", user.id),
            "id",
        )
        .await
}

async fn user(email: &str, admin: bool) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "secret")
                .set("is_admin", admin),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn stream(user_id: i64, client: &str, ended: bool) -> laravel::Result<()> {
    let mut values = Values::new()
        .set("user_id", user_id)
        .set("content_type", "live")
        .set("proxy_stream_id", "stream")
        .set("proxy_client_id", client)
        .set("started_at", laravel::now());
    if ended {
        values = values.set("ended_at", laravel::now());
    }
    db::table("stream_watch_sessions").insert(values).await?;
    Ok(())
}

fn queue_fetches(http: &client::HttpFake) -> usize {
    http.sent()
        .iter()
        .filter(|request| request.url().ends_with("/api/v3/queue/status"))
        .count()
}

#[laravel::test]
async fn the_sidebar_counts_what_is_going_on(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true).await?;
    let bob = user("bob@example.com", false).await?;

    // Nothing going on: no counts at all
    app.get("/")
        .acting_as(&admin)
        .await
        .assert_inertia()
        .equals("nav_badges", json!({}));

    let http = client::fake()
        .with("sonarr.test/api/v3/queue/status", json!({"totalCount": 4}))
        .with("radarr.test/api/v3/queue/status", json!({"totalCount": 2}));
    let sonarr = arr(&admin, "sonarr").await?;
    arr(&admin, "radarr").await?;
    db::table("media_requests")
        .insert(
            Values::new()
                .set("arr_integration_id", sonarr)
                .set("title", "Requested")
                .set("request_type", "series")
                .set("payload", json!({}))
                .set("status", "pending")
                .set("requested_at", laravel::now()),
        )
        .await?;
    for (title, status) in [
        ("Grabbing", "grabbing"),
        ("Stuck", "manual_required"),
        ("Done", "imported"),
    ] {
        db::table("arr_queue_events")
            .insert(
                Values::new()
                    .set("arr_integration_id", sonarr)
                    .set("user_id", admin.id)
                    .set("title", title)
                    .set("event_type", "Grab")
                    .set("status", status)
                    .set("last_event_at", laravel::now()),
            )
            .await?;
    }
    stream(admin.id, "a", false).await?;
    stream(bob.id, "b", false).await?;
    stream(bob.id, "c", true).await?;

    // Before the queues are fetched: the request, the two webhook-recorded downloads underway,
    // and every open stream. The page starts the fetch without waiting on it
    app.get("/").acting_as(&admin).await.assert_inertia().equals(
        "nav_badges",
        json!({"/download-queue": 3, "/m3u-proxy-stream-monitor": 2}),
    );
    for _ in 0..50 {
        if queue_fetches(&http) == 2 {
            break;
        }
        laravel::task::sleep(Duration::from_millis(20)).await;
    }
    laravel::task::sleep(Duration::from_millis(50)).await;

    // Then the request and what both queues hold, fetched at most once a minute
    app.get("/").acting_as(&admin).await.assert_inertia().equals(
        "nav_badges",
        json!({"/download-queue": 7, "/m3u-proxy-stream-monitor": 2}),
    );
    assert_eq!(queue_fetches(&http), 2);

    // The counts are live on the user's own channel
    let page = app.get("/").acting_as(&admin).await.assert_inertia();
    assert_eq!(
        serde_json::to_value(page.page())?["liveProps"]["nav_badges"]["listeners"][0]["channel"],
        json!({"name": format!("App.Models.User.{}", admin.id), "type": "private"})
    );
    Ok(())
}

#[laravel::test]
async fn changes_push_the_new_counts(_app: Application) -> laravel::Result<()> {
    let admin = user("pushed-admin@example.com", true).await?;
    let bob = user("pushed-bob@example.com", false).await?;
    let broadcasts = broadcast::fake();
    db::table("stream_watch_sessions")
        .insert(
            Values::new()
                .set("user_id", bob.id)
                .set("content_type", "live")
                .set("proxy_stream_id", "stream")
                .set("proxy_client_id", "abandoned")
                .set("started_at", laravel::now() - 48.hours()),
        )
        .await?;
    stream(bob.id, "open", false).await?;

    // A stream left open past a day closes, and everyone's counts follow
    let timezone = GeneralSettings::load().await?.timezone();
    assert_eq!(app::proxy::history::close_abandoned(&timezone).await?, 1);
    let pushed = broadcasts.broadcast_named("NavBadgesChanged");
    let to = |user: &User| {
        pushed
            .iter()
            .find(|record| record.channels == [format!("private-App.Models.User.{}", user.id)])
            .map(|record| record.payload["__inertia"]["props"]["nav_badges"].clone())
    };
    assert_eq!(to(&admin), Some(json!({"/m3u-proxy-stream-monitor": 1})));
    // Bob may not use the proxy, so he has no Stream Monitor count
    assert_eq!(to(&bob), Some(json!({})));
    Ok(())
}
