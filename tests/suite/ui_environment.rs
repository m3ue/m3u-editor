//! The UI's sign-in settings (`AUTO_LOGIN`, `LOGIN_PATH`, `REDIRECT_GUEST_TO_LOGIN`, the
//! `OIDC_*` options), each test on an application started with the variables it needs.

use app::models::User;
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

fn app_with(variables: &[(&str, &str)]) -> Application {
    app::testing::configure().with_envs(variables.iter().copied()).create()
}

fn auto_login_app() -> Application {
    app_with(&[("AUTO_LOGIN", "true"), ("AUTO_LOGIN_EMAIL", "auto@example.com")])
}

fn auto_login_missing_user_app() -> Application {
    app_with(&[("AUTO_LOGIN", "true"), ("AUTO_LOGIN_EMAIL", "nobody@example.com")])
}

#[laravel::test]
async fn guests_sign_in_without_auto_login(app: Application) -> laravel::Result<()> {
    user("first-admin@example.com", false).await?;
    app.get("/").await.assert_redirect_to("/login");
    Ok(())
}

/// `AUTO_LOGIN` signs guests in as the configured user, else the first admin.
#[laravel::test(app = auto_login_app)]
async fn auto_login_signs_in_the_configured_user(app: Application) -> laravel::Result<()> {
    user("first-admin@example.com", false).await?;
    let configured = user("auto@example.com", false).await?;
    app.get("/").await.assert_ok().assert_authenticated_as(&configured);
    Ok(())
}

#[laravel::test(app = auto_login_missing_user_app)]
async fn auto_login_without_that_user_signs_in_the_first_admin(app: Application) -> laravel::Result<()> {
    let admin = user("first-admin@example.com", false).await?;
    user("auto@example.com", false).await?;
    app.get("/").await.assert_ok().assert_authenticated_as(&admin);
    Ok(())
}

fn hidden_sign_in_app() -> Application {
    app_with(&[("LOGIN_PATH", "/secret-door/"), ("REDIRECT_GUEST_TO_LOGIN", "false")])
}

fn custom_sign_in_app() -> Application {
    app_with(&[("LOGIN_PATH", "/secret-door/")])
}

/// The sign-in page at `LOGIN_PATH`, and guests kept from finding it with
/// `REDIRECT_GUEST_TO_LOGIN` off.
#[laravel::test(app = hidden_sign_in_app)]
async fn a_hidden_sign_in_page(app: Application) -> laravel::Result<()> {
    app.get("/secret-door")
        .await
        .assert_ok()
        .assert_inertia()
        .component("auth/Login")
        .equals("action", "/secret-door");
    app.get("/login").await.assert_not_found();
    app.get("/").await.assert_redirect_to("/not-found");
    app.get("/playlists").await.assert_redirect_to("/not-found");
    Ok(())
}

#[laravel::test(app = custom_sign_in_app)]
async fn guests_are_sent_to_the_custom_sign_in_page(app: Application) -> laravel::Result<()> {
    app.get("/playlists").await.assert_redirect_to("/secret-door");
    Ok(())
}

const OIDC: [(&str, &str); 4] = [
    ("OIDC_ENABLED", "true"),
    ("OIDC_CLIENT_ID", "client"),
    ("OIDC_CLIENT_SECRET", "secret"),
    // Unreachable, so discovery fails at once
    ("OIDC_ISSUER_URL", "http://127.0.0.1:1"),
];

fn oidc_app() -> Application {
    app_with(&OIDC)
}

fn oidc_app_with(more: &[(&'static str, &'static str)]) -> Application {
    app_with(&[OIDC.as_slice(), more].concat())
}

fn oidc_custom_button_app() -> Application {
    oidc_app_with(&[("OIDC_HIDE_LOGIN_FORM", "true"), ("OIDC_BUTTON_LABEL", "Company SSO")])
}

fn oidc_auto_redirect_app() -> Application {
    oidc_app_with(&[("OIDC_AUTO_REDIRECT", "true")])
}

fn oidc_without_auto_create_app() -> Application {
    oidc_app_with(&[("OIDC_AUTO_CREATE_USERS", "false")])
}

async fn oidc_user(id: &str) -> laravel::Result<Option<User>> {
    User::query().filter(col("oidc_id").eq(id)).first().await
}

/// `OidcController` off: its routes are a 404, and the sign-in page has no SSO button.
#[laravel::test]
async fn oidc_off(app: Application) -> laravel::Result<()> {
    app.get("/auth/oidc/redirect").await.assert_not_found();
    app.get("/login")
        .await
        .assert_inertia()
        .equals("oidc", serde_json::Value::Null);
    Ok(())
}

/// The sign-in page's SSO button.
#[laravel::test(app = oidc_app)]
async fn oidc_shows_its_button(app: Application) -> laravel::Result<()> {
    app.get("/login")
        .await
        .assert_ok()
        .assert_inertia()
        .component("auth/Login")
        .equals("oidc.label", "Login with SSO")
        .equals("oidc.hide_form", false);
    Ok(())
}

#[laravel::test(app = oidc_custom_button_app)]
async fn oidc_can_hide_the_form_and_relabel_its_button(app: Application) -> laravel::Result<()> {
    app.get("/login")
        .await
        .assert_inertia()
        .equals("oidc.label", "Company SSO")
        .equals("oidc.hide_form", true);
    // `?local` no longer brings it back
    app.get("/login?local")
        .await
        .assert_inertia()
        .equals("oidc.hide_form", true);
    Ok(())
}

/// A hidden form turns password sign-in off, so the default administrator's password can't be
/// posted to it.
#[laravel::test(app = oidc_custom_button_app)]
async fn oidc_hidden_form_refuses_passwords(app: Application) -> laravel::Result<()> {
    user("taylor@example.com", false).await?;
    app.post("/login?local")
        .from("/login?local")
        .form([("login", "taylor@example.com"), ("password", "secret-password")])
        .await
        .assert_redirect_back_with_errors(&["login"])
        .assert_guest();
    Ok(())
}

/// With the form shown, local accounts still sign in beside SSO.
#[laravel::test(app = oidc_app)]
async fn oidc_shown_form_takes_passwords(app: Application) -> laravel::Result<()> {
    let user = user("taylor@example.com", false).await?;
    app.post("/login")
        .form([("login", "taylor@example.com"), ("password", "secret-password")])
        .await
        .assert_redirect_to("/")
        .assert_authenticated_as(&user);
    Ok(())
}

/// Auto-redirect sends the sign-in page to the issuer, unless `?local` or a sign-in error is
/// shown.
#[laravel::test(app = oidc_auto_redirect_app)]
async fn oidc_auto_redirects(app: Application) -> laravel::Result<()> {
    app.get("/login").await.assert_redirect_to("/auth/oidc/redirect");
    app.get("/login?local").await.assert_ok();

    let social = social::fake().denied("oidc");
    let failed = app.get("/auth/oidc/callback").await;
    failed
        .assert_redirect_to("/login")
        .assert_session_has("oidc_error", "Authentication failed. Please try again.");
    drop(social);
    app.get("/login")
        .with_cookies_from(&failed)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("oidc.error", "Authentication failed. Please try again.");
    Ok(())
}

/// The callback finds a user by their identity, email or name (linking it), or creates one,
/// unless the account is linked to another identity.
#[laravel::test(app = oidc_app)]
async fn oidc_signs_in_links_and_creates_users(app: Application) -> laravel::Result<()> {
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

    // A linked identity whose email another account holds signs in, keeping its own email
    let social = social::fake().with(
        "oidc",
        social::User::fake("subject-3").verified_email("linked@example.com"),
    );
    app.get("/auth/oidc/callback")
        .await
        .assert_redirect_to("/")
        .assert_authenticated_as(&created);
    let kept = oidc_user("subject-3").await?.or_abort(404)?;
    assert_eq!(kept.email, "new.person@example.com");
    drop(social);

    // No email, or a failed sign-in
    let social = social::fake().with("oidc", social::User::fake("subject-5"));
    app.get("/auth/oidc/callback")
        .await
        .assert_session_has("oidc_error", "Your SSO account does not have an email address.");
    drop(social);
    let social = social::fake().denied("oidc");
    app.get("/auth/oidc/callback")
        .await
        .assert_redirect_to("/login")
        .assert_session_has("oidc_error", "Authentication failed. Please try again.");
    drop(social);
    Ok(())
}

/// With auto-create off, an unknown identity is turned away.
#[laravel::test(app = oidc_without_auto_create_app)]
async fn oidc_without_auto_create_turns_strangers_away(app: Application) -> laravel::Result<()> {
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
    assert!(oidc_user("subject-4").await?.is_none());
    drop(social);
    Ok(())
}

fn https_app_url_app() -> Application {
    app_with(&[("APP_URL", "https://tv.example.com")])
}

fn http_app_url_app() -> Application {
    app_with(&[("APP_URL", "http://10.0.0.5:36400")])
}

fn secure_cookie_app() -> Application {
    app_with(&[("APP_URL", "http://10.0.0.5:36400"), ("SESSION_SECURE_COOKIE", "true")])
}

/// Whether each cookie the sign-in page sets is HTTPS-only.
async fn secure_cookies(app: &Application, https: bool) -> Vec<bool> {
    let mut request = app.get("/login");
    if https {
        request = request.header("X-Forwarded-Proto", "https");
    }
    let response = request.await;
    response.assert_ok();
    let secure: Vec<bool> = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|cookie| cookie.to_str().unwrap().split("; ").any(|part| part == "Secure"))
        .collect();
    assert_eq!(secure.len(), 2, "the session and the CSRF token");
    secure
}

/// A browser drops an HTTPS-only cookie it's sent over plain HTTP, so signing in at the
/// container's own address would be a CSRF token mismatch.
#[laravel::test(app = https_app_url_app)]
async fn cookies_are_https_only_for_https_visitors_with_an_https_app_url(app: Application) -> laravel::Result<()> {
    assert_eq!(secure_cookies(&app, false).await, [false, false]);
    assert_eq!(secure_cookies(&app, true).await, [true, true]);
    Ok(())
}

#[laravel::test(app = http_app_url_app)]
async fn cookies_are_https_only_for_https_visitors_with_an_http_app_url(app: Application) -> laravel::Result<()> {
    assert_eq!(secure_cookies(&app, false).await, [false, false]);
    assert_eq!(secure_cookies(&app, true).await, [true, true]);
    Ok(())
}

#[laravel::test(app = secure_cookie_app)]
async fn session_secure_cookie_decides_for_every_visitor(app: Application) -> laravel::Result<()> {
    assert_eq!(secure_cookies(&app, false).await, [true, true]);
    Ok(())
}

fn two_megabyte_uploads_app() -> Application {
    app_with(&[("UPLOAD_MAX_MB", "2")])
}

async fn upload(app: &Application, admin: &User, url: &str, field: &str, megabytes: usize) -> u16 {
    let file = laravel::http::client::Attachment::from_data(vec![b'x'; megabytes * 1024 * 1024], "upload.txt");
    app.post(url)
        .acting_as(admin)
        .from(url)
        .attach(field, file)
        .await
        .status()
        .as_u16()
}

/// `UPLOAD_MAX_MB` limits the playlist, EPG and backup files. What's under it reaches the form's
/// own rules, which send this file back.
#[laravel::test(app = two_megabyte_uploads_app)]
async fn upload_max_mb_limits_the_large_uploads(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", false).await?;
    for (url, field) in [
        ("/playlists", "uploads"),
        ("/epgs", "uploads"),
        ("/backups/upload", "backup"),
    ] {
        assert_eq!(upload(&app, &admin, url, field, 2).await, 302, "{url}");
        assert_eq!(upload(&app, &admin, url, field, 4).await, 413, "{url}");
    }
    app.get("/backups")
        .acting_as(&admin)
        .await
        .assert_inertia()
        .equals("table.header_actions.1.fields.0.input.max_megabytes", 2);
    Ok(())
}

/// Without it they take files past the framework's own 16 MB.
#[laravel::test]
async fn large_uploads_are_not_held_to_the_default_form_limit(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", false).await?;
    for (url, field) in [
        ("/playlists", "uploads"),
        ("/epgs", "uploads"),
        ("/backups/upload", "backup"),
    ] {
        assert_eq!(upload(&app, &admin, url, field, 20).await, 302, "{url}");
    }
    // An edit's file is a POST with the method in the form: past the limit, to a record that isn't there
    for url in ["/playlists/1", "/epgs/1"] {
        let file = laravel::http::client::Attachment::from_data(vec![b'x'; 20 * 1024 * 1024], "upload.txt");
        app.post(url)
            .acting_as(&admin)
            .attach("uploads", file)
            .form([("_method", "PUT")])
            .await
            .assert_not_found();
    }
    Ok(())
}
