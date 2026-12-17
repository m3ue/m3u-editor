//! Watch Tracking: the user's Trakt, SIMKL and MDBList accounts, their device sign-in, the
//! import and export, disconnect and deletes.

use app::jobs::SyncWatchHistoryIntegration;
use app::models::{User, WatchHistoryIntegration};
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::json;

async fn user(email: &str, permissions: serde_json::Value) -> laravel::Result<User> {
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

async fn integration(id: i64) -> laravel::Result<WatchHistoryIntegration> {
    WatchHistoryIntegration::query()
        .filter(WatchHistoryIntegration::id.eq(id))
        .first()
        .await?
        .or_abort(404)
}

#[laravel::test]
async fn accounts_sign_in_sync_and_disconnect(app: Application) -> laravel::Result<()> {
    let bob = user("bob@example.com", json!(["use_integrations"])).await?;
    let eve = user("eve@example.com", json!(["use_integrations"])).await?;
    let mallory = user("mallory@example.com", json!([])).await?;
    app.get("/watch-history-integrations")
        .acting_as(&mallory)
        .await
        .assert_forbidden();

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

    app.post("/watch-history-integrations")
        .acting_as(&bob)
        .json(json!({"name": "Trakt", "playlist_auths": [auth.to_string()]}))
        .await
        .assert_invalid(&["provider"]);
    let response = app
        .post("/watch-history-integrations")
        .acting_as(&bob)
        .json(json!({
            "provider": "trakt",
            "name": "Trakt",
            "playlist_auths": [auth.to_string()],
            "enabled": true,
            "push_progress": true,
        }))
        .await;
    let id: i64 = db::table("watch_history_integrations")
        .filter(col("user_id").eq(bob.id))
        .value("id")
        .await?
        .or_abort(404)?;
    response.assert_redirect_to(format!("/watch-history-integrations/{id}/connect"));
    assert_eq!(
        db::table("playlist_auth_watch_history_integration")
            .filter(col("watch_history_integration_id").eq(id))
            .count()
            .await?,
        1
    );

    let http = client::fake()
        .with(
            "https://api.trakt.tv/oauth/device/code",
            json!({"device_code": "device-1", "user_code": "ABCD1234", "expires_in": 600, "interval": 5}),
        )
        .with(
            "https://api.trakt.tv/oauth/device/token",
            json!({"access_token": "access-1", "refresh_token": "refresh-1", "expires_in": 3600}),
        )
        .with(
            "https://api.trakt.tv/users/settings",
            json!({"user": {"username": "bobby", "name": "Bob"}}),
        )
        .with("https://api.trakt.tv/oauth/revoke", json!({}));

    app.get(format!("/watch-history-integrations/{id}/connect"))
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_inertia()
        .component("watch-tracking/Connect")
        .equals("title", "Sign in to Trakt")
        .equals("form.values.user_code", "ABCD1234")
        .equals("form.values.verification_url", "https://trakt.tv/activate");
    app.get(format!("/watch-history-integrations/{id}/connect"))
        .acting_as(&eve)
        .await
        .assert_not_found();

    let pending = json!({
        format!("watch_tracking.sign_in.{id}"): {
            "auth": {
                "device_code": "device-1",
                "user_code": "ABCD1234",
                "verification_url": "https://trakt.tv/activate",
                "expires_in": 600,
                "interval": 5,
                "code_verifier": "verifier",
            },
            "expires_at": laravel::now().timestamp().as_second() + 600,
        },
    });
    app.post(format!("/watch-history-integrations/{id}/connect"))
        .acting_as(&bob)
        .with_session(pending)
        .await
        .assert_redirect_to("/watch-history-integrations");
    let signed_in = integration(id).await?;
    assert_eq!(signed_in.account_name.as_deref(), Some("bobby"));
    assert!(signed_in.access_token.is_some_and(|token| token != "access-1"));

    app.get("/watch-history-integrations")
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_inertia()
        .component("watch-tracking/Index")
        .has_count("table.rows", 1)
        .equals("table.rows.0.cells.provider", "Trakt")
        .equals("table.rows.0.cells.account_name", "bobby")
        .equals("table.rows.0.cells.playlist_auths_count", 1)
        .equals("table.rows.0.values.playlist_auth_id", auth.to_string())
        .equals("table.rows.0.overrides.connect.label", "Reconnect");
    app.get("/watch-history-integrations")
        .acting_as(&eve)
        .await
        .assert_inertia()
        .has_count("table.rows", 0);

    let queue = queue::fake().only::<SyncWatchHistoryIntegration>();
    app.post(format!("/watch-history-integrations/{id}/sync"))
        .acting_as(&bob)
        .json(json!({"playlist_auth_id": auth.to_string(), "mode": "export"}))
        .await
        .assert_redirect();
    queue.assert_pushed_where::<SyncWatchHistoryIntegration>(|job| {
        job.integration_id == id && job.playlist_auth_id == auth && job.mode == "export"
    });

    app.post(format!("/watch-history-integrations/{id}/test"))
        .acting_as(&bob)
        .await
        .assert_redirect();

    app.post(format!("/watch-history-integrations/{id}/disconnect"))
        .acting_as(&bob)
        .await
        .assert_redirect();
    let signed_out = integration(id).await?;
    assert!(signed_out.access_token.is_none());
    assert!(signed_out.account_name.is_none());
    http.assert_sent(|request| request.url().ends_with("/oauth/revoke"));

    app.put(format!("/watch-history-integrations/{id}"))
        .acting_as(&bob)
        .json(json!({"name": "Renamed", "playlist_auths": [], "enabled": false}))
        .await
        .assert_redirect();
    let renamed = integration(id).await?;
    assert_eq!(renamed.name, "Renamed");
    assert!(!renamed.enabled);
    assert_eq!(
        db::table("playlist_auth_watch_history_integration")
            .filter(col("watch_history_integration_id").eq(id))
            .count()
            .await?,
        0
    );

    app.delete(format!("/watch-history-integrations/{id}"))
        .acting_as(&eve)
        .await
        .assert_not_found();
    app.delete(format!("/watch-history-integrations/{id}"))
        .acting_as(&bob)
        .await
        .assert_redirect();
    assert_eq!(db::table("watch_history_integrations").count().await?, 0);
    Ok(())
}
