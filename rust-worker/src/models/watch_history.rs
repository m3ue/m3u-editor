use laravel::model::model;
use laravel::numeric::Decimal;
use laravel::time::Timestamp;

/// `WatchHistoryProvider`: the services an account can be on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchHistoryProvider {
    Trakt,
    Simkl,
    Mdblist,
}

impl WatchHistoryProvider {
    pub fn from_value(value: &str) -> Option<Self> {
        match value {
            "trakt" => Some(Self::Trakt),
            "simkl" => Some(Self::Simkl),
            "mdblist" => Some(Self::Mdblist),
            _ => None,
        }
    }

    pub fn value(self) -> &'static str {
        match self {
            Self::Trakt => "trakt",
            Self::Simkl => "simkl",
            Self::Mdblist => "mdblist",
        }
    }

    /// `getLabel()`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Trakt => "Trakt",
            Self::Simkl => "SIMKL",
            Self::Mdblist => "MDBList",
        }
    }
}

/// The editor's `watch_history_integrations` table: a Trakt, SIMKL or MDBList account. The
/// tokens are encrypted (`Crypt::encryptString()`, the `encrypted` cast); timestamps hold the
/// editor's wall clock, as `app_time::now()` writes it.
#[model(table = "watch_history_integrations")]
pub struct WatchHistoryIntegration {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub provider: String,
    #[default]
    pub enabled: bool,
    #[default]
    pub push_progress: bool,
    pub account_name: Option<String>,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    pub token_expires_at: Option<Timestamp>,
    pub last_pushed_at: Option<Timestamp>,
    pub last_synced_at: Option<Timestamp>,
    pub last_error: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

impl WatchHistoryIntegration {
    pub fn provider_kind(&self) -> Option<WatchHistoryProvider> {
        WatchHistoryProvider::from_value(&self.provider)
    }

    /// `scopePushing()`: enabled, signed in, and set to receive progress as it's recorded.
    pub fn is_pushing(&self) -> bool {
        self.enabled && self.push_progress && self.access_token.is_some()
    }
}

/// The editor's `watch_history_sync_states` table: what an account was last sent for a
/// progress row, so an unchanged row isn't sent again.
#[model(table = "watch_history_sync_states")]
pub struct WatchHistorySyncState {
    pub id: i64,
    pub watch_history_integration_id: i64,
    pub viewer_watch_progress_id: i64,
    #[default]
    pub completed: bool,
    #[default]
    pub progress: Decimal,
    pub pushed_at: Option<Timestamp>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
