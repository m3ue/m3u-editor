//! Getting a user back into their account from the container: `app:reset-password` and
//! `app:disable-mfa`, and a new install's first administrator, `app:create-default-admin`.

use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;

async fn user(email: &str) -> laravel::Result<i64> {
    let password = laravel::hash::make("old-password").await?;
    db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", password.as_str())
                .set("must_change_password", true)
                .set("two_factor_secret", "encrypted-secret")
                .set("two_factor_recovery_codes", "encrypted-codes")
                .set("two_factor_confirmed_at", laravel::now()),
            "id",
        )
        .await
}

async fn password_hash(id: i64) -> laravel::Result<String> {
    db::table("users")
        .filter(col("id").eq(id))
        .value("password")
        .await?
        .or_abort(404)
}

#[laravel::test]
async fn resets_the_picked_users_password(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;

    app.command("app:reset-password")
        .expects_choice("Select a user to reset the password for:", bob)
        .expects_password("Enter the new password", "new-password")
        .await
        .assert_successful()
        .assert_error_output_contains("Password reset for \"bob@example.com\"");

    assert!(laravel::hash::check("new-password", password_hash(bob).await?).await);
    assert!(laravel::hash::check("old-password", password_hash(alice).await?).await);
    app.assert_database_has("users", json!({ "id": bob, "must_change_password": false }))
        .await;
    Ok(())
}

#[laravel::test]
async fn disables_the_only_users_two_factor_authentication(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;

    app.command("app:disable-mfa")
        .await
        .assert_successful()
        .assert_error_output_contains("Two-factor authentication disabled for \"alice@example.com\"");

    app.assert_database_has(
        "users",
        json!({
            "id": alice,
            "two_factor_secret": null,
            "two_factor_recovery_codes": null,
            "two_factor_confirmed_at": null,
        }),
    )
    .await;
    Ok(())
}

#[laravel::test]
async fn a_new_install_gets_the_default_administrator_once(app: Application) -> laravel::Result<()> {
    app.command("app:create-default-admin").await.assert_successful();
    let admin: i64 = db::table("users")
        .filter(col("name").eq("admin"))
        .value("id")
        .await?
        .or_abort(404)?;
    app.assert_database_has(
        "users",
        json!({ "id": admin, "email": "admin@test.com", "is_admin": true, "must_change_password": true }),
    )
    .await;
    assert!(laravel::hash::check("admin", password_hash(admin).await?).await);

    // Never again once there are users
    db::table("users").filter(col("id").eq(admin)).delete().await?;
    user("alice@example.com").await?;
    app.command("app:create-default-admin").await.assert_successful();
    app.assert_database_missing("users", json!({ "name": "admin" })).await;
    Ok(())
}

#[laravel::test]
async fn flags_the_default_administrator_while_the_password_is_still_admin(app: Application) -> laravel::Result<()> {
    let password = laravel::hash::make("admin").await?;
    let admin: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "admin")
                .set("email", "admin@test.com")
                .set("password", password.as_str())
                .set("is_admin", true),
            "id",
        )
        .await?;
    app.command("app:create-default-admin").await.assert_successful();
    app.assert_database_has("users", json!({ "id": admin, "must_change_password": true }))
        .await;

    // A changed password is left alone
    let changed = laravel::hash::make("a-better-password").await?;
    db::table("users")
        .filter(col("id").eq(admin))
        .update(
            Values::new()
                .set("password", changed.as_str())
                .set("must_change_password", false),
        )
        .await?;
    app.command("app:create-default-admin").await.assert_successful();
    app.assert_database_has("users", json!({ "id": admin, "must_change_password": false }))
        .await;

    // As is one linked to OIDC, whose password goes unused
    db::table("users")
        .filter(col("id").eq(admin))
        .update(
            Values::new()
                .set("password", password.as_str())
                .set("oidc_id", "sso-subject"),
        )
        .await?;
    app.command("app:create-default-admin").await.assert_successful();
    app.assert_database_has("users", json!({ "id": admin, "must_change_password": false }))
        .await;
    Ok(())
}
