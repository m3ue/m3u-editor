use laravel::config::Section;

/// The editor's own settings the public routes read, under the PHP app's variable names. The
/// switches stay text, read with PHP's `env()` rules (`(false)`, `null`, ...) where they're used.
#[derive(Clone, Debug, Section)]
pub struct Editor {
    /// `env('PROXY_URL_OVERRIDE')`: the proxy's public URL, over the `url_override` setting.
    #[env("PROXY_URL_OVERRIDE")]
    pub proxy_url_override: Option<String>,

    /// `env('PROXY_URL_OVERRIDE_INCLUDE_LOGOS', true)`: whether logos use the override too.
    #[env("PROXY_URL_OVERRIDE_INCLUDE_LOGOS")]
    pub proxy_url_override_include_logos: Option<String>,

    /// `env('M3U_PROXY_INTEGRATION_ENABLED', true)`.
    #[env("M3U_PROXY_INTEGRATION_ENABLED")]
    pub proxy_integration_enabled: Option<String>,

    /// `env('DISABLE_M3U_XTREAM_FORMAT', false)`.
    #[env("DISABLE_M3U_XTREAM_FORMAT")]
    pub disable_m3u_xtream_format: Option<String>,

    /// `env('TVGID_REGEX')`: the characters stripped from generated `tvg-id`s.
    #[env("TVGID_REGEX")]
    pub tvgid_regex: Option<String>,

    /// `env('DEFAULT_EPG_DAYS', 7)`: how many days ahead a playlist's guide covers.
    #[env("DEFAULT_EPG_DAYS")]
    pub default_epg_days: Option<String>,

    /// `TZ`, which wins over the `app_timezone` setting.
    #[env("TZ")]
    pub tz: Option<String>,

    /// `env('APP_TIMEZONE')`: the timezone when neither `TZ` nor the setting names one.
    #[env("APP_TIMEZONE")]
    pub app_timezone: Option<String>,
}

/// The section, from the running application's configuration.
pub fn editor() -> Editor {
    laravel::config().section::<Editor>().clone()
}
