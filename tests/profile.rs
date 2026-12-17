//! The profile (Filament's `EditProfile`): name and email, the password (and the forced change
//! after sign-in), and two-factor authentication over Fortify's routes.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use laravel_fortify::TwoFactorAuthenticatable;

async fn user(email: &str, values: Values) -> laravel::Result<User> {
    let password = laravel::hash::make("secret-password").await?;
    let values = values
        .set("name", "Taylor Otwell")
        .set("email", email)
        .set("password", password.as_str())
        .set("created_at", laravel::now())
        .set("updated_at", laravel::now());
    let id: i64 = db::table("users").insert_get_id(values, "id").await?;
    reload(id).await
}

async fn reload(id: i64) -> laravel::Result<User> {
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

/// The session of a user who confirmed their password just now.
fn password_confirmed() -> serde_json::Value {
    serde_json::json!({ "auth.password_confirmed_at": laravel::now().timestamp().as_second() })
}

#[laravel::test]
async fn the_profile_shows_the_user_and_their_two_factor_state(app: Application) -> laravel::Result<()> {
    let user = user("taylor@example.com", Values::new()).await?;

    app.get("/profile")
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_inertia()
        .component("profile/Edit")
        .equals("user_name", "Taylor Otwell")
        // The page's own props never hide the shared ones (the sidebar's app name)
        .equals("name", "M3U Editor")
        .equals("email", "taylor@example.com")
        .equals("manages_password", true)
        .equals("two_factor.enabled", false)
        .equals("two_factor.pending", false);
    Ok(())
}

#[laravel::test]
async fn oidc_users_have_no_password_to_change(app: Application) -> laravel::Result<()> {
    let user = user("sso@example.com", Values::new().set("oidc_id", "subject-1")).await?;

    app.get("/profile")
        .acting_as(&user)
        .await
        .assert_inertia()
        .equals("manages_password", false);
    app.put("/user/password")
        .acting_as(&user)
        .form([
            ("password", "a-new-password"),
            ("password_confirmation", "a-new-password"),
        ])
        .await
        .assert_forbidden();
    Ok(())
}

#[laravel::test]
async fn the_profile_saves_the_name_and_a_unique_email(app: Application) -> laravel::Result<()> {
    user("taken@example.com", Values::new()).await?;
    let user = user("taylor@example.com", Values::new()).await?;

    app.put("/user/profile-information")
        .acting_as(&user)
        .from("/profile")
        .form([("name", "Taylor"), ("email", "taken@example.com")])
        .await
        .assert_redirect_back_with_errors(&["email"]);
    app.put("/user/profile-information")
        .acting_as(&user)
        .from("/profile")
        .form([("name", "Taylor <b>"), ("email", "<x>@example.com")])
        .await
        .assert_redirect_back_with_errors(&["email"]);
    // Their own email stays theirs
    app.put("/user/profile-information")
        .acting_as(&user)
        .from("/profile")
        .form([("name", "Taylor"), ("email", "taylor@example.com")])
        .await
        .assert_redirect_to("/profile");

    let user = reload(user.id).await?;
    assert_eq!(user.name, "Taylor");
    Ok(())
}

#[laravel::test]
async fn a_new_password_clears_the_forced_change(app: Application) -> laravel::Result<()> {
    let user = user("taylor@example.com", Values::new().set("must_change_password", true)).await?;

    app.get("/")
        .acting_as(&user)
        .await
        .assert_inertia()
        .equals("must_change_password", true);
    app.put("/user/password")
        .acting_as(&user)
        .from("/")
        .form([("password", "Password"), ("password_confirmation", "Password")])
        .await
        .assert_redirect_back_with_errors(&["password"]);
    app.put("/user/password")
        .acting_as(&user)
        .from("/")
        .form([("password", "short"), ("password_confirmation", "short")])
        .await
        .assert_redirect_back_with_errors(&["password"]);
    app.put("/user/password")
        .acting_as(&user)
        .from("/")
        .form([
            ("password", "a-new-password"),
            ("password_confirmation", "a-new-password"),
        ])
        .await
        .assert_redirect_to("/")
        .assert_authenticated_as(&user);

    let user = reload(user.id).await?;
    assert!(!user.must_change_password);
    assert!(
        laravel::hash::check(
            &laravel::hash::Password::from("a-new-password".to_owned()),
            &user.password
        )
        .await
    );
    Ok(())
}

#[laravel::test]
async fn two_factor_setup_needs_the_password_confirmed(app: Application) -> laravel::Result<()> {
    let user = user("taylor@example.com", Values::new()).await?;

    app.post("/user/two-factor-authentication")
        .acting_as(&user)
        .await
        .assert_redirect_to("/user/confirm-password");
    app.get("/user/confirm-password")
        .acting_as(&user)
        .await
        .assert_inertia()
        .component("auth/ConfirmPassword");

    app.post("/user/two-factor-authentication")
        .acting_as(&user)
        .with_session(password_confirmed())
        .from("/profile")
        .await
        .assert_redirect_to("/profile");
    let user = reload(user.id).await?;
    assert!(user.two_factor_secret().is_some());
    assert!(!user.has_enabled_two_factor_authentication());
    app.get("/profile")
        .acting_as(&user)
        .await
        .assert_inertia()
        .equals("two_factor.enabled", false)
        .equals("two_factor.pending", true);

    // A wrong code doesn't confirm it
    app.post("/user/confirmed-two-factor-authentication")
        .acting_as(&user)
        .with_session(password_confirmed())
        .from("/profile")
        .form([("code", "000000")])
        .await
        .assert_redirect_to("/profile");
    assert!(!reload(user.id).await?.has_enabled_two_factor_authentication());

    // Turning it off clears the secret
    app.delete("/user/two-factor-authentication")
        .acting_as(&user)
        .with_session(password_confirmed())
        .from("/profile")
        .await
        .assert_redirect_to("/profile");
    assert!(reload(user.id).await?.two_factor_secret().is_none());
    Ok(())
}

#[laravel::test]
async fn a_moved_panel_secret_is_read_as_confirmed(app: Application) -> laravel::Result<()> {
    let secret = laravel_fortify::Fortify::encrypt("JBSWY3DPEHPK3PXP").await?;
    let user = user(
        "mfa@example.com",
        Values::new()
            .set("two_factor_secret", secret.as_str())
            .set("two_factor_confirmed_at", laravel::now()),
    )
    .await?;

    app.get("/profile")
        .acting_as(&user)
        .await
        .assert_inertia()
        .equals("two_factor.enabled", true);
    let key = app
        .get("/user/two-factor-secret-key")
        .acting_as(&user)
        .with_session(password_confirmed())
        .header("accept", "application/json")
        .await;
    key.assert_ok();
    assert_eq!(key.json()["secretKey"], "JBSWY3DPEHPK3PXP");
    Ok(())
}

#[laravel::test]
async fn the_user_menu_switches_the_language(app: Application) -> laravel::Result<()> {
    let user = user("taylor@example.com", Values::new()).await?;

    app.post("/profile/locale")
        .acting_as(&user)
        .json(serde_json::json!({"locale": "tlh"}))
        .await
        .assert_invalid(&["locale"]);
    app.post("/profile/locale")
        .acting_as(&user)
        .json(serde_json::json!({"locale": "de"}))
        .await
        .assert_redirect();
    let user = reload(user.id).await?;
    assert_eq!(user.locale.as_deref(), Some("de"));
    app.get("/profile")
        .acting_as(&user)
        .await
        .assert_inertia()
        .equals("locale", "de");

    // The pages' own translated text follows the user's language, not the app's
    let lang = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/test-storage/lang");
    std::fs::create_dir_all(&lang)?;
    std::fs::write(lang.join("de.json"), r#"{"Download Queue": "Download-Warteschlange"}"#)?;
    let admin = crate::user(
        "admin@example.com",
        Values::new().set("is_admin", true).set("locale", "de"),
    )
    .await?;
    app.get("/download-queue")
        .acting_as(&admin)
        .await
        .assert_inertia()
        .equals("title", "Download-Warteschlange");
    Ok(())
}
