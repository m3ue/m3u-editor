//! The EPG form's SchedulesDirect calls (`SchedulesDirectService`'s account methods): a login
//! with the form's credentials, the countries, a postal code's headends, and the account's
//! lineups, which "Manage SD Lineups" and the delete action remove.

use laravel::http::client;
use laravel::time::{Timestamp, ToSpan};
use serde_json::{Value, json};

use super::client::{
    ACCOUNT_LOCKOUT_MINUTES, LINEUP_NOT_IN_ACCOUNT_CODE, LOGIN_LIMIT_COOLDOWN_HOURS, TOO_MANY_LINEUP_CHANGES_CODE,
    decoded, login_limit_reason, message, object, permanent_login_error_code, permanent_login_error_message,
    resolve_token_expiry, sha256_hex, user_agent,
};
use super::{Client, Reason, SdError};
use crate::models::Epg;
use crate::support::json::{int, to_string, truthy};
use crate::support::url::urlencode;
use crate::support::{app_time, hash, php_cache};

/// `getAccountMaxLineups()`'s fallback, the most accounts allow.
const DEFAULT_MAX_LINEUPS: i64 = 4;

/// A login's token and when it expires.
pub struct Token {
    pub token: String,
    pub expires: Timestamp,
}

impl Client {
    /// `authenticate($username, $password)`: a login with the client's EPG's credentials,
    /// unsaved form values, recording nothing on the account. A token still good for the same
    /// credentials is reused, as the form's actions call this repeatedly.
    pub async fn login(&mut self) -> Result<Token, SdError> {
        let username = self.epg.sd_username.clone().unwrap_or_default();
        let password_hash = hash::sha1(self.epg.sd_password.as_deref().unwrap_or_default());
        let cache_key = format!(
            "sd-token:{}",
            sha256_hex(&format!(
                "{}|{password_hash}",
                username
                    .trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
                    .to_lowercase()
            ))
        );
        let now = app_time::instant();
        if let Some(cached) = php_cache::get(&cache_key).await
            && let Some(token) = cached.get("token").filter(|token| truthy(token)).map(to_string)
            && let Some(expires) = cached.get("expires").map(int)
            && expires > (now + 60.seconds()).as_second()
        {
            self.epg.sd_token = Some(token.clone());
            return Ok(Token {
                token,
                expires: Timestamp::from_second(expires).unwrap_or(now),
            });
        }

        let data = self.post_token(&username, &password_hash).await?;
        if let Some(reason) = login_limit_reason(&data) {
            // `loginCooldownEndsAt()`, though nothing is recorded for a form's login
            let retry_at = match reason {
                Reason::AccountLockout => now + ACCOUNT_LOCKOUT_MINUTES.minutes(),
                _ => now + LOGIN_LIMIT_COOLDOWN_HOURS.hours(),
            };
            return Err(self.rate_limited(retry_at, None, reason));
        }
        if let Some(code) = permanent_login_error_code(&data) {
            return Err(SdError::AuthBlocked {
                message: permanent_login_error_message(code, &data),
                code,
            });
        }
        if data
            .get("code")
            .is_some_and(|code| !code.is_null() && code.as_i64() != Some(0))
        {
            return Err(SdError::failed(format!(
                "Authentication error: {}",
                message(&Value::Object(data.clone()))
            )));
        }
        let token = data.get("token").map(to_string).unwrap_or_default();
        let expires = resolve_token_expiry(&data);
        php_cache::put(
            &cache_key,
            &json!({ "token": token, "expires": expires.as_second() }),
            (expires.as_second() - now.as_second()).max(1),
        )
        .await;
        self.epg.sd_token = Some(token.clone());
        Ok(Token { token, expires })
    }

    /// `getHeadends()`: the headends serving a postal code, each with its lineups.
    pub async fn headends(&mut self, country: &str, postal_code: &str) -> Result<Vec<Value>, SdError> {
        let endpoint = format!(
            "/headends?country={}&postalcode={}",
            urlencode(country),
            urlencode(postal_code)
        );
        Ok(array(self.make_request("GET", &endpoint, &json!([])).await?))
    }

    /// `getUserLineups()`: the lineups on the account.
    pub async fn user_lineups(&mut self) -> Result<Vec<Value>, SdError> {
        let body = self.make_request("GET", "/lineups", &json!([])).await?;
        Ok(array(body.get("lineups").cloned().unwrap_or(Value::Null)))
    }

    /// `getAccountMaxLineups()`: the account's lineup slots, from `/status`.
    pub async fn max_lineups(&mut self) -> i64 {
        match self.make_request("GET", "/status", &json!([])).await {
            Ok(status) => status
                .pointer("/account/maxLineups")
                .filter(|max| !max.is_null())
                .map_or(DEFAULT_MAX_LINEUPS, int),
            Err(_) => DEFAULT_MAX_LINEUPS,
        }
    }

    /// The EPG's stored login, refreshed first when it's missing or expiring
    /// (`authenticateFromEpg()` and `refresh()`).
    async fn ensure_token(&mut self) -> Result<(), SdError> {
        if !self.has_valid_token() {
            self.authenticate().await?;
            self.refresh().await?;
        }
        Ok(())
    }

    /// `getAccountLineupsAsOptions()`: the account's lineups, as "Name - ID (transport)".
    pub async fn account_lineup_options(&mut self) -> Result<Vec<(String, String)>, SdError> {
        self.ensure_token().await?;
        Ok(self
            .user_lineups()
            .await?
            .iter()
            .map(|lineup| {
                let field = |key: &str| lineup.get(key).map(to_string).unwrap_or_default();
                (
                    field("lineup"),
                    format!("{} - {} ({})", field("name"), field("lineup"), field("transport")),
                )
            })
            .collect())
    }

    /// `removeLineupFromEpg()`: a lineup taken off the account (`removeLineup()`, where one
    /// already gone is fine).
    pub async fn remove_lineup(&mut self, lineup_id: &str) -> Result<(), SdError> {
        self.ensure_token().await?;
        match self
            .make_request("DELETE", &format!("/lineups/{lineup_id}"), &json!([]))
            .await
        {
            Ok(_) => Ok(()),
            Err(error) => match error.code() {
                LINEUP_NOT_IN_ACCOUNT_CODE => Ok(()),
                TOO_MANY_LINEUP_CHANGES_CODE => Err(SdError::Failed {
                    message: "You have exceeded the daily limit of 6 lineup changes on your SchedulesDirect account. Please try again tomorrow.".into(),
                    code: TOO_MANY_LINEUP_CHANGES_CODE,
                }),
                _ => Err(error),
            },
        }
    }

    /// `removeConfiguredLineups()`: the EPG's lineups taken off the account, but for those
    /// another of the account's EPGs still uses.
    pub async fn remove_configured_lineups(&mut self) -> Result<(), SdError> {
        let in_use: Vec<String> = Epg::query()
            .filter(
                Epg::schedules_direct_account(self.epg.sd_username.as_deref().unwrap_or_default(), self.epg.user_id)
                    & Epg::id.ne(self.epg.id),
            )
            .get()
            .await?
            .iter()
            .flat_map(Epg::lineup_ids)
            .collect();
        for lineup_id in self.epg.lineup_ids() {
            if !in_use.contains(&lineup_id) {
                self.remove_lineup(&lineup_id).await?;
            }
        }
        Ok(())
    }
}

/// `getCountries()`: SchedulesDirect's countries by region, kept five minutes.
pub async fn countries() -> Result<Value, SdError> {
    const CACHE_KEY: &str = "schedules_direct_countries";
    if let Some(countries) = php_cache::get(CACHE_KEY).await {
        return Ok(countries);
    }
    let response = client::get(Client::url("/available/countries"))
        .header("User-Agent", user_agent())
        .await;
    let countries = match response {
        Ok(response) if !response.failed() => decoded(&response),
        _ => return Err(SdError::failed("Failed to get countries from SchedulesDirect")),
    };
    php_cache::put(CACHE_KEY, &countries, 300).await;
    Ok(countries)
}

/// A decoded list, or none when the body isn't one.
fn array(value: Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items,
        value => object(value).into_values().collect(),
    }
}
