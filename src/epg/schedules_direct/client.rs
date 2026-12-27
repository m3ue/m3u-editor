//! `SchedulesDirectService`'s requests and logins for one EPG: `makeRequest()`, and the
//! single-flight `authenticateFromEpg()` with the per-account token reuse, login cooldowns,
//! backoff and permanent blocks the editor's lineup forms share.

use laravel::db::{Condition, Values, col};
use laravel::http::client::{self, Error as HttpError, Response};
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use laravel::time::{Timestamp, ToSpan};
use serde_json::{Map, Value, json};

use super::{RateLimit, Reason, SdError};
use crate::models::Epg;
use crate::playlist::sync_reset;
use crate::support::json::{int, is_numeric, to_string, truthy};
use crate::support::php_cache::CacheLock;
use crate::support::{app_time, hash};

const BASE_URL: &str = "https://json.schedulesdirect.org";
const API_VERSION: &str = "20141201";

/// The account isn't enabled for debug routing: debug mode must go, or the user is blocked.
const DEBUG_NOT_ENABLED_CODE: i64 = 2055;
pub(super) const LINEUP_ALREADY_IN_ACCOUNT_CODE: i64 = 2101;
pub(super) const MAX_LINEUPS_CODE: i64 = 2102;
pub(super) const LINEUP_NOT_IN_ACCOUNT_CODE: i64 = 2104;
pub(super) const TOO_MANY_LINEUP_CHANGES_CODE: i64 = 2107;
const TOKEN_EXPIRED_CODE: i64 = 4006;
const TOO_MANY_LOGINS_CODE: i64 = 4009;
const TOO_MANY_UNIQUE_IPS_CODE: i64 = 4010;
const ACCOUNT_EXPIRED_CODE: i64 = 4001;
const INVALID_HASH_CODE: i64 = 4002;
const INVALID_USER_CODE: i64 = 4003;
const JSON_ACCESS_DISABLED_CODE: i64 = 4005;
const APPLICATION_DISABLED_CODE: i64 = 4007;
const ACCOUNT_INACTIVE_CODE: i64 = 4008;
const ACCOUNT_LOCKOUT_CODE: i64 = 4004;

const PERMANENT_LOGIN_ERRORS: [(i64, &str); 6] = [
    (ACCOUNT_EXPIRED_CODE, "ACCOUNT_EXPIRED"),
    (INVALID_HASH_CODE, "INVALID_HASH"),
    (INVALID_USER_CODE, "INVALID_USER"),
    (JSON_ACCESS_DISABLED_CODE, "JSON_ACCOUNT_ACCESS_DISABLED"),
    (APPLICATION_DISABLED_CODE, "APPLICATION_DISABLED"),
    (ACCOUNT_INACTIVE_CODE, "ACCOUNT_INACTIVE"),
];

/// Rejections of one EPG's credentials rather than the account's, so they only block the
/// rows sending the same password.
const CREDENTIAL_LOGIN_ERRORS: [i64; 2] = [INVALID_HASH_CODE, INVALID_USER_CODE];

pub(super) const ACCOUNT_LOCKOUT_MINUTES: i64 = 15;
/// SchedulesDirect counts its login limits over a rolling 24 hours.
pub(super) const LOGIN_LIMIT_COOLDOWN_HOURS: i64 = 24;
const BACKOFF_MAX_MINUTES: i64 = 60;
/// Taken off the provider's token expiry, so a token never lapses in flight.
const TOKEN_EXPIRY_SKEW_SECONDS: i64 = 60;
const TOKEN_HTTP_TIMEOUT_SECONDS: i64 = 45;
const AUTH_LOCK_SECONDS: u64 = 30;
const AUTH_LOCK_WAIT_SECONDS: u64 = 25;
const SCHEDULES_TIMEOUT: i64 = 240;
const DEFAULT_TIMEOUT: i64 = 60;

/// The service with its `$currentEpg`.
pub struct Client {
    pub(super) epg: Epg,
    pub(super) timezone: TimeZone,
    user_agent: String,
    /// When the sync was queued (`microtime(true)`): a reset since then stops it.
    queued_at: Option<f64>,
}

impl Client {
    pub fn new(epg: Epg, timezone: TimeZone) -> Self {
        Self {
            epg,
            timezone,
            user_agent: user_agent(),
            queued_at: None,
        }
    }

    /// Stops the sync once the EPG is reset after `queued_at` (`microtime(true)`).
    pub fn queued_at(mut self, queued_at: f64) -> Self {
        self.queued_at = Some(queued_at);
        self
    }

    pub(super) async fn was_reset(&self) -> Result<bool, SdError> {
        match self.queued_at {
            Some(queued_at) => Ok(sync_reset::was_reset("Epg", self.epg.id, queued_at).await?),
            None => Ok(false),
        }
    }

    pub(super) async fn stop_if_reset(&self) -> Result<(), SdError> {
        if self.was_reset().await? {
            return Err(SdError::Reset);
        }
        Ok(())
    }

    pub(super) fn url(endpoint: &str) -> String {
        format!("{BASE_URL}/{API_VERSION}{endpoint}")
    }

    /// `$epg->refresh()`.
    pub(super) async fn refresh(&mut self) -> Result<(), SdError> {
        self.epg = Epg::find(self.epg.id)
            .await?
            .ok_or_else(|| SdError::failed("The EPG no longer exists"))?;
        Ok(())
    }

    pub(super) fn token(&self) -> Option<String> {
        self.epg.sd_token.clone()
    }

    /// A timestamp column's wall clock as an instant.
    fn instant(&self, column: DateTime) -> Option<Timestamp> {
        column
            .to_zoned_datetime(self.timezone.clone())
            .ok()
            .map(|zoned| zoned.timestamp())
    }

    pub(super) fn column(&self, at: Timestamp) -> DateTime {
        app_time::column(at, &self.timezone)
    }

    fn now_column(&self) -> DateTime {
        self.column(app_time::instant())
    }

    /// `hasValidSchedulesDirectToken()`: a token good for at least another minute.
    pub(super) fn has_valid_token(&self) -> bool {
        token_valid(&self.epg, &self.timezone)
    }

    /// `buildHeaders()`: the debug route while the EPG asks for it.
    pub(super) fn headers(&self, token: Option<&str>) -> Vec<(&'static str, String)> {
        let mut headers = vec![("User-Agent", self.user_agent.clone())];
        if let Some(token) = token.filter(|token| !token.is_empty() && *token != "0") {
            headers.push(("token", token.to_owned()));
        }
        if self.epg.sd_debug {
            headers.push(("RouteTo", "debug".into()));
            tracing::debug!("Adding RouteTo:debug header for SchedulesDirect request");
        }
        headers
    }

    /// `handleDebugNotEnabledError()`: debug mode turned off, so the account isn't blocked.
    pub(super) async fn handle_debug_not_enabled(&mut self) -> Result<(), SdError> {
        if self.epg.sd_debug {
            tracing::warn!(
                epg_id = self.epg.id,
                "SchedulesDirect returned code 2055 - disabling sd_debug to prevent user from being blocked"
            );
            Epg::query()
                .filter(Epg::id.eq(self.epg.id))
                .update_values(
                    Values::new()
                        .set("sd_debug", false)
                        .set("updated_at", self.now_column()),
                )
                .await?;
            self.refresh().await?;
        }
        Ok(())
    }

    /// `makeRequest()`: the decoded body of a successful request. Timeouts and 5xx answers
    /// are retried once; SchedulesDirect errors in any body (even a 200) fail it.
    pub(super) async fn make_request(&mut self, method: &str, endpoint: &str, data: &Value) -> Result<Value, SdError> {
        let token = self.token();
        let timeout = if endpoint.contains("/schedules/md5") {
            45
        } else if endpoint.contains("/schedules") {
            SCHEDULES_TIMEOUT
        } else if endpoint.contains("/programs") {
            match data.as_array().map_or(0, Vec::len) {
                size if size > 1000 => 300,
                size if size > 500 => 180,
                _ => 90,
            }
        } else {
            DEFAULT_TIMEOUT
        };

        let mut response = self.send(method, endpoint, data, timeout, token.as_deref()).await?;
        let mut body = decoded(&response);
        if code(&body).and_then(Value::as_i64) == Some(DEBUG_NOT_ENABLED_CODE) && is_int(code(&body)) {
            self.handle_debug_not_enabled().await?;
            tracing::debug!(method, endpoint, "Retrying request without debug header");
            response = self.send(method, endpoint, data, timeout, token.as_deref()).await?;
            body = decoded(&response);
        }

        // Checked before the generic failure, since SchedulesDirect sends it with a 4xx or a 200
        if is_int(code(&body)) && code(&body).and_then(Value::as_i64) == Some(TOKEN_EXPIRED_CODE) {
            return Err(self.token_expired(token.as_deref(), &body, endpoint).await);
        }

        let invalid_body = !matches!(body, Value::Array(_) | Value::Object(_));
        let response_code = code(&body).cloned().filter(|code| !code.is_null());
        let failing_code = response_code
            .as_ref()
            .is_some_and(|code| is_numeric(code) && int(code) != 0);
        if response.failed() || invalid_body || failing_code {
            let message = if invalid_body {
                "Invalid response body".to_owned()
            } else {
                message(&body)
            };
            let (code_text, code_number) = match &response_code {
                Some(code) => (to_string(code), int(code)),
                None => (
                    response.status().as_u16().to_string(),
                    i64::from(response.status().as_u16()),
                ),
            };
            tracing::error!(
                method,
                endpoint,
                status = response.status().as_u16(),
                code = code_text,
                message,
                full_response = %response.text(),
                "SchedulesDirect API error response"
            );
            let message = format!("SchedulesDirect API error: {message} (Code: {code_text})");
            if response.server_error() || (!invalid_body && is_service_offline(&body)) {
                return Err(SdError::Server(message));
            }
            return Err(SdError::Failed {
                message,
                code: code_number,
            });
        }
        Ok(body)
    }

    async fn send(
        &self,
        method: &str,
        endpoint: &str,
        data: &Value,
        timeout: i64,
        token: Option<&str>,
    ) -> Result<Response, SdError> {
        let url = Self::url(endpoint);
        let mut request = match method {
            "GET" => client::get(&url),
            "POST" => client::post(&url).json(data),
            "PUT" => client::put(&url).json(data),
            _ => client::delete(&url).json(data),
        };
        for (name, value) in self.headers(token) {
            request = request.header(name, value);
        }
        let started = std::time::Instant::now();
        // Timeouts and 5xx only: a 4xx carries a SchedulesDirect code that repeating can't change
        let sent = request
            .timeout(timeout.seconds())
            .retry(2, 1.seconds())
            .retry_when(|error, _| match error {
                HttpError::Status(response) => response.server_error(),
                _ => true,
            })
            .await;
        match sent {
            Ok(response) => Ok(log_completed(method, endpoint, started, response)),
            Err(HttpError::Status(response)) => Ok(log_completed(method, endpoint, started, *response)),
            Err(error) => {
                tracing::error!(method, endpoint, timeout, error = %error, "SchedulesDirect API request failed");
                Err(SdError::Server(format!("SchedulesDirect API request failed: {error}")))
            }
        }
    }

    /// `forgetToken()`: the token dropped from every EPG that stored it.
    pub(super) async fn forget_token(&mut self, token: Option<&str>) {
        if let Some(token) = token.filter(|token| !token.is_empty() && *token != "0") {
            let _ = Epg::query()
                .filter(col("sd_token").eq(token))
                .update_values(
                    Values::new()
                        .set("sd_token", None::<String>)
                        .set("sd_token_expires_at", None::<DateTime>)
                        .set("updated_at", self.now_column()),
                )
                .await;
        }
        if self.epg.sd_token.as_deref() == token {
            self.epg.sd_token = None;
            self.epg.sd_token_expires_at = None;
        }
    }

    /// `throwTokenExpired()`: the token dropped from every EPG that stored it, for one
    /// controlled login and retry.
    pub(super) async fn token_expired(&mut self, token: Option<&str>, body: &Value, endpoint: &str) -> SdError {
        let stored_expiry = self.epg.sd_token_expires_at;
        self.forget_token(token).await;
        tracing::warn!(
            endpoint,
            epg_id = self.epg.id,
            stored_expires_at = stored_expiry.map(|at| at.to_string()),
            server_time = body.get("serverTime").map(to_string),
            local_time = app_time::instant().as_second(),
            "SchedulesDirect token expired (4006); cleared stored token"
        );
        SdError::TokenExpired
    }

    /// `authenticateFromEpg()`: single-flight per provider account. A peer's fresh token, or a
    /// sibling EPG's, is reused before logging in.
    pub async fn authenticate(&mut self) -> Result<(), SdError> {
        if !filled(&self.epg.sd_username) || !filled(&self.epg.sd_password) {
            return Err(SdError::failed("SchedulesDirect credentials not configured"));
        }
        self.assert_login_allowed().await?;

        let username = self.epg.sd_username.clone().unwrap_or_default();
        let lock_name = format!(
            "sd-auth:{}",
            sha256_hex(
                &username
                    .trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
                    .to_lowercase()
            )
        );
        let Some(lock) = CacheLock::block(&lock_name, AUTH_LOCK_SECONDS, AUTH_LOCK_WAIT_SECONDS).await else {
            // A peer is taking longer than our patience: reuse what it stored, else give up
            self.refresh().await?;
            if self.has_valid_token() || self.reuse_sibling_token().await? {
                return Ok(());
            }
            self.assert_login_allowed().await?;
            return Err(SdError::failed(
                "Timed out waiting for a concurrent SchedulesDirect authentication",
            ));
        };
        let authenticated = self.authenticate_locked().await;
        lock.release().await;
        authenticated
    }

    async fn authenticate_locked(&mut self) -> Result<(), SdError> {
        // A peer may have refreshed the token, or recorded a rejection, while we waited
        self.refresh().await?;
        if self.has_valid_token() || self.reuse_sibling_token().await? {
            return Ok(());
        }
        self.assert_login_allowed().await?;

        let username = self.epg.sd_username.clone().unwrap_or_default();
        let password = hash::sha1(self.epg.sd_password.as_deref().unwrap_or_default());
        let data = match self.post_token(&username, &password).await {
            Ok(data) => data,
            Err(SdError::Server(message)) => {
                let retry_at = self.begin_backoff().await?;
                return Err(self.rate_limited(retry_at, Some(message), Reason::ServerError));
            }
            Err(error) => return Err(error),
        };

        if let Some(reason) = login_limit_reason(&data) {
            let retry_at = self.begin_login_cooldown(reason).await?;
            return Err(self.rate_limited(retry_at, None, reason));
        }
        if let Some(code) = permanent_login_error_code(&data) {
            return Err(self.reject_login(code, &data).await?);
        }
        let token = data.get("token").filter(|token| truthy(token)).map(to_string);
        let code_set = data
            .get("code")
            .is_some_and(|code| !code.is_null() && code.as_i64() != Some(0));
        let (Some(token), false) = (token, code_set) else {
            // A malformed answer backs off rather than retrying on the fixed schedule
            let message = format!(
                "SchedulesDirect login failed: {}",
                message(&Value::Object(data.clone()))
            );
            let retry_at = self.begin_backoff().await?;
            return Err(self.rate_limited(retry_at, Some(message), Reason::LoginFailed));
        };

        let expires_at = self.column(resolve_token_expiry(&data));
        Epg::query()
            .filter(Epg::id.eq(self.epg.id))
            .update_values(
                Values::new()
                    .set("sd_token", token.as_str())
                    .set("sd_token_expires_at", expires_at)
                    .set("sd_login_cooldown_until", None::<DateTime>)
                    .set("sd_cooldown_reason", None::<String>)
                    .set("sd_backoff_attempts", 0)
                    .set("updated_at", self.now_column()),
            )
            .await?;
        self.epg.sd_token = Some(token);
        self.epg.sd_token_expires_at = Some(expires_at);
        self.epg.sd_login_cooldown_until = None;
        self.epg.sd_cooldown_reason = None;
        self.epg.sd_backoff_attempts = 0;

        // `clearSiblingSchedulesDirectLoginCooldown()`: the account logs in again
        Epg::query()
            .filter(
                self.account()
                    & Epg::id.ne(self.epg.id)
                    & (col("sd_login_cooldown_until").is_not_null() | col("sd_backoff_attempts").gt(0)),
            )
            .update_values(
                Values::new()
                    .set("sd_login_cooldown_until", None::<DateTime>)
                    .set("sd_cooldown_reason", None::<String>)
                    .set("sd_backoff_attempts", 0)
                    .set("updated_at", self.now_column()),
            )
            .await?;
        Ok(())
    }

    /// `postToken()`: the credentials POSTed to `/token`, once more without the debug route
    /// when the account isn't enabled for it.
    pub(super) async fn post_token(
        &mut self,
        username: &str,
        password_hash: &str,
    ) -> Result<Map<String, Value>, SdError> {
        let payload = json!({ "username": username, "password": password_hash });
        let headers = self.headers(None);
        let mut response = send_token_request(headers, &payload).await?;
        let mut data = object(decoded(&response));
        if data.get("code").and_then(Value::as_i64) == Some(DEBUG_NOT_ENABLED_CODE) && is_int(data.get("code")) {
            self.handle_debug_not_enabled().await?;
            tracing::debug!("Retrying authentication without debug header");
            response = send_token_request(vec![("User-Agent", self.user_agent.clone())], &payload).await?;
            data = object(decoded(&response));
        }

        let status = response.status().as_u16();
        if response.server_error() {
            return Err(SdError::Server(format!(
                "SchedulesDirect authentication failed with HTTP {status}"
            )));
        }
        // Maintenance is temporary whatever status it arrives with
        let body = Value::Object(data.clone());
        if is_service_offline(&body) {
            let code = data
                .get("code")
                .filter(|code| !code.is_null())
                .map_or_else(|| "SERVICE_OFFLINE".to_owned(), to_string);
            return Err(SdError::Server(format!(
                "SchedulesDirect is offline for maintenance (code {code})"
            )));
        }
        // A 4xx without a code came from something in between (a proxy or WAF)
        if response.failed() && data.get("code").is_none_or(Value::is_null) {
            return Err(SdError::Server(format!(
                "SchedulesDirect authentication failed with HTTP {status}"
            )));
        }
        Ok(data)
    }

    /// `reuseSiblingSchedulesDirectToken()`: a still-valid token of another EPG on the same
    /// provider account copied onto this one.
    async fn reuse_sibling_token(&mut self) -> Result<bool, SdError> {
        if !filled(&self.epg.sd_username) {
            return Ok(false);
        }
        let valid_after = self.column(app_time::instant() + 60.seconds());
        let sibling = Epg::query()
            .filter(
                self.account()
                    & Epg::id.ne(self.epg.id)
                    & col("sd_token").is_not_null()
                    & col("sd_token_expires_at").gt(valid_after),
            )
            .order_by(col("sd_token_expires_at").desc())
            .first()
            .await?;
        let Some(sibling) = sibling.filter(|sibling| token_valid(sibling, &self.timezone)) else {
            return Ok(false);
        };

        Epg::query()
            .filter(Epg::id.eq(self.epg.id))
            .update_values(
                Values::new()
                    .set("sd_token", sibling.sd_token.clone())
                    .set("sd_token_expires_at", sibling.sd_token_expires_at)
                    .set("sd_login_cooldown_until", None::<DateTime>)
                    .set("sd_cooldown_reason", None::<String>)
                    .set("updated_at", self.now_column()),
            )
            .await?;
        self.epg.sd_token = sibling.sd_token;
        self.epg.sd_token_expires_at = sibling.sd_token_expires_at;
        self.epg.sd_login_cooldown_until = None;
        self.epg.sd_cooldown_reason = None;
        tracing::debug!(
            epg_id = self.epg.id,
            sibling_epg_id = sibling.id,
            "SchedulesDirect token reused from a sibling EPG on the same account"
        );
        Ok(true)
    }

    /// `assertLoginAllowed()`: no login while the account is blocked, cooling down or
    /// backing off.
    async fn assert_login_allowed(&self) -> Result<(), SdError> {
        if let Some(code) = self.epg.sd_auth_blocked_code {
            let message = self
                .epg
                .sd_auth_blocked_message
                .clone()
                .filter(|message| !message.is_empty() && message != "0")
                .unwrap_or_else(|| "SchedulesDirect rejected the login for this account.".into());
            return Err(SdError::AuthBlocked {
                message,
                code: i64::from(code),
            });
        }
        if let Some(retry_at) = self.active_cooldown_until().await? {
            let reason = self.active_cooldown_reason().await?;
            return Err(self.rate_limited(retry_at, None, reason));
        }
        Ok(())
    }

    /// `activeSchedulesDirectAccountCooldownUntil()`: the latest active cooldown across the
    /// provider account.
    async fn active_cooldown_until(&self) -> Result<Option<Timestamp>, SdError> {
        let now = self.now_column();
        if !filled(&self.epg.sd_username) {
            return Ok(self
                .epg
                .sd_login_cooldown_until
                .filter(|until| *until > now)
                .and_then(|until| self.instant(until)));
        }
        let until = Epg::query()
            .filter(self.account() & col("sd_login_cooldown_until").gt(now))
            .order_by(col("sd_login_cooldown_until").desc())
            .first()
            .await?
            .and_then(|epg| epg.sd_login_cooldown_until);
        Ok(until.and_then(|until| self.instant(until)))
    }

    /// `activeCooldownReason()`: why the account's latest-ending cooldown began.
    async fn active_cooldown_reason(&self) -> Result<Reason, SdError> {
        let reason = if filled(&self.epg.sd_username) {
            Epg::query()
                .filter(self.account() & col("sd_login_cooldown_until").gt(self.now_column()))
                .order_by(col("sd_login_cooldown_until").desc())
                .first()
                .await?
                .and_then(|epg| epg.sd_cooldown_reason)
        } else {
            self.epg.sd_cooldown_reason.clone()
        };
        Ok(reason.map_or(Reason::TooManyLogins, |reason| Reason::parse(&reason)))
    }

    /// `rejectLogin()`: a permanent rejection recorded on the account.
    pub(super) async fn reject_login(&mut self, code: i64, data: &Map<String, Value>) -> Result<SdError, SdError> {
        let message = permanent_login_error_message(code, data);
        // `blockAccount()`: a bad username or password only blocks the rows sending it
        let mut rows = self.account();
        if CREDENTIAL_LOGIN_ERRORS.contains(&code) {
            rows &= col("sd_password").eq(self.epg.sd_password.clone().unwrap_or_default());
        }
        Epg::query()
            .filter(rows)
            .update_values(
                Values::new()
                    .set("sd_token", None::<String>)
                    .set("sd_token_expires_at", None::<DateTime>)
                    .set("sd_auth_blocked_code", code)
                    .set("sd_auth_blocked_message", message.as_str())
                    .set("updated_at", self.now_column()),
            )
            .await?;
        self.epg.sd_token = None;
        self.epg.sd_token_expires_at = None;
        self.epg.sd_auth_blocked_code = Some(code as i16);
        self.epg.sd_auth_blocked_message = Some(message.clone());
        tracing::warn!(
            epg_id = self.epg.id,
            code,
            "SchedulesDirect permanently rejected the login; scheduled syncs stopped until the user acts"
        );
        Ok(SdError::AuthBlocked { message, code })
    }

    /// `beginBackoff()`: 1, 2, 4 ... 60 minutes, shared by the provider account.
    pub(super) async fn begin_backoff(&mut self) -> Result<Timestamp, SdError> {
        let attempts = i64::from(self.epg.sd_backoff_attempts) + 1;
        let minutes = 2_i64.pow((attempts - 1).min(6) as u32).min(BACKOFF_MAX_MINUTES);
        let retry_at = app_time::instant() + (minutes * 60).seconds();
        let until = self.column(retry_at);
        Epg::query()
            .filter(self.account())
            .update_values(
                Values::new()
                    .set("sd_login_cooldown_until", until)
                    .set("sd_cooldown_reason", Reason::Backoff.as_str())
                    .set("sd_backoff_attempts", attempts)
                    .set("updated_at", self.now_column()),
            )
            .await?;
        self.epg.sd_login_cooldown_until = Some(until);
        self.epg.sd_cooldown_reason = Some(Reason::Backoff.as_str().into());
        self.epg.sd_backoff_attempts = attempts as i16;
        tracing::warn!(
            epg_id = self.epg.id,
            attempt = attempts,
            retry_at = %retry_at,
            "SchedulesDirect request failed; backing off"
        );
        Ok(retry_at)
    }

    /// `clearBackoff()`: after a completed sync.
    pub(super) async fn clear_backoff(&mut self) -> Result<(), SdError> {
        Epg::query()
            .filter(self.account() & col("sd_backoff_attempts").gt(0))
            .update_values(
                Values::new()
                    .set("sd_login_cooldown_until", None::<DateTime>)
                    .set("sd_cooldown_reason", None::<String>)
                    .set("sd_backoff_attempts", 0)
                    .set("updated_at", self.now_column()),
            )
            .await?;
        self.epg.sd_login_cooldown_until = None;
        self.epg.sd_cooldown_reason = None;
        self.epg.sd_backoff_attempts = 0;
        Ok(())
    }

    /// `beginLoginCooldown()`: the whole account fenced, never pushing an active cooldown on.
    async fn begin_login_cooldown(&mut self, reason: Reason) -> Result<Timestamp, SdError> {
        if let Some(active) = self.active_cooldown_until().await? {
            return Ok(active);
        }
        let retry_at = if reason == Reason::AccountLockout {
            app_time::instant() + (ACCOUNT_LOCKOUT_MINUTES * 60).seconds()
        } else {
            app_time::instant() + (LOGIN_LIMIT_COOLDOWN_HOURS * 3600).seconds()
        };
        let until = self.column(retry_at);
        let fenced = Epg::query()
            .filter(self.account())
            .update_values(
                Values::new()
                    .set("sd_login_cooldown_until", until)
                    .set("sd_cooldown_reason", reason.as_str())
                    .set("sd_backoff_attempts", 0)
                    .set("updated_at", self.now_column()),
            )
            .await?;
        self.epg.sd_login_cooldown_until = Some(until);
        self.epg.sd_cooldown_reason = Some(reason.as_str().into());
        self.epg.sd_backoff_attempts = 0;
        tracing::warn!(
            epg_id = self.epg.id,
            reason = reason.as_str(),
            epgs_fenced = fenced,
            retry_at = %retry_at,
            "SchedulesDirect login limit reached; entering cooldown"
        );
        Ok(retry_at)
    }

    pub(super) fn rate_limited(&self, retry_at: Timestamp, message: Option<String>, reason: Reason) -> SdError {
        SdError::RateLimited(RateLimit::new(retry_at, message, reason, &self.timezone))
    }

    fn account(&self) -> Condition {
        Epg::schedules_direct_account(self.epg.sd_username.as_deref().unwrap_or_default(), self.epg.user_id)
    }
}

/// `SchedulesDirectService::$USER_AGENT`.
pub(super) fn user_agent() -> String {
    format!("m3u-editor/{}", crate::support::version::editor().version)
}

/// `hasValidSchedulesDirectToken()`.
fn token_valid(epg: &Epg, timezone: &TimeZone) -> bool {
    let valid_after = app_time::column(app_time::instant() + 60.seconds(), timezone);
    filled(&epg.sd_token) && epg.sd_token_expires_at.is_some_and(|expires| expires > valid_after)
}

async fn send_token_request(headers: Vec<(&'static str, String)>, payload: &Value) -> Result<Response, SdError> {
    let mut request = client::post(Client::url("/token"))
        .json(payload)
        .timeout(TOKEN_HTTP_TIMEOUT_SECONDS.seconds());
    for (name, value) in headers {
        request = request.header(name, value);
    }
    request
        .await
        .map_err(|error| SdError::Server(format!("SchedulesDirect authentication request failed: {error}")))
}

fn log_completed(method: &str, endpoint: &str, started: std::time::Instant, response: Response) -> Response {
    tracing::debug!(
        method,
        endpoint,
        duration_seconds = started.elapsed().as_secs_f64(),
        status_code = response.status().as_u16(),
        response_size = response.bytes().len(),
        "SchedulesDirect API request completed"
    );
    response
}

/// `resolveTokenExpiry()`: `tokenExpires` measured on SchedulesDirect's clock when it sends
/// `serverTime`, else read as is, else the documented 24 hours; less the skew margin.
pub(super) fn resolve_token_expiry(data: &Map<String, Value>) -> Timestamp {
    let token_expires = data.get("tokenExpires").filter(|value| is_numeric(value));
    let server_time = data.get("serverTime").filter(|value| is_numeric(value));
    let now = app_time::instant();
    let expires_at = match (token_expires, server_time) {
        (Some(expires), Some(server)) => now + (int(expires) - int(server)).max(0).seconds(),
        (Some(expires), None) => Timestamp::from_second(int(expires)).unwrap_or(now),
        _ => now + 86_400.seconds(),
    };
    expires_at - TOKEN_EXPIRY_SKEW_SECONDS.seconds()
}

/// `isServiceOffline()`: maintenance (3000 `SERVICE_OFFLINE`, or any 3xxx code).
fn is_service_offline(data: &Value) -> bool {
    let code = data.get("code").filter(|code| is_numeric(code)).map(int);
    data.get("response").and_then(Value::as_str) == Some("SERVICE_OFFLINE")
        || code.is_some_and(|code| (3000..4000).contains(&code))
}

/// `loginLimitReason()`: a 4004, 4009 or 4010 rejection.
pub(super) fn login_limit_reason(data: &Map<String, Value>) -> Option<Reason> {
    let code = data
        .get("code")
        .filter(|code| is_int(Some(code)))
        .and_then(Value::as_i64);
    let response = data.get("response").and_then(Value::as_str);
    if code == Some(TOO_MANY_LOGINS_CODE) || response == Some("TOO_MANY_LOGINS") {
        Some(Reason::TooManyLogins)
    } else if code == Some(TOO_MANY_UNIQUE_IPS_CODE) || response == Some("TOO_MANY_UNIQUE_IPS") {
        Some(Reason::TooManyUniqueIps)
    } else if code == Some(ACCOUNT_LOCKOUT_CODE) || response == Some("ACCOUNT_LOCKOUT") {
        Some(Reason::AccountLockout)
    } else {
        None
    }
}

/// `permanentLoginErrorCode()`: a rejection retrying can't fix, including any other error
/// code SchedulesDirect returns.
pub(super) fn permanent_login_error_code(data: &Map<String, Value>) -> Option<i64> {
    let code = data.get("code");
    if let Some(code) = code.filter(|code| is_int(Some(code))).and_then(Value::as_i64)
        && PERMANENT_LOGIN_ERRORS.iter().any(|(known, _)| *known == code)
    {
        return Some(code);
    }
    if let Some(response) = data.get("response").and_then(Value::as_str)
        && let Some((known, _)) = PERMANENT_LOGIN_ERRORS.iter().find(|(_, name)| *name == response)
    {
        return Some(*known);
    }
    code.filter(|code| is_numeric(code) && int(code) != 0).map(int)
}

/// `permanentLoginErrorMessage()`: what the user should do, without credentials.
pub(super) fn permanent_login_error_message(code: i64, data: &Map<String, Value>) -> String {
    let expired_on = data
        .get("accountExpiration")
        .filter(|value| is_numeric(value))
        .and_then(|value| Timestamp::from_second(int(value)).ok())
        .map(|at| format!(" on {}", at.to_zoned_datetime(TimeZone::UTC).strftime("%b %-d, %Y")))
        .unwrap_or_default();
    match code {
        ACCOUNT_EXPIRED_CODE => format!(
            "Your SchedulesDirect account expired{expired_on}. Renew it at schedulesdirect.org, then use \"Retry SchedulesDirect Login\" (or update the credentials) to resume syncing."
        ),
        INVALID_HASH_CODE => {
            "SchedulesDirect rejected the password format. Update the credentials to resume syncing.".into()
        }
        INVALID_USER_CODE => {
            "SchedulesDirect rejected the username or password. Update the credentials to resume syncing.".into()
        }
        JSON_ACCESS_DISABLED_CODE => "SchedulesDirect has disabled API access for this account. Contact SchedulesDirect support, then use \"Retry SchedulesDirect Login\" to resume syncing.".into(),
        APPLICATION_DISABLED_CODE => "SchedulesDirect has disabled access for this application. Contact SchedulesDirect support, then use \"Retry SchedulesDirect Login\" to resume syncing.".into(),
        ACCOUNT_INACTIVE_CODE => "Your SchedulesDirect account is inactive. Check it at schedulesdirect.org, then use \"Retry SchedulesDirect Login\" to resume syncing.".into(),
        _ => format!(
            "SchedulesDirect rejected the login: {} (code {code}). Check the account at schedulesdirect.org, then use \"Retry SchedulesDirect Login\" to resume syncing.",
            message(&Value::Object(data.clone()))
        ),
    }
}

/// `$body['message'] ?? $body['response'] ?? 'Unknown error'`.
pub(super) fn message(body: &Value) -> String {
    ["message", "response"]
        .iter()
        .find_map(|key| body.get(key).filter(|value| !value.is_null()))
        .map_or_else(|| "Unknown error".into(), to_string)
}

/// `$response->json()`: null when the body isn't JSON.
pub(super) fn decoded(response: &Response) -> Value {
    response.json::<Value>().unwrap_or(Value::Null)
}

/// `$body['code'] ?? null` of a decoded body (only an object has one).
pub(super) fn code(body: &Value) -> Option<&Value> {
    body.as_object().and_then(|body| body.get("code"))
}

/// A JSON integer, as PHP's strict `=== <int>` needs.
pub(super) fn is_int(value: Option<&Value>) -> bool {
    value.is_some_and(|value| value.is_i64() || value.is_u64())
}

pub(super) fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// PHP truthiness of an optional string column.
pub(super) fn filled(value: &Option<String>) -> bool {
    value.as_deref().is_some_and(|value| !value.is_empty() && value != "0")
}

pub(super) fn sha256_hex(value: &str) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(value.as_bytes()))
}
