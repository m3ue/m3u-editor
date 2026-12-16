//! The commands that get a user back into their account: `app:reset-password` and
//! `app:disable-mfa`, run in the container with `m3ue` when no one can sign in.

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
