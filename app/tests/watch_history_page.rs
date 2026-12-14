//! Watch History: shown with watch history tracking on, the user's own sessions with their
//! details, filters, a session's page and the deletes.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use serde_json::json;

async fn user(email: &str) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", false)
                .set("permissions", json!(["use_proxy"]))
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn session(user: &User, values: Values) -> laravel::Result<i64> {
    db::table("stream_watch_sessions")
        .insert_get_id(
            values
                .set("user_id", user.id)
                .set("proxy_stream_id", "stream-1")
                .set("proxy_client_id", "client-1"),
            "id",
        )
        .await
}

#[laravel::test]
async fn watch_history_lists_the_users_sessions(app: Application) -> laravel::Result<()> {
    let bob = user("bob@example.com").await?;
    let eve = user("eve@example.com").await?;

    // Hidden until tracking is on
    app.get("/watch-history").acting_as(&bob).await.assert_forbidden();
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", "proxy_track_watch_history")
                    .set("payload", db::raw!("'true'::json")),
            ],
            ["group", "name"],
            ["payload", "locked"],
        )
        .await?;

    let auth: i64 = db::table("playlist_auths")
        .insert_get_id(
            Values::new()
                .set("name", "Living Room")
                .set("username", "living")
                .set("password", "secret")
                .set("user_id", bob.id),
            "id",
        )
        .await?;
    let episode = session(
        &bob,
        Values::new()
            .set("content_type", "episode")
            .set("title", "The Show")
            .set("episode_title", "Pilot")
            .set("season_number", 2)
            .set("episode_number", 3)
            .set("playlist_auth_id", auth)
            .set("username", "tv-user")
            .set("ip_address", "10.0.0.2")
            .set("user_agent", "TiviMate/4.7 (Android)")
            .set("is_transcoded", true)
            .set(
                "media_info",
                db::raw!("'{{\"resolution\":\"1080p\",\"video_codec\":\"h264\"}}'::json"),
            )
            .set("started_at", "2026-12-01 10:00:00")
            .set("ended_at", "2026-12-01 11:05:00")
            .set("duration_seconds", 3_900)
            .set("end_reason", "disconnected"),
    )
    .await?;
    session(
        &bob,
        Values::new()
            .set("content_type", "live")
            .set("title", "News HD")
            .set("programme_title", "News at Six")
            .set("started_at", "2026-11-30 18:00:00"),
    )
    .await?;
    session(
        &eve,
        Values::new()
            .set("content_type", "vod")
            .set("title", "Movie")
            .set("started_at", "2026-12-01 09:00:00"),
    )
    .await?;

    app.get("/watch-history")
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_inertia()
        .component("watch-history/Index")
        .has_count("table.rows", 2)
        .equals("table.rows.0.cells.title", "The Show")
        .equals("table.rows.0.descriptions.title", "Series · S02E03 · Pilot")
        .equals("table.rows.0.cells.watched_by", "Living Room (tv-user)")
        .equals("table.rows.0.cells.client", "TiviMate · 10.0.0.2")
        .equals("table.rows.0.cells.flags", json!(["Transcoded", "1080p", "H264"]))
        .equals("table.rows.0.cells.duration_seconds", "Watched for 1h 5m")
        .equals("table.rows.1.descriptions.title", "Live TV · On air: News at Six")
        .equals("table.rows.1.cells.flags.0", "Watching now");
    app.get("/watch-history?watching_now=1")
        .acting_as(&bob)
        .await
        .assert_inertia()
        .has_count("table.rows", 1)
        .equals("table.rows.0.cells.title", "News HD");
    // Started between (whole days): Bob's sessions started Dec 1 and Nov 30
    app.get("/watch-history?started_from=2026-12-01")
        .acting_as(&bob)
        .await
        .assert_inertia()
        .has_count("table.rows", 1)
        .equals("table.rows.0.cells.title", "The Show")
        .equals("table.filters.3.kind", "date")
        .equals("table.filters.3.value", "2026-12-01");
    app.get("/watch-history?started_until=2026-11-30&started_from=nonsense")
        .acting_as(&bob)
        .await
        .assert_inertia()
        .has_count("table.rows", 1)
        .equals("table.rows.0.cells.title", "News HD")
        .equals("table.filters.3.value", serde_json::Value::Null);
    app.get("/watch-history?search=Pilot")
        .acting_as(&bob)
        .await
        .assert_inertia()
        .has_count("table.rows", 1);

    app.get(format!("/watch-history/{episode}"))
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_inertia()
        .component("watch-history/Show")
        .equals("sections.2.details.4.value", "The player disconnected");
    app.get(format!("/watch-history/{episode}"))
        .acting_as(&eve)
        .await
        .assert_not_found();

    app.delete(format!("/watch-history/{episode}"))
        .acting_as(&eve)
        .await
        .assert_not_found();
    app.delete(format!("/watch-history/{episode}?to=index"))
        .acting_as(&bob)
        .await
        .assert_redirect_to("/watch-history");
    assert_eq!(
        db::table("stream_watch_sessions")
            .filter(col("user_id").eq(bob.id))
            .count()
            .await?,
        1
    );
    Ok(())
}
