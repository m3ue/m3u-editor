use laravel::auth::{Authenticatable, RememberToken};
use laravel::hash::PasswordHash;
use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// A user who signs in to the UI (`App\Models\User`). Passwords are the editor's bcrypt hashes,
/// so the same login works in both apps.
// OutputUser carries the `App\Models\User` morph name
#[model(table = "users")]
#[derive(Authenticatable)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub avatar_url: Option<String>,
    #[serde(skip)]
    pub password: PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
    /// Filament's app (TOTP) authentication secret, encrypted with the app key.
    #[serde(skip)]
    pub app_authentication_secret: Option<String>,
    /// Fortify's two-factor secret and recovery codes, encrypted (serialized) with the app key.
    #[serde(skip)]
    pub two_factor_secret: Option<String>,
    #[serde(skip)]
    pub two_factor_recovery_codes: Option<String>,
    pub two_factor_confirmed_at: Option<Timestamp>,
    /// Set for users who sign in with OIDC, whose password the editor doesn't manage.
    pub oidc_id: Option<String>,
    pub permissions: Option<Value>,
    pub must_change_password: bool,
    pub is_admin: bool,
    pub locale: Option<String>,
}

/// lab404's `Impersonate` trait. PHP left both checks at their `true` defaults and only listed
/// non-admins; admins impersonate and non-admins are impersonated here too.
impl laravel_impersonate::Impersonate for User {
    fn can_impersonate(&self) -> bool {
        self.is_admin
    }

    fn can_be_impersonated(&self) -> bool {
        !self.is_admin
    }
}

/// Fortify's `TwoFactorAuthenticatable` trait: the UI's two-factor sign-in and setup.
impl laravel_fortify::TwoFactorAuthenticatable for User {}

/// The user's address (`Notifiable`), which Fortify's user type needs.
impl From<&User> for laravel::mail::Address {
    fn from(user: &User) -> Self {
        Self::new(&user.email).with_name(&user.name)
    }
}

impl User {
    /// `User::getAvailablePermissions()`.
    pub const PERMISSIONS: [(&str, &str); 8] = [
        ("use_proxy", "Use Proxy"),
        ("use_integrations", "Use Integrations"),
        ("use_tools", "Use Tools"),
        ("use_stream_file_sync", "Use Stream File Sync"),
        ("use_scrubber", "Use Scrubber"),
        ("view_release_logs", "View Release Logs"),
        ("use_ai_copilot", "Use AI Copilot"),
        ("use_dvr", "Use DVR"),
    ];

    /// The `permissions` column's names.
    pub fn permission_names(&self) -> Vec<String> {
        self.permissions
            .as_ref()
            .and_then(Value::as_array)
            .map(|names| names.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default()
    }

    /// `User::hasPermission()`: admins hold every permission.
    pub fn has_permission(&self, name: &str) -> bool {
        self.is_admin || self.permission_names().iter().any(|held| held == name)
    }

    /// Whether a local file path in an owner's EPG or playlist `url` may be read: only an
    /// admin's, as only an admin may enter one. Anyone else's could read any file on the server,
    /// `.env` included (GHSA-22w2-rjf8-2px6).
    pub async fn reads_local_paths(user_id: i64) -> laravel::Result<bool> {
        Ok(Self::query().find(user_id).await?.is_some_and(|user| user.is_admin))
    }

    /// `User::canUseProxy()`: the proxy integration is on, and the user may use it.
    pub fn can_use_proxy(&self) -> bool {
        crate::playlist::output::proxy_integration_enabled() && self.has_permission("use_proxy")
    }
}
