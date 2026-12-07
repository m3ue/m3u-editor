use laravel::model::model;
use laravel::time::Timestamp;

use crate::support::php_version::version_compare;

/// The editor's `tv_devices` table: the M3U TV installs that paired with a playlist (the
/// admin-only TV Devices registry). `revoked_at` is a plain `timestamp` holding the app
/// timezone's wall clock.
#[model]
pub struct TvDevice {
    pub id: i64,
    pub device_id: String,
    pub notifiable_type: Option<String>,
    pub notifiable_id: Option<i64>,
    pub playlist_auth_id: Option<i64>,
    pub platform: Option<String>,
    pub app_version: Option<String>,
    pub revoked_at: Option<Timestamp>,
}

impl TvDevice {
    /// `TvDevice::MIN_DEREGISTER_VERSION`: the oldest M3U TV release with the
    /// `device.deregister` socket handler.
    pub const MIN_DEREGISTER_VERSION: &str = "1.1.2";

    /// `isRevoked()`.
    pub fn is_revoked(&self) -> bool {
        self.revoked_at.is_some()
    }

    /// `supportsRemoteDeregister()`: an unknown version counts as too old.
    pub fn supports_remote_deregister(&self) -> bool {
        self.app_version
            .as_deref()
            .is_some_and(|version| version_compare(version, Self::MIN_DEREGISTER_VERSION).is_ge())
    }
}

impl crate::models::Keyed for TvDevice {
    fn key(&self) -> i64 {
        self.id
    }
}

/// The editor's `push_device_tokens` table: a device's mobile push registration.
#[model]
pub struct PushDeviceToken {
    pub id: i64,
    pub notifiable_type: String,
    pub notifiable_id: i64,
    pub platform: String,
    pub device_id: Option<String>,
    pub playlist_auth_id: Option<i64>,
}
