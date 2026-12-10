//! The UI's sign-in settings (`AUTO_LOGIN`, `LOGIN_PATH`, `REDIRECT_GUEST_TO_LOGIN`,
//! `OIDC_ENABLED`), in their own test binary: they're process environment variables, which would
//! change the other UI tests. One test sets them all, in turn, so none of them race.

use app::models::User;
use app::support::php_cache;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;

async fn user(email: &str, two_factor: bool) -> laravel::Result<User> {
    let password = laravel::hash::make("secret-password").await?;
    let mut values = Values::new()
        .set("name", "Taylor Otwell")
        .set("email", email)
        .set("password", password.as_str())
        .set("is_admin", true)
        .set("created_at", laravel::now())
        .set("updated_at", laravel::now());
    if two_factor {
        values = values.set("app_authentication_secret", "encrypted-secret");
    }
    let id: i64 = db::table("users").insert_get_id(values, "id").await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

#[laravel::test]
async fn sign_in_settings(app: Application) -> laravel::Result<()> {
    auto_login(&app).await?;
    hidden_sign_in().await?;
    oidc_signs_in_through_the_panel(&app).await?;
    Ok(())
}

/// `AUTO_LOGIN` signs guests in as the configured user, else the first admin.
async fn auto_login(app: &Application) -> laravel::Result<()> {
    let admin = user("first-admin@example.com", false).await?;
    let configured = user("auto@example.com", false).await?;

    app.get("/").await.assert_redirect_to("/login");

    // SAFETY: only the auto-login middleware reads these, and only this test turns it on
    unsafe {
        std::env::set_var("AUTO_LOGIN", "true");
        std::env::set_var("AUTO_LOGIN_EMAIL", "auto@example.com");
    }
    app.get("/").await.assert_ok().assert_authenticated_as(&configured);

    // Without a user at that email, the first admin
    unsafe { std::env::set_var("AUTO_LOGIN_EMAIL", "nobody@example.com") };
    let signed_in = app.get("/").await;
    unsafe {
        std::env::remove_var("AUTO_LOGIN");
        std::env::remove_var("AUTO_LOGIN_EMAIL");
    }
    signed_in.assert_ok().assert_authenticated_as(&admin);
    Ok(())
}

/// The sign-in page at `LOGIN_PATH`, and guests kept from finding it with
/// `REDIRECT_GUEST_TO_LOGIN` off.
async fn hidden_sign_in() -> laravel::Result<()> {
    // Routes are registered as the application starts, so this one starts its own
    unsafe {
        std::env::set_var("LOGIN_PATH", "/secret-door/");
        std::env::set_var("REDIRECT_GUEST_TO_LOGIN", "false");
    }
    let custom = app::testing::create();
    let page = custom.get("/secret-door").await;
    let not_found = custom.get("/login").await;
    let hidden = custom.get("/").await;
    let hidden_panel_page = custom.get("/playlists").await;
    unsafe { std::env::remove_var("REDIRECT_GUEST_TO_LOGIN") };
    let shown = custom.get("/playlists").await;
    unsafe { std::env::remove_var("LOGIN_PATH") };

    page.assert_ok()
        .assert_inertia()
        .component("auth/Login")
        .equals("action", "/secret-door");
    not_found.assert_not_found();
    hidden.assert_redirect_to("/not-found");
    hidden_panel_page.assert_redirect_to("/not-found");
    shown.assert_redirect_to("/secret-door");
    Ok(())
}

/// With OIDC on, the panel's sign-in page (and its SSO button) signs users in, and the panel
/// hands them back.
async fn oidc_signs_in_through_the_panel(app: &Application) -> laravel::Result<()> {
    let user = user("sso@example.com", false).await?;
    unsafe { std::env::set_var("OIDC_ENABLED", "true") };
    let page = app.get("/login").await;
    unsafe { std::env::remove_var("OIDC_ENABLED") };
    page.assert_redirect_to("/prev/to-ui");

    php_cache::put("ui-handoff-in:sso-token", &serde_json::json!(user.id), 60).await;
    app.get("/handoff/sso-token")
        .await
        .assert_redirect_to("/")
        .assert_authenticated_as(&user);
    assert_eq!(php_cache::get("ui-handoff-in:sso-token").await, None);
    Ok(())
}
