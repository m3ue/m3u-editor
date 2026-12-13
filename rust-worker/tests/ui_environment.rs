//! The UI's sign-in settings (`AUTO_LOGIN`, `LOGIN_PATH`, `REDIRECT_GUEST_TO_LOGIN`,
//! the `OIDC_*` options), in their own test binary: they're process environment variables, which would
//! change the other UI tests. One test sets them all, in turn, so none of them race.

use app::models::User;
use app::support::php_cache;
use laravel::auth::social;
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
    panel_handoff(&app).await?;
    oidc_sign_in(&app).await?;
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

/// The panel hands a signed-in user over to the UI.
async fn panel_handoff(app: &Application) -> laravel::Result<()> {
    let user = user("handoff@example.com", false).await?;
    php_cache::put("ui-handoff-in:sso-token", &serde_json::json!(user.id), 60).await;
    app.get("/handoff/sso-token")
        .await
        .assert_redirect_to("/")
        .assert_authenticated_as(&user);
    assert_eq!(php_cache::get("ui-handoff-in:sso-token").await, None);
    Ok(())
}

fn set(name: &str, value: &str) {
    // SAFETY: this test binary's one test sets the variables in turn
    unsafe { std::env::set_var(name, value) };
}

fn unset(name: &str) {
    unsafe { std::env::remove_var(name) };
}

async fn oidc_user(id: &str) -> laravel::Result<Option<User>> {
    User::query().filter(col("oidc_id").eq(id)).first().await
}

/// `OidcController` and the sign-in page's SSO button: off, the routes are a 404; on, the
/// callback finds a user by their identity, email or name (linking it), or creates one, unless
/// the account is linked to another identity or auto-create is off.
async fn oidc_sign_in(app: &Application) -> laravel::Result<()> {
    app.get("/auth/oidc/redirect").await.assert_not_found();
    app.get("/login")
        .await
        .assert_inertia()
        .equals("oidc", serde_json::Value::Null);

    set("OIDC_ENABLED", "true");
    set("OIDC_CLIENT_ID", "client");
    set("OIDC_CLIENT_SECRET", "secret");
    // Unreachable, so discovery fails at once
    set("OIDC_ISSUER_URL", "http://127.0.0.1:1");

    app.get("/login")
        .await
        .assert_ok()
        .assert_inertia()
        .component("auth/Login")
        .equals("oidc.label", "Login with SSO")
        .equals("oidc.hide_form", false);
    set("OIDC_HIDE_LOGIN_FORM", "true");
    set("OIDC_BUTTON_LABEL", "Company SSO");
    app.get("/login")
        .await
        .assert_inertia()
        .equals("oidc.label", "Company SSO")
        .equals("oidc.hide_form", true);
    app.get("/login?local")
        .await
        .assert_inertia()
        .equals("oidc.hide_form", false);
    set("OIDC_AUTO_REDIRECT", "true");
    app.get("/login").await.assert_redirect_to("/auth/oidc/redirect");
    app.get("/login?local").await.assert_ok();
    unset("OIDC_AUTO_REDIRECT");
    unset("OIDC_HIDE_LOGIN_FORM");
    unset("OIDC_BUTTON_LABEL");

    // Linked by email, keeping the name
    let existing = user("linked@example.com", false).await?;
    let social = social::fake().with(
        "oidc",
        social::User::fake("subject-1")
            .name("Someone Else")
            .verified_email("linked@example.com"),
    );
    app.get("/auth/oidc/callback")
        .await
        .assert_redirect_to("/")
        .assert_authenticated_as(&existing);
    let linked = oidc_user("subject-1").await?.or_abort(404)?;
    assert_eq!((linked.id, linked.name.as_str()), (existing.id, "Taylor Otwell"));
    drop(social);

    // Another identity with that email is turned away
    let social = social::fake().with(
        "oidc",
        social::User::fake("subject-2").verified_email("linked@example.com"),
    );
    app.get("/auth/oidc/callback")
        .await
        .assert_redirect_to("/login")
        .assert_session_has(
            "oidc_error",
            "This account is already linked to a different SSO identity. Contact your administrator.",
        )
        .assert_guest();
    drop(social);

    // A new identity is created, named from the email without a name
    let social = social::fake().with(
        "oidc",
        social::User::fake("subject-3").verified_email("new.person@example.com"),
    );
    app.get("/auth/oidc/callback").await.assert_redirect_to("/");
    let created = oidc_user("subject-3").await?.or_abort(404)?;
    assert_eq!(
        (created.name.as_str(), created.email.as_str(), created.is_admin),
        ("new.person", "new.person@example.com", false)
    );
    drop(social);

    // Unless auto-create is off
    set("OIDC_AUTO_CREATE_USERS", "false");
    let social = social::fake().with(
        "oidc",
        social::User::fake("subject-4").verified_email("stranger@example.com"),
    );
    app.get("/auth/oidc/callback")
        .await
        .assert_redirect_to("/login")
        .assert_session_has(
            "oidc_error",
            "No account found for this email. Contact your administrator.",
        );
    unset("OIDC_AUTO_CREATE_USERS");
    assert!(oidc_user("subject-4").await?.is_none());
    drop(social);

    // No email, or a failed sign-in
    let social = social::fake().with("oidc", social::User::fake("subject-5"));
    app.get("/auth/oidc/callback")
        .await
        .assert_session_has("oidc_error", "Your SSO account does not have an email address.");
    drop(social);
    let social = social::fake().denied("oidc");
    let failed = app.get("/auth/oidc/callback").await;
    failed
        .assert_redirect_to("/login")
        .assert_session_has("oidc_error", "Authentication failed. Please try again.");
    drop(social);

    // The error shows on the page, which then doesn't redirect
    set("OIDC_AUTO_REDIRECT", "true");
    app.get("/login")
        .with_cookies_from(&failed)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("oidc.error", "Authentication failed. Please try again.");

    for name in [
        "OIDC_AUTO_REDIRECT",
        "OIDC_ENABLED",
        "OIDC_CLIENT_ID",
        "OIDC_CLIENT_SECRET",
        "OIDC_ISSUER_URL",
    ] {
        unset(name);
    }
    Ok(())
}
