//! The commands that get a user back into their account: `app:reset-password` and
//! `app:disable-mfa`, run in the container with `m3ue` when no one can sign in, and
//! `app:create-default-admin`, the first administrator the container makes at boot.

use laravel::console::{Choice, Console, command};
use laravel::db::{self, Values, col};
use laravel::hash::Password;
use laravel::model::update;
use laravel::time::Timestamp;

use crate::http::handlers::ui::admin::users;
use crate::models::User;

/// Set a new password for a user.
#[command("app:reset-password")]
pub async fn reset_password(console: &mut Console) -> laravel::Result<()> {
    let Some(mut user) = pick(console, "Select a user to reset the password for:").await? else {
        return Ok(());
    };
    let password = console.password("Enter the new password").required(true).await?;
    update!(user {
        password: &Password::from(password),
        must_change_password: false,
    })
    .await?;
    users::stamp(user.id, false).await?;
    console.info(format!("Password reset for \"{}\" ({}).", user.name, user.email));
    Ok(())
}

/// Turn off a user's two-factor authentication, so they sign in with their password alone.
#[command("app:disable-mfa")]
pub async fn disable_mfa(console: &mut Console) -> laravel::Result<()> {
    let Some(user) = pick(console, "Select a user to disable two-factor authentication for:").await? else {
        return Ok(());
    };
    db::table("users")
        .filter(col("id").eq(user.id))
        .update(
            Values::new()
                .set("two_factor_secret", None::<String>)
                .set("two_factor_recovery_codes", None::<String>)
                .set("two_factor_confirmed_at", None::<Timestamp>)
                .set("app_authentication_secret", None::<String>)
                .set("app_authentication_recovery_codes", None::<String>),
        )
        .await?;
    console.info(format!(
        "Two-factor authentication disabled for \"{}\" ({}).",
        user.name, user.email
    ));
    Ok(())
}

/// The first administrator of a new install, as PHP's `create_admin_user` and
/// `add_is_admin_to_users_table` migrations made it: `admin` (`admin@test.com`, password
/// `admin`), who must choose a new password after signing in. Only while there are no users, so
/// it never makes one on an install in use. There, it flags the default administrator while the
/// password is still `admin`, as `add_must_change_password_to_users_table` did.
#[command("app:create-default-admin")]
pub async fn create_default_admin(console: &mut Console) -> laravel::Result<()> {
    if User::query().exists().await? {
        return flag_default_password().await;
    }
    let password = laravel::hash::make("admin").await?;
    db::table("users")
        .insert(
            Values::new()
                .set("name", "admin")
                .set("email", "admin@test.com")
                .set("password", password.as_str())
                .set("is_admin", true)
                .set("must_change_password", true)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
        )
        .await?;
    console.info("Created the default administrator \"admin\" (admin@test.com, password \"admin\").");
    Ok(())
}

/// Flags `admin@test.com` to change its password while it's still `admin`, unless it signs in
/// with OIDC, which leaves the password unused.
async fn flag_default_password() -> laravel::Result<()> {
    let Some(mut admin) = User::query()
        .filter(User::email.eq("admin@test.com"))
        .filter(User::must_change_password.eq(false))
        .filter(User::oidc_id.is_null())
        .first()
        .await?
    else {
        return Ok(());
    };
    if laravel::hash::check("admin", admin.password.as_str()).await {
        update!(admin {
            must_change_password: true
        })
        .await?;
    }
    Ok(())
}

/// The only user, else the one picked from a menu of every user (`None` when there are none).
async fn pick(console: &mut Console, question: &str) -> laravel::Result<Option<User>> {
    let mut accounts = User::query().order_by(User::id.asc()).get().await?;
    if accounts.len() <= 1 {
        if accounts.is_empty() {
            console.info("No users found.");
        }
        return Ok(accounts.pop());
    }
    let choices: Vec<Choice<i64>> = accounts
        .iter()
        .map(|user| Choice::new(user.id, format!("{} ({})", user.name, user.email)))
        .collect();
    let id = console.choice(question, choices).await?;
    Ok(accounts.into_iter().find(|user| user.id == id))
}
