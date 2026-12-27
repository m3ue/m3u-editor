//! The editor's `SchedulesDirectService` sync: an EPG's selected lineups, schedules and programs
//! downloaded from SchedulesDirect (only what changed since the last sync, through the
//! [`cache`]) and written as its XMLTV guide file, and the EPG form's account calls
//! ([`account`]). The image proxy stays in the editor, which shares the token, the per-account
//! login lock and the cooldown columns with this.

pub mod account;
mod artwork;
pub mod cache;
mod client;
pub mod image;
mod sync;

use std::fmt;

use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;

pub use client::Client;

/// `SchedulesDirectService::CACHE_FILE`: the source-data cache in the EPG's folder, kept out
/// of `epg-cache/` so clearing the guide cache doesn't force a full download.
pub const CACHE_FILE: &str = "schedules-direct.sqlite";

/// The exceptions the editor's sync throws.
#[derive(Debug)]
pub enum SdError {
    /// `SchedulesDirectTokenExpiredException`: the stored token is already cleared, so the
    /// caller may log in once and retry.
    TokenExpired,
    /// `SchedulesDirectServerException`: a 5xx, timeout or maintenance answer.
    Server(String),
    /// `SchedulesDirectRateLimitException`: a login limit or backoff, recorded on the account.
    RateLimited(RateLimit),
    /// `SchedulesDirectAuthBlockedException`: a permanent login rejection.
    AuthBlocked { message: String, code: i64 },
    /// The sync was reset meanwhile, so it stopped without replacing the guide.
    Reset,
    /// Any other `Exception`, with its code.
    Failed { message: String, code: i64 },
}

impl SdError {
    pub fn failed(message: impl Into<String>) -> Self {
        Self::Failed {
            message: message.into(),
            code: 0,
        }
    }

    /// `getCode()`.
    pub fn code(&self) -> i64 {
        match self {
            Self::AuthBlocked { code, .. } | Self::Failed { code, .. } => *code,
            _ => 0,
        }
    }
}

impl fmt::Display for SdError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TokenExpired => formatter.write_str("SchedulesDirect token expired (Code: 4006)"),
            Self::Server(message) | Self::AuthBlocked { message, .. } | Self::Failed { message, .. } => {
                formatter.write_str(message)
            }
            Self::Reset => formatter.write_str("The sync was reset"),
            Self::RateLimited(limit) => formatter.write_str(&limit.message),
        }
    }
}

impl From<laravel::Error> for SdError {
    fn from(error: laravel::Error) -> Self {
        Self::failed(error.to_string())
    }
}

impl From<rusqlite::Error> for SdError {
    fn from(error: rusqlite::Error) -> Self {
        Self::failed(error.to_string())
    }
}

impl From<std::io::Error> for SdError {
    fn from(error: std::io::Error) -> Self {
        Self::failed(error.to_string())
    }
}

/// `SchedulesDirectRateLimitException`'s reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    TooManyLogins,
    TooManyUniqueIps,
    /// Too many failed logins (4004); the provider locks the account for 15 minutes.
    AccountLockout,
    ServerError,
    /// `/token` failed with an unrecognised error; the message carries the provider's text.
    LoginFailed,
    /// A stored backoff from an earlier failure is still active.
    Backoff,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TooManyLogins => "too_many_logins",
            Self::TooManyUniqueIps => "too_many_unique_ips",
            Self::AccountLockout => "account_lockout",
            Self::ServerError => "server_error",
            Self::LoginFailed => "login_failed",
            Self::Backoff => "backoff",
        }
    }

    /// A stored `sd_cooldown_reason`; unknown ones read as the login limit, like the
    /// exception's default.
    pub fn parse(reason: &str) -> Self {
        match reason {
            "too_many_unique_ips" => Self::TooManyUniqueIps,
            "account_lockout" => Self::AccountLockout,
            "server_error" => Self::ServerError,
            "login_failed" => Self::LoginFailed,
            "backoff" => Self::Backoff,
            _ => Self::TooManyLogins,
        }
    }
}

#[derive(Debug)]
pub struct RateLimit {
    /// When another attempt is allowed (an instant).
    pub retry_at: Timestamp,
    pub message: String,
    pub reason: Reason,
}

impl RateLimit {
    /// The exception's constructor: without a message, the login limit one.
    pub fn new(retry_at: Timestamp, message: Option<String>, reason: Reason, timezone: &TimeZone) -> Self {
        let message = message.unwrap_or_else(|| {
            format!(
                "SchedulesDirect login limit reached. Next attempt allowed at {}.",
                retry_at
                    .to_zoned_datetime(timezone.clone())
                    .strftime("%Y-%m-%dT%H:%M:%S%:z")
            )
        });
        Self {
            retry_at,
            message,
            reason,
        }
    }

    /// `userMessage()`.
    pub fn user_message(&self) -> String {
        // `toDayDateTimeString()` in UTC
        let until = format!(
            "{} UTC",
            self.retry_at
                .to_zoned_datetime(TimeZone::UTC)
                .strftime("%a, %b %-d, %Y %-I:%M %p")
        );
        match self.reason {
            Reason::AccountLockout => format!(
                "SchedulesDirect temporarily locked this account after too many failed logins. The next automatic retry is after {until}."
            ),
            Reason::TooManyUniqueIps => format!(
                "SchedulesDirect rejected the login because too many different IP addresses used this account in the last 24 hours. Automatic retries are paused until {until}."
            ),
            Reason::ServerError => format!(
                "SchedulesDirect is not responding (server error or timeout). The next automatic retry is after {until}."
            ),
            Reason::LoginFailed => format!("{} The next automatic retry is after {until}.", self.message),
            Reason::Backoff => format!(
                "SchedulesDirect requests are paused after a failed attempt. The next automatic retry is after {until}."
            ),
            Reason::TooManyLogins => {
                format!("SchedulesDirect login limit reached. Automatic retries are paused until {until}.")
            }
        }
    }

    /// `userTitle()`.
    pub fn user_title(&self, epg_name: &str) -> String {
        match self.reason {
            Reason::AccountLockout => format!("SchedulesDirect account locked for \"{epg_name}\""),
            Reason::TooManyUniqueIps => format!("SchedulesDirect IP limit reached for \"{epg_name}\""),
            Reason::ServerError => format!("SchedulesDirect unavailable for \"{epg_name}\""),
            Reason::LoginFailed => format!("SchedulesDirect login failed for \"{epg_name}\""),
            Reason::Backoff => format!("SchedulesDirect sync paused for \"{epg_name}\""),
            Reason::TooManyLogins => format!("SchedulesDirect login limit reached for \"{epg_name}\""),
        }
    }
}
