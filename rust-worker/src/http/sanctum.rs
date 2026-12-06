//! Laravel Sanctum's personal access tokens, through the `laravel-sanctum` crate's
//! `PersonalAccessToken` model: `findToken()`, its owner, abilities and expiry, and the
//! `last_used_at` touch a successful authentication makes.
//!
//! The crate's guard isn't used: the editor's routes check expiry against the app timezone's
//! wall clock, keep a malformed token id as the editor's error, and touch `last_used_at` only
//! when the second changed, so this module runs those steps on the crate's model.

use laravel::db::Values;
use laravel::time::Timestamp;
use laravel_sanctum::PersonalAccessToken;
use serde_json::Value;

use crate::models::OutputUser;
use crate::support::app_time;

/// A token whose owner is a user (`$accessToken->tokenable instanceof User`).
pub struct AccessToken {
    pub id: i64,
    pub user_id: i64,
    token: PersonalAccessToken,
}

/// What looking a token up found.
pub enum Lookup {
    Found(Box<AccessToken>),
    /// No such token, a wrong secret, or one a user doesn't own.
    Invalid,
    /// `static::find($id)` with an id Postgres rejects: the editor's error.
    Error,
}

/// `PersonalAccessToken::findToken()`: `{id}|{secret}` by its id (the secret compared by
/// hash), else the whole text by its hash; then its owner, which must be a user.
pub async fn find_token(plain_text: &str) -> laravel::Result<Lookup> {
    // The crate treats an id that isn't an integer as no token; the editor's query fails
    if let Some((id, _)) = plain_text.split_once('|')
        && id.parse::<i64>().is_err()
    {
        return Ok(Lookup::Error);
    }
    let Some(token) = PersonalAccessToken::find_token(plain_text).await? else {
        return Ok(Lookup::Invalid);
    };
    let Some(user) = token.tokenable::<OutputUser>().await? else {
        return Ok(Lookup::Invalid);
    };
    Ok(Lookup::Found(Box::new(AccessToken {
        id: token.id,
        user_id: user.id,
        token,
    })))
}

impl AccessToken {
    /// `$accessToken->can($ability)`: the wildcard or the ability itself. Read from the
    /// decoded JSON rather than the crate's string list, so an object or a mixed array
    /// matches as `in_array()` does.
    pub fn can(&self, ability: &str) -> bool {
        let abilities: Value = self
            .token
            .abilities
            .as_deref()
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or(Value::Null);
        let grants = |granted: &Value| matches!(granted.as_str(), Some(name) if name == "*" || name == ability);
        match &abilities {
            Value::Array(abilities) => abilities.iter().any(grants),
            Value::Object(abilities) => abilities.values().any(grants),
            _ => false,
        }
    }

    /// `$accessToken->expires_at->isPast()` (no `sanctum.expiration` is configured), against
    /// the app timezone's wall clock.
    pub fn expired(&self, wall_clock: Timestamp) -> bool {
        self.token.expires_at.is_some_and(|expires| expires < wall_clock)
    }

    /// `forceFill(['last_used_at' => now()])->save()`: saved only when the second changed.
    pub async fn touch(&self, wall_clock: Timestamp) -> laravel::Result<()> {
        let now = app_time::to_second(wall_clock);
        if self.token.last_used_at == Some(now) {
            return Ok(());
        }
        // `timestamp` columns: the app timezone's wall clock, as a civil date and time
        let stamp = now.to_zoned_datetime(laravel::time::tz::TimeZone::UTC).datetime();
        PersonalAccessToken::query()
            .filter(PersonalAccessToken::id.eq(self.id))
            .update_values(Values::new().set("last_used_at", stamp).set("updated_at", stamp))
            .await?;
        Ok(())
    }
}
