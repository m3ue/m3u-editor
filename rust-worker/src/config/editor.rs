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

    /// `env('APP_URL', 'http://localhost')`: the editor's configured address
    /// (`PlaylistService::getBaseUrl()` builds proxy URLs on it).
    #[env("APP_URL")]
    pub app_url: Option<String>,

    /// `env('APP_PORT', 36400)`.
    #[env("APP_PORT")]
    pub app_port: Option<String>,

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

    /// `env('M3U_PROXY_HOST', 'localhost')`: the m3u-proxy's API host.
    #[env("M3U_PROXY_HOST")]
    pub m3u_proxy_host: Option<String>,

    /// `env('M3U_PROXY_PORT', 8085)`.
    #[env("M3U_PROXY_PORT")]
    pub m3u_proxy_port: Option<String>,

    /// `env('M3U_PROXY_TOKEN')`: the token the m3u-proxy's API takes.
    #[env("M3U_PROXY_TOKEN")]
    pub m3u_proxy_token: Option<String>,

    /// `env('DEFAULT_EPG_CATCHUP_DAYS', 7)`: the archive window reported when catch-up has no
    /// known duration.
    #[env("DEFAULT_EPG_CATCHUP_DAYS")]
    pub default_epg_catchup_days: Option<String>,

    /// `env('STREMIO_CINEMETA_URL', 'https://v3-cinemeta.strem.io')`: the public meta addon
    /// for IMDb ids.
    #[env("STREMIO_CINEMETA_URL")]
    pub stremio_cinemeta_url: Option<String>,

    /// `env('STREMIO_KITSU_URL', 'https://anime-kitsu.strem.fun')`: for `kitsu:` ids.
    #[env("STREMIO_KITSU_URL")]
    pub stremio_kitsu_url: Option<String>,

    /// `env('STREMIO_TMDB_ADDON_URL', '')`: for `tmdb:` ids.
    #[env("STREMIO_TMDB_ADDON_URL")]
    pub stremio_tmdb_addon_url: Option<String>,

    /// `env('DVR_ENABLED', true)`.
    #[env("DVR_ENABLED")]
    pub dvr_enabled: Option<String>,

    /// `env('AIOSTREAMS_ENABLED', true)`.
    #[env("AIOSTREAMS_ENABLED")]
    pub aiostreams_enabled: Option<String>,

    /// The editor's own directory (`base_path()`), when it isn't the one above the storage
    /// directory.
    #[env("EDITOR_BASE_PATH")]
    pub editor_base_path: Option<String>,

    /// `env('REDIS_PREFIX', 'm3u_editor_database_')`: the editor's Redis key prefix.
    #[env("REDIS_PREFIX")]
    pub redis_prefix: Option<String>,

    /// `env('CACHE_PREFIX')`: the editor's cache key prefix (`(empty)` for none).
    #[env("CACHE_PREFIX")]
    pub cache_prefix: Option<String>,

    /// A stand-in TMDB API for local testing (the editor always calls TMDB's own).
    #[env("TMDB_BASE_URL")]
    pub tmdb_base_url: Option<String>,

    /// `DB_TIMEZONE`: the database session's timezone (`config('database.connections.pgsql.timezone')`,
    /// which falls back to `TZ`, then UTC).
    #[env("DB_TIMEZONE")]
    pub db_timezone: Option<String>,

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
