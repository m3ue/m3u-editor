//! Laravel Sanctum's personal access tokens: `PersonalAccessToken::findToken()`, its
//! abilities and expiry, and the `last_used_at` touch a successful authentication makes.

use laravel::db::sqlx::Row as _;
use laravel::time::Timestamp;
use serde_json::Value;

use crate::playlist::output::channels::{self, Sql};

/// A token whose owner is a user (`$accessToken->tokenable instanceof User`).
pub struct AccessToken {
    pub id: i64,
    pub user_id: i64,
    abilities: Value,
    expires_at: Option<Timestamp>,
    last_used_at: Option<Timestamp>,
}

/// What looking a token up found.
pub enum Lookup {
    Found(AccessToken),
    /// No such token, a wrong secret, or one a user doesn't own.
    Invalid,
    /// `static::find($id)` with an id Postgres rejects: the editor's error.
    Error,
}

/// `PersonalAccessToken::findToken()`: `{id}|{secret}` by its id (the secret compared by
/// hash), else the whole text by its hash; then its owner, which must be a user.
pub async fn find_token(plain_text: &str) -> laravel::Result<Lookup> {
    let mut sql = Sql::default();
    sql.push(
        "select t.id, t.token, t.abilities, t.expires_at, t.last_used_at, u.id as user_id from personal_access_tokens t \
         left join users u on t.tokenable_type = 'App\\Models\\User' and u.id = t.tokenable_id where ",
    );
    let secret = match plain_text.split_once('|') {
        Some((id, secret)) => {
            let Ok(id) = id.parse::<i64>() else {
                return Ok(Lookup::Error);
            };
            sql.push("t.id = ").int(id);
            Some(secret)
        }
        None => {
            sql.push("t.token = ").text(sha256(plain_text));
            None
        }
    };
    sql.push(" limit 1");
    let rows = sql.fetch_all().await?;
    let Some(row) = rows.first() else {
        return Ok(Lookup::Invalid);
    };
    if let Some(secret) = secret {
        let stored: String = row.try_get("token")?;
        if stored != sha256(secret) {
            return Ok(Lookup::Invalid);
        }
    }
    let Some(user_id) = row.try_get::<Option<i64>, _>("user_id")? else {
        return Ok(Lookup::Invalid);
    };
    let abilities: Option<String> = row.try_get("abilities")?;
    Ok(Lookup::Found(AccessToken {
        id: row.try_get("id")?,
        user_id,
        abilities: abilities
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(Value::Null),
        expires_at: channels::wall_clock(row, "expires_at")?,
        last_used_at: channels::wall_clock(row, "last_used_at")?,
    }))
}

fn sha256(text: &str) -> String {
    use sha2::Digest as _;
    hex::encode(sha2::Sha256::digest(text.as_bytes()))
}

impl AccessToken {
    /// `$accessToken->can($ability)`: the wildcard or the ability itself.
    pub fn can(&self, ability: &str) -> bool {
        match &self.abilities {
            Value::Array(abilities) => abilities
                .iter()
                .any(|granted| matches!(granted.as_str(), Some("*")) || granted.as_str() == Some(ability)),
            Value::Object(abilities) => abilities
                .values()
                .any(|granted| matches!(granted.as_str(), Some("*")) || granted.as_str() == Some(ability)),
            _ => false,
        }
    }

    /// `$accessToken->expires_at->isPast()` (no `sanctum.expiration` is configured), against
    /// the app timezone's wall clock.
    pub fn expired(&self, wall_clock: Timestamp) -> bool {
        self.expires_at.is_some_and(|expires| expires < wall_clock)
    }

    /// `forceFill(['last_used_at' => now()])->save()`: saved only when the second changed.
    pub async fn touch(&self, wall_clock: Timestamp) -> laravel::Result<()> {
        let now = crate::support::app_time::to_second(wall_clock);
        if self.last_used_at == Some(now) {
            return Ok(());
        }
        let stamp = now
            .to_zoned_datetime(laravel::time::tz::TimeZone::UTC)
            .strftime("%Y-%m-%d %H:%M:%S")
            .to_string();
        let mut sql = Sql::default();
        sql.push("update personal_access_tokens set last_used_at = cast(")
            .text(stamp.clone())
            .push(" as timestamp), updated_at = cast(")
            .text(stamp)
            .push(" as timestamp) where id = ")
            .int(self.id);
        sql.fetch_all().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_like_php() {
        assert_eq!(
            sha256("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
