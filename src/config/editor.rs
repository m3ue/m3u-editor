use laravel::config::Section;
use serde_json::Value;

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

    /// `env('M3U_PROXY_ENABLED', false)`: the embedded proxy (`external_proxy_enabled` is
    /// its opposite).
    #[env("M3U_PROXY_ENABLED")]
    pub m3u_proxy_enabled: Option<String>,

    /// `env('M3U_PROXY_PORT', 8085)`.
    #[env("M3U_PROXY_PORT")]
    pub m3u_proxy_port: Option<String>,

    /// `env('M3U_PROXY_TOKEN')`: the token the m3u-proxy's API takes.
    #[env("M3U_PROXY_TOKEN")]
    pub m3u_proxy_token: Option<String>,

    /// `env('M3U_PROXY_ALLOW_UNAUTHENTICATED_CALLBACKS', false)`: accept the proxy's callbacks
    /// without a token when none is configured.
    #[env("M3U_PROXY_ALLOW_UNAUTHENTICATED_CALLBACKS")]
    pub m3u_proxy_allow_unauthenticated_callbacks: Option<String>,

    /// `env('M3U_PROXY_ISOLATED_CALLBACK_RATE_LIMITS', false)`: a bucket per callback route.
    #[env("M3U_PROXY_ISOLATED_CALLBACK_RATE_LIMITS")]
    pub m3u_proxy_isolated_callback_rate_limits: Option<String>,

    /// `env('M3U_PROXY_CALLBACK_RESOLVER_PER_MINUTE', 120)`.
    #[env("M3U_PROXY_CALLBACK_RESOLVER_PER_MINUTE")]
    pub m3u_proxy_callback_resolver_per_minute: Option<String>,

    /// `env('M3U_PROXY_CALLBACK_WEBHOOK_PER_MINUTE', 120)`.
    #[env("M3U_PROXY_CALLBACK_WEBHOOK_PER_MINUTE")]
    pub m3u_proxy_callback_webhook_per_minute: Option<String>,

    /// `env('M3U_PROXY_CALLBACK_BROADCAST_PER_MINUTE', 120)`.
    #[env("M3U_PROXY_CALLBACK_BROADCAST_PER_MINUTE")]
    pub m3u_proxy_callback_broadcast_per_minute: Option<String>,

    /// `env('M3U_PROXY_CALLBACK_DVR_PER_MINUTE', 120)`.
    #[env("M3U_PROXY_CALLBACK_DVR_PER_MINUTE")]
    pub m3u_proxy_callback_dvr_per_minute: Option<String>,

    /// `env('REVERB_APP_SECRET')`: the secret Reverb channel authorizations are signed with.
    #[env("REVERB_APP_SECRET")]
    pub reverb_app_secret: Option<String>,

    /// `env('DVR_STORAGE_DISK', 'dvr')`: the disk of DVR settings without one of their own.
    #[env("DVR_STORAGE_DISK")]
    pub dvr_storage_disk: Option<String>,

    /// `env('DVR_FFMPEG_PATH', '/usr/bin/ffmpeg')`: the ffmpeg that joins a recording's HLS
    /// segments into one file.
    #[env("DVR_FFMPEG_PATH")]
    pub dvr_ffmpeg_path: Option<String>,

    /// `env('DVR_COMSKIP_PATH', '/usr/local/bin/comskip')`: the comskip binary.
    #[env("DVR_COMSKIP_PATH")]
    pub dvr_comskip_path: Option<String>,

    /// `env('DVR_COMSKIP_INI', config_path('comskip.default.ini'))`: the bundled ini used when
    /// a DVR setting has none.
    #[env("DVR_COMSKIP_INI")]
    pub dvr_comskip_ini: Option<String>,

    /// `(int) env('DVR_COMSKIP_TIMEOUT_SECONDS', 0)`: a cap on one comskip run (0 for none).
    #[env("DVR_COMSKIP_TIMEOUT_SECONDS")]
    pub dvr_comskip_timeout_seconds: Option<String>,

    /// `env('DVR_TMDB_API_KEY')`: the TMDB key DVR enrichment falls back to when neither the
    /// DVR setting nor Settings has one.
    #[env("DVR_TMDB_API_KEY")]
    pub dvr_tmdb_api_key: Option<String>,

    /// `env('DVR_STREAM_BASE_URL')`: the base of the DVR library's stream URLs, in place of
    /// `APP_URL` (a proxy in another container reaching the editor by its Docker hostname).
    #[env("DVR_STREAM_BASE_URL")]
    pub dvr_stream_base_url: Option<String>,

    /// `(int) env('DVR_INITIAL_LOOKAHEAD_DAYS', 14)`: how far ahead rule matching schedules.
    #[env("DVR_INITIAL_LOOKAHEAD_DAYS")]
    pub dvr_initial_lookahead_days: Option<String>,

    /// `(int) env('DVR_MAX_ATTEMPTS_PER_AIRING', 3)`: the starts a failed airing gets.
    #[env("DVR_MAX_ATTEMPTS_PER_AIRING")]
    pub dvr_max_attempts_per_airing: Option<String>,

    /// `(int) env('BROADCAST_ON_DEMAND_DISCONNECT_SECONDS', 120)`: how long an on-demand
    /// network broadcast keeps running after the last viewer request.
    #[env("BROADCAST_ON_DEMAND_DISCONNECT_SECONDS")]
    pub broadcast_on_demand_disconnect_seconds: Option<String>,

    /// `(int) env('BROADCAST_ON_DEMAND_OVERLAP_SECONDS', 30)`: added to the disconnect window to
    /// absorb short reconnects.
    #[env("BROADCAST_ON_DEMAND_OVERLAP_SECONDS")]
    pub broadcast_on_demand_overlap_seconds: Option<String>,

    /// `(int) env('BROADCAST_ON_DEMAND_STARTUP_WAIT_SECONDS', 8)`: how long a cold-started
    /// on-demand network's first playlist request waits for FFmpeg's first segments.
    #[env("BROADCAST_ON_DEMAND_STARTUP_WAIT_SECONDS")]
    pub broadcast_on_demand_startup_wait_seconds: Option<String>,

    /// `(int) env('BROADCAST_ON_DEMAND_STARTUP_POLL_MS', 400)`.
    #[env("BROADCAST_ON_DEMAND_STARTUP_POLL_MS")]
    pub broadcast_on_demand_startup_poll_ms: Option<String>,

    /// `(int) env('BROADCAST_ON_DEMAND_STARTUP_MIN_SEGMENTS', 3)`.
    #[env("BROADCAST_ON_DEMAND_STARTUP_MIN_SEGMENTS")]
    pub broadcast_on_demand_startup_min_segments: Option<String>,

    /// `(int) env('BROADCAST_ON_DEMAND_STARTUP_GRACE_SECONDS', 30)`: after a start, how long the
    /// broadcast counts as running before the proxy reports it.
    #[env("BROADCAST_ON_DEMAND_STARTUP_GRACE_SECONDS")]
    pub broadcast_on_demand_startup_grace_seconds: Option<String>,

    /// `env('BACKUP_ARCHIVE_PASSWORD')`: the password backup archives are encrypted with.
    #[env("BACKUP_ARCHIVE_PASSWORD")]
    pub backup_archive_password: Option<String>,

    /// `UPLOAD_MAX_MB`: the largest playlist, EPG or backup file that can be uploaded.
    #[env("UPLOAD_MAX_MB")]
    pub upload_max_mb: Option<String>,

    /// `env('PG_CLIENT_VERSION')`: the PostgreSQL client tools' major version backups dump and
    /// restore with, when an external server is newer than the bundled client.
    #[env("PG_CLIENT_VERSION")]
    pub pg_client_version: Option<String>,

    /// `env('PUSH_RELAY_URL', 'https://push-relay.sparkison.dev')`: the relay TV notifications
    /// are pushed to devices through.
    #[env("PUSH_RELAY_URL")]
    pub push_relay_url: Option<String>,

    /// `env('PUSH_RELAY_STATUS_MONITOR_URL')`: the relay's public status page.
    #[env("PUSH_RELAY_STATUS_MONITOR_URL")]
    pub push_relay_status_monitor_url: Option<String>,

    /// `env('APP_NAME', 'm3u editor')`.
    #[env("APP_NAME")]
    pub app_name: Option<String>,

    /// `env('AUTO_LOGIN', false)`: every request signed in as the admin
    /// (`AutoLoginMiddleware`).
    #[env("AUTO_LOGIN")]
    pub auto_login: Option<String>,

    /// `env('AUTO_LOGIN_EMAIL', 'admin@test.com')`: the user `AUTO_LOGIN` signs in as.
    #[env("AUTO_LOGIN_EMAIL")]
    pub auto_login_email: Option<String>,

    /// `env('LOGIN_PATH')`: the sign-in page's path, else `login`.
    #[env("LOGIN_PATH")]
    pub login_path: Option<String>,

    /// `env('REDIRECT_GUEST_TO_LOGIN', true)`.
    #[env("REDIRECT_GUEST_TO_LOGIN")]
    pub redirect_guest_to_login: Option<String>,

    /// `env('OIDC_ENABLED', false)`: the SSO sign-in (`config('services.oidc')`, with the
    /// `OIDC_*` options below; social login reads `OIDC_CLIENT_ID` and `OIDC_CLIENT_SECRET`).
    #[env("OIDC_ENABLED")]
    pub oidc_enabled: Option<String>,

    #[env("OIDC_ISSUER_URL")]
    pub oidc_issuer_url: Option<String>,

    #[env("OIDC_SCOPES")]
    pub oidc_scopes: Option<String>,

    #[env("OIDC_AUTO_REDIRECT")]
    pub oidc_auto_redirect: Option<String>,

    #[env("OIDC_AUTO_CREATE_USERS")]
    pub oidc_auto_create_users: Option<String>,

    #[env("OIDC_BUTTON_LABEL")]
    pub oidc_button_label: Option<String>,

    #[env("OIDC_HIDE_LOGIN_FORM")]
    pub oidc_hide_login_form: Option<String>,

    /// `env('MEDIA_SERVER_SYNC_TIMEOUT', 7200)`: a media server sync's job timeout, in seconds.
    #[env("MEDIA_SERVER_SYNC_TIMEOUT")]
    pub media_server_sync_timeout: Option<String>,

    /// `env('APP_LOCALE', 'en')`: the locale Spatie tag names are translated into.
    #[env("APP_LOCALE")]
    pub app_locale: Option<String>,

    /// `env('APP_ENV', 'production')`.
    #[env("APP_ENV")]
    pub app_env: Option<String>,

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

    /// `TZ`, which wins over the `app_timezone` setting.
    #[env("TZ")]
    pub tz: Option<String>,

    /// `env('APP_TIMEZONE')`: the timezone when neither `TZ` nor the setting names one.
    #[env("APP_TIMEZONE")]
    pub app_timezone: Option<String>,

    /// `env('M3U_PROXY_PUBLIC_URL')`: the proxy's public address.
    #[env("M3U_PROXY_PUBLIC_URL")]
    pub m3u_proxy_public_url: Option<String>,

    /// `env('M3U_PROXY_FAILOVER_RESOLVER_URL')`: the editor's address for the proxy's
    /// callbacks, over the failover resolver settings.
    #[env("M3U_PROXY_FAILOVER_RESOLVER_URL")]
    pub m3u_proxy_failover_resolver_url: Option<String>,

    /// `env('MEDIA_SERVER_PROXY_URL_VERSION', 1)`: the version every media proxy URL carries.
    #[env("MEDIA_SERVER_PROXY_URL_VERSION")]
    pub media_server_proxy_url_version: Option<String>,

    /// `env('SYNC_RUN_STALE_MINUTES', 20)`: how long a post-import sync run may go quiet
    /// before a new import replaces it.
    #[env("SYNC_RUN_STALE_MINUTES")]
    pub sync_run_stale_minutes: Option<String>,

    /// `env('MAX_CHANNELS', 50000)`: the M3U import's channel limit.
    #[env("MAX_CHANNELS")]
    pub max_channels: Option<String>,

    /// `env('PLAYLIST_DOWNLOAD_TIMEOUT', 900)`: seconds an M3U download may take.
    #[env("PLAYLIST_DOWNLOAD_TIMEOUT")]
    pub playlist_download_timeout: Option<String>,

    /// `env('EPG_DOWNLOAD_TIMEOUT', 900)`: seconds an EPG download may take.
    #[env("EPG_DOWNLOAD_TIMEOUT")]
    pub epg_download_timeout: Option<String>,

    /// `env('DISABLE_SYNC_LOGS', false)`.
    #[env("DISABLE_SYNC_LOGS")]
    pub disable_sync_logs: Option<String>,

    /// `env('PLAYLIST_TMDB_DYNAMIC_GROUPS', true)`: the sources' Dynamic Groups (TMDB).
    #[env("PLAYLIST_TMDB_DYNAMIC_GROUPS")]
    pub playlist_tmdb_dynamic_groups: Option<String>,

    /// `env('INVALIDATE_IMPORT')`: over the sync invalidation settings when set.
    #[env("INVALIDATE_IMPORT")]
    pub invalidate_import: Option<String>,

    #[env("INVALIDATE_IMPORT_THRESHOLD")]
    pub invalidate_import_threshold: Option<String>,

    #[env("INVALIDATE_IMPORT_SERIES_THRESHOLD")]
    pub invalidate_import_series_threshold: Option<String>,

    #[env("INVALIDATE_IMPORT_GROUP_THRESHOLD")]
    pub invalidate_import_group_threshold: Option<String>,

    /// `env('FAILED_RETRY_COOLDOWN_MINUTES')`: minutes before a failed sync retries, over the
    /// `failed_retry_cooldown_minutes` setting.
    #[env("FAILED_RETRY_COOLDOWN_MINUTES")]
    pub failed_retry_cooldown_minutes: Option<String>,

    /// `env('STUCK_PROCESSING_MINUTES', 240)`: minutes a processing playlist may go without an
    /// update before the scheduled refresh resets it.
    #[env("STUCK_PROCESSING_MINUTES")]
    pub stuck_processing_minutes: Option<String>,

    /// `env('LOGO_CACHE_EXPIRY_DAYS', 30)`: days a cached logo is kept by the daily cleanup.
    #[env("LOGO_CACHE_EXPIRY_DAYS")]
    pub logo_cache_expiry_days: Option<String>,

    /// `env('PUSH_RELAY_STALE_DAYS', 60)`: days a TV device or push token may go unseen before
    /// the daily prune removes it.
    #[env("PUSH_RELAY_STALE_DAYS")]
    pub push_relay_stale_days: Option<String>,

    /// `env('PLUGIN_RUN_RETENTION_DAYS', 7)`: days a finished plugin run is kept.
    #[env("PLUGIN_RUN_RETENTION_DAYS")]
    pub plugin_run_retention_days: Option<String>,

    /// `env('PLUGIN_STALE_HEARTBEAT_MINUTES', 15)`: minutes a running plugin run may go without a
    /// heartbeat before it's marked stale.
    #[env("PLUGIN_STALE_HEARTBEAT_MINUTES")]
    pub plugin_stale_heartbeat_minutes: Option<String>,

    /// `env('PLUGIN_STALE_MINIMUM_RUNTIME_MINUTES', 365)`: minutes a run with no heartbeat at all,
    /// or a queued run no worker took, waits before it's marked stale.
    #[env("PLUGIN_STALE_MINIMUM_RUNTIME_MINUTES")]
    pub plugin_stale_minimum_runtime_minutes: Option<String>,

    /// `env('PLUGINS_ENABLED', true)`: only an explicit false turns plugins off.
    #[env("PLUGINS_ENABLED")]
    pub plugins_enabled: Option<String>,

    /// `env('PLUGIN_INSTALL_MODE', 'normal')`: `dev` also reads `PLUGIN_DEV_DIRECTORIES`.
    #[env("PLUGIN_INSTALL_MODE")]
    pub plugin_install_mode: Option<String>,

    /// `env('PLUGIN_DEV_DIRECTORIES')`: comma separated directories of plugins being written,
    /// read in the `dev` install mode.
    #[env("PLUGIN_DEV_DIRECTORIES")]
    pub plugin_dev_directories: Option<String>,

    /// `env('PLUGIN_AUTO_TRUST_OFFICIAL', true)`: trust an official plugin installed from a
    /// trusted org's GitHub release without an admin's review.
    #[env("PLUGIN_AUTO_TRUST_OFFICIAL")]
    pub plugin_auto_trust_official: Option<String>,

    /// `env('PLUGIN_UPDATE_CHECK_ENABLED', true)`: check plugins' GitHub releases for updates.
    #[env("PLUGIN_UPDATE_CHECK_ENABLED")]
    pub plugin_update_check_enabled: Option<String>,

    /// `env('PLUGIN_UPDATE_CHECK_FREQUENCY', 4)`: hours between plugin update checks.
    #[env("PLUGIN_UPDATE_CHECK_FREQUENCY")]
    pub plugin_update_check_frequency: Option<String>,

    /// `env('PLUGIN_GITHUB_TOKEN')`: a GitHub token for the plugin update check, past the
    /// unauthenticated rate limit.
    #[env("PLUGIN_GITHUB_TOKEN")]
    pub plugin_github_token: Option<String>,

    /// `env('ALLOWED_PLAYLIST_DOMAINS')`: the URLs (wildcards allowed, comma separated) a
    /// source may use, over the `allowed_urls` setting.
    #[env("ALLOWED_PLAYLIST_DOMAINS")]
    pub allowed_playlist_domains: Option<String>,

    /// `env('NETWORK_BROADCAST_ENABLED', false)`: whether the network broadcast worker runs.
    #[env("NETWORK_BROADCAST_ENABLED")]
    pub network_broadcast_enabled: Option<String>,

    /// `env('GIT_COMMIT')` (`config('dev.git.commit')`): the build's commit, without a
    /// `.git-info` file.
    #[env("GIT_COMMIT")]
    pub git_commit: Option<String>,

    /// `env('LOG_DIR', storage_path('logs'))` (`config('app.log.dir')`): where Debug Logs
    /// reads the editor's log files.
    #[env("LOG_DIR")]
    pub log_dir: Option<String>,

    /// `env('REDIS_HOST', '127.0.0.1')` and `env('REDIS_SERVER_PORT')`, as System Health shows
    /// them (the connection itself is `config::redis`'s).
    #[env("REDIS_HOST")]
    pub redis_host: Option<String>,

    #[env("REDIS_SERVER_PORT")]
    pub redis_server_port: Option<String>,

    /// `env('SHOW_WAN_DETAILS')`: shows the server's WAN address in the top bar, over the
    /// `output_wan_address` setting.
    #[env("SHOW_WAN_DETAILS")]
    pub show_wan_details: Option<String>,

    /// `env('AUTO_RETRY_503_ENABLED', true)`: a sync the provider answered 5xx retries later.
    #[env("AUTO_RETRY_503_ENABLED")]
    pub auto_retry_503_enabled: Option<String>,

    #[env("AUTO_RETRY_503_MAX")]
    pub auto_retry_503_max: Option<String>,

    #[env("AUTO_RETRY_503_COOLDOWN_MINUTES")]
    pub auto_retry_503_cooldown_minutes: Option<String>,

    #[env("AUTO_RETRY_503_DELAY_MIN_SECONDS")]
    pub auto_retry_503_delay_min_seconds: Option<String>,

    #[env("AUTO_RETRY_503_DELAY_MAX_SECONDS")]
    pub auto_retry_503_delay_max_seconds: Option<String>,

    /// `env('M3U_PROXY_NORMALIZE_LIVE_OUTPUT', false)`.
    #[env("M3U_PROXY_NORMALIZE_LIVE_OUTPUT")]
    pub m3u_proxy_normalize_live_output: Option<String>,

    /// `env('ALLOW_PRIVATE_WEBHOOK_URLS', false)`: post process webhooks may reach private
    /// addresses.
    #[env("ALLOW_PRIVATE_WEBHOOK_URLS")]
    pub allow_private_webhook_urls: Option<String>,

    /// `ALLOW_PRIVATE_STREAM_CHECKS`: every user's stream checks (availability, probes,
    /// scrubbers) may reach private addresses, not only admins'.
    #[env("ALLOW_PRIVATE_STREAM_CHECKS")]
    pub allow_private_stream_checks: Option<String>,

    /// `ALLOW_PRIVATE_SOURCE_URLS`: every user's EPG and playlist sources may be downloaded from
    /// private addresses, not only admins'. Overrides the `allow_private_sources` setting.
    #[env("ALLOW_PRIVATE_SOURCE_URLS")]
    pub allow_private_source_urls: Option<String>,

    /// `env('HORIZON_QUEUE_MAX_PROCESSES')`: the editor's default queue pool, which sizes the
    /// stream probes' batches.
    #[env("HORIZON_QUEUE_MAX_PROCESSES")]
    pub horizon_queue_max_processes: Option<String>,

    /// `env('DB_CONNECTION', 'sqlite')`.
    #[env("DB_CONNECTION")]
    pub db_connection: Option<String>,

    /// `env('TRAKT_CLIENT_ID')`: the Trakt app watch history accounts sign in with.
    #[env("TRAKT_CLIENT_ID")]
    pub trakt_client_id: Option<String>,

    /// `env('SIMKL_CLIENT_ID')`.
    #[env("SIMKL_CLIENT_ID")]
    pub simkl_client_id: Option<String>,

    /// `env('MDBLIST_CLIENT_ID')`.
    #[env("MDBLIST_CLIENT_ID")]
    pub mdblist_client_id: Option<String>,
}

impl Editor {
    /// `config('dvr.ffmpeg_path')`
    pub fn dvr_ffmpeg_path(&self) -> String {
        self.dvr_ffmpeg_path.clone().unwrap_or_else(|| "/usr/bin/ffmpeg".into())
    }

    /// `config('dvr.comskip_path')`
    pub fn comskip_path(&self) -> String {
        self.dvr_comskip_path
            .clone()
            .unwrap_or_else(|| "/usr/local/bin/comskip".into())
    }

    /// `config('dvr.comskip_default_ini')`: `DVR_COMSKIP_INI`, else the editor's bundled
    /// `config/comskip.default.ini`.
    pub fn comskip_default_ini(&self) -> String {
        self.dvr_comskip_ini.clone().unwrap_or_else(|| {
            crate::support::version::base_path()
                .join("config/comskip.default.ini")
                .to_string_lossy()
                .into_owned()
        })
    }

    /// `config('dvr.comskip_timeout_seconds')`, as `(int)` reads it (0 for no cap).
    pub fn comskip_timeout_seconds(&self) -> i64 {
        self.dvr_comskip_timeout_seconds
            .as_deref()
            .map_or(0, crate::support::numbers::int)
    }

    /// `config('proxy.broadcast_on_demand_disconnect_seconds')`, as `(int)` reads it.
    pub fn broadcast_on_demand_disconnect_seconds(&self) -> i64 {
        self.broadcast_on_demand_disconnect_seconds
            .as_deref()
            .map_or(120, crate::support::numbers::int)
    }

    /// `config('proxy.broadcast_on_demand_overlap_seconds')`, as `(int)` reads it.
    pub fn broadcast_on_demand_overlap_seconds(&self) -> i64 {
        self.broadcast_on_demand_overlap_seconds
            .as_deref()
            .map_or(30, crate::support::numbers::int)
    }

    /// `config('proxy.broadcast_on_demand_startup_wait_seconds')`, as `(int)` reads it.
    pub fn broadcast_on_demand_startup_wait_seconds(&self) -> i64 {
        self.broadcast_on_demand_startup_wait_seconds
            .as_deref()
            .map_or(8, crate::support::numbers::int)
    }

    /// `config('proxy.broadcast_on_demand_startup_poll_ms')`, as `(int)` reads it.
    pub fn broadcast_on_demand_startup_poll_ms(&self) -> i64 {
        self.broadcast_on_demand_startup_poll_ms
            .as_deref()
            .map_or(400, crate::support::numbers::int)
    }

    /// `config('proxy.broadcast_on_demand_startup_min_segments')`, as `(int)` reads it.
    pub fn broadcast_on_demand_startup_min_segments(&self) -> i64 {
        self.broadcast_on_demand_startup_min_segments
            .as_deref()
            .map_or(3, crate::support::numbers::int)
    }

    /// `config('proxy.broadcast_on_demand_startup_grace_seconds')`, as `(int)` reads it.
    pub fn broadcast_on_demand_startup_grace_seconds(&self) -> i64 {
        self.broadcast_on_demand_startup_grace_seconds
            .as_deref()
            .map_or(30, crate::support::numbers::int)
    }

    /// `config('dvr.initial_lookahead_days')`, as `(int)` reads it.
    pub fn initial_lookahead_days(&self) -> i64 {
        self.dvr_initial_lookahead_days
            .as_deref()
            .map_or(14, crate::support::numbers::int)
    }

    /// `config('dvr.max_attempts_per_airing')`, as `(int)` reads it.
    pub fn max_attempts_per_airing(&self) -> i64 {
        self.dvr_max_attempts_per_airing
            .as_deref()
            .map_or(3, crate::support::numbers::int)
    }

    /// `config('dev.sync_run_stale_minutes')`, as `(int)` reads it.
    pub fn sync_run_stale_minutes(&self) -> i64 {
        self.sync_run_stale_minutes
            .as_deref()
            .map_or(20, crate::support::numbers::int)
    }

    /// `config('horizon.defaults.m3u-editor-queue.maxProcesses', 12)`: the environment's
    /// number when numeric, else 1 on SQLite (its database locks) and 12 otherwise.
    pub fn queue_max_processes(&self) -> usize {
        let fallback = if self.db_connection.as_deref().unwrap_or("sqlite") == "sqlite" {
            1
        } else {
            12
        };
        self.horizon_queue_max_processes
            .as_deref()
            .and_then(crate::support::numbers::numeric)
            .map_or(fallback, |value| (value as i64).max(0) as usize)
    }

    /// `config('services.{trakt,simkl,mdblist}.client_id')`: the env value when set, else the
    /// editor's own public app (none of them is a secret).
    pub fn watch_history_client_id(&self, provider: crate::models::WatchHistoryProvider) -> String {
        use crate::models::WatchHistoryProvider::{Mdblist, Simkl, Trakt};
        let (configured, default) = match provider {
            Trakt => (
                &self.trakt_client_id,
                "1b95226b593a8c4eb9c933c307fe8e7cf9f5e4d5d73d2d743d73dc33c6dbd84f",
            ),
            Simkl => (
                &self.simkl_client_id,
                "a3a6b6b8105c1df0ebce03f1c52665c4b664e7fc0368d3b4c81c94ef842f4f13",
            ),
            Mdblist => (&self.mdblist_client_id, "cATsHhss7WwiKfuocEVFrNZQgPuLJojA31UqC8rX"),
        };
        // `env() ?: default`: unset, empty or "0" falls back
        configured
            .clone()
            .filter(|id| !id.is_empty() && id != "0")
            .unwrap_or_else(|| default.to_owned())
    }

    /// `config('proxy.media_server_url_version')`.
    pub fn media_server_url_version(&self) -> i64 {
        self.media_server_proxy_url_version
            .as_deref()
            .map_or(1, crate::support::numbers::int)
    }

    /// `env('M3U_PROXY_PORT', 8085)`: set but empty is an empty port (PHP's `env()` keeps
    /// the empty string), which the section can't tell from unset.
    pub fn m3u_proxy_port(&self) -> Option<String> {
        match std::env::var_os("M3U_PROXY_PORT") {
            Some(_) => Some(self.m3u_proxy_port.clone().unwrap_or_default()),
            None => Some("8085".into()),
        }
    }

    /// `config('proxy.external_proxy_enabled')`: `! env('M3U_PROXY_ENABLED', false)`.
    pub fn external_proxy_enabled(&self) -> bool {
        !self
            .m3u_proxy_enabled
            .as_deref()
            .is_some_and(crate::xtream::features::php_env_truthy)
    }

    /// `config('proxy.m3u_proxy_host')` as `env('M3U_PROXY_HOST', 'localhost')` returns it:
    /// set but empty is `""`, and the `env()` keywords are their values.
    pub fn m3u_proxy_host_config(&self) -> Value {
        match std::env::var("M3U_PROXY_HOST") {
            Err(_) => Value::from("localhost"),
            Ok(value) => match value.to_lowercase().as_str() {
                "true" | "(true)" => Value::Bool(true),
                "false" | "(false)" => Value::Bool(false),
                "empty" | "(empty)" => Value::from(""),
                "null" | "(null)" => Value::Null,
                _ => Value::from(value),
            },
        }
    }

    /// `config('dev.max_channels')`, as `(int)` reads it.
    pub fn max_channels(&self) -> i64 {
        Self::int_or(self.max_channels.as_deref(), 50000)
    }

    /// `(int) config('dev.playlist_download_timeout', 900)`.
    pub fn playlist_download_timeout(&self) -> i64 {
        Self::int_or(self.playlist_download_timeout.as_deref(), 900)
    }

    /// `(int) config('dev.epg_download_timeout', 900)`.
    pub fn epg_download_timeout(&self) -> i64 {
        Self::int_or(self.epg_download_timeout.as_deref(), 900)
    }

    /// `config('dev.disable_sync_logs', false)`, truthy.
    pub fn sync_logs_disabled(&self) -> bool {
        self.disable_sync_logs
            .as_deref()
            .is_some_and(crate::xtream::features::php_env_truthy)
    }

    /// `config('feature.playlist_tmdb_dynamic_groups')`.
    pub fn tmdb_dynamic_groups_enabled(&self) -> bool {
        self.playlist_tmdb_dynamic_groups
            .as_deref()
            .is_none_or(crate::xtream::features::php_env_truthy)
    }

    /// `config('dev.invalidate_import')` and its thresholds, or `None` when the switch isn't
    /// set (the General Settings decide). An unset threshold reads `(int) null`: 0.
    pub fn invalidate_import(&self) -> Option<crate::playlist::import::complete::Invalidation> {
        let enabled = Self::env_value(self.invalidate_import.as_deref())?;
        let threshold = |value: Option<&str>| Self::env_value(value).map_or(0, crate::support::numbers::int);
        Some(crate::playlist::import::complete::Invalidation {
            enabled: crate::xtream::features::php_env_truthy(enabled),
            threshold: threshold(self.invalidate_import_threshold.as_deref()),
            group_threshold: threshold(self.invalidate_import_group_threshold.as_deref()),
            series_threshold: threshold(self.invalidate_import_series_threshold.as_deref()),
        })
    }

    /// `config('dev.auto_retry_503_*')`: enabled, max retries, cooldown minutes and the delay
    /// range in seconds.
    pub fn auto_retry_503(&self) -> (bool, i64, i64, i64, i64) {
        (
            self.auto_retry_503_enabled
                .as_deref()
                .is_none_or(crate::xtream::features::php_env_truthy),
            Self::int_or(self.auto_retry_503_max.as_deref(), 3),
            Self::int_or(self.auto_retry_503_cooldown_minutes.as_deref(), 10),
            Self::int_or(self.auto_retry_503_delay_min_seconds.as_deref(), 300),
            Self::int_or(self.auto_retry_503_delay_max_seconds.as_deref(), 900),
        )
    }

    /// `config('dev.failed_retry_cooldown_minutes')`: `None` when unset, or `0` (PHP's `?:`).
    pub fn failed_retry_cooldown_minutes(&self) -> Option<i64> {
        Self::env_value(self.failed_retry_cooldown_minutes.as_deref())
            .map(crate::support::numbers::int)
            .filter(|minutes| *minutes != 0)
    }

    /// `config('dev.stuck_processing_minutes')`.
    pub fn stuck_processing_minutes(&self) -> i64 {
        Self::int_or(self.stuck_processing_minutes.as_deref(), 240)
    }

    /// `config('services.push_relay.stale_days')`.
    pub fn push_relay_stale_days(&self) -> i64 {
        Self::int_or(self.push_relay_stale_days.as_deref(), 60)
    }

    /// `config('plugins.run_retention_days')`.
    pub fn plugin_run_retention_days(&self) -> i64 {
        Self::int_or(self.plugin_run_retention_days.as_deref(), 7)
    }

    /// `config('plugins.stale_run.heartbeat_minutes')`: below 1 falls back to the default.
    pub fn plugin_stale_heartbeat_minutes(&self) -> i64 {
        Some(Self::int_or(self.plugin_stale_heartbeat_minutes.as_deref(), 15))
            .filter(|minutes| *minutes >= 1)
            .unwrap_or(15)
    }

    /// `config('plugins.stale_run.minimum_runtime_minutes')`: below 1 falls back to the default.
    pub fn plugin_stale_minimum_runtime_minutes(&self) -> i64 {
        Some(Self::int_or(self.plugin_stale_minimum_runtime_minutes.as_deref(), 365))
            .filter(|minutes| *minutes >= 1)
            .unwrap_or(365)
    }

    /// `config('plugins.enabled')`.
    pub fn plugins_enabled(&self) -> bool {
        self.plugins_enabled
            .as_deref()
            .is_none_or(|value| !matches!(value.trim().to_lowercase().as_str(), "false" | "(false)" | "0"))
    }

    /// `config('plugins.auto_trust_official')`.
    pub fn plugin_auto_trust_official(&self) -> bool {
        Self::env_value(self.plugin_auto_trust_official.as_deref()).is_none_or(crate::xtream::features::php_env_truthy)
    }

    /// `config('plugins.update_check.enabled')`.
    pub fn plugin_update_check_enabled(&self) -> bool {
        Self::env_value(self.plugin_update_check_enabled.as_deref()).is_none_or(crate::xtream::features::php_env_truthy)
    }

    /// `config('plugins.update_check.frequency_hours')`, at least 1.
    pub fn plugin_update_check_frequency(&self) -> i64 {
        Self::int_or(self.plugin_update_check_frequency.as_deref(), 4).max(1)
    }

    /// `config('plugins.update_check.github_token')`.
    pub fn plugin_github_token(&self) -> Option<String> {
        Self::env_value(self.plugin_github_token.as_deref())
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(str::to_owned)
    }

    /// `config('plugins.dev_directories')`, in the `dev` install mode only.
    pub fn plugin_dev_directories(&self) -> Vec<String> {
        if self.plugin_install_mode.as_deref().map(str::trim) != Some("dev") {
            return Vec::new();
        }
        self.plugin_dev_directories
            .as_deref()
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|directory| !directory.is_empty())
            .map(str::to_owned)
            .collect()
    }

    /// `config('app.logo_cache_expiry_days')`.
    pub fn logo_cache_expiry_days(&self) -> i64 {
        Self::int_or(self.logo_cache_expiry_days.as_deref(), 30)
    }

    /// `config('dev.allowed_playlist_domains')`, split on commas: `None` when unset or empty.
    pub fn allowed_playlist_domains(&self) -> Option<Vec<String>> {
        Self::env_value(self.allowed_playlist_domains.as_deref())
            .filter(|domains| !domains.is_empty())
            .map(|domains| domains.split(',').map(|domain| domain.trim().to_owned()).collect())
    }

    /// `config('dev.show_wan_details')` as a bool: `None` when unset.
    pub fn show_wan_details(&self) -> Option<bool> {
        Self::env_value(self.show_wan_details.as_deref()).map(crate::xtream::features::php_env_truthy)
    }

    /// `config('app.log.dir')`: `LOG_DIR`, else the editor's `storage/logs`.
    pub fn log_dir(&self) -> std::path::PathBuf {
        self.log_dir_under(&crate::support::version::base_path())
    }

    /// [`log_dir`](Self::log_dir) under the editor's base path, for a configuration still being
    /// built (`app.rs`'s daily log channel).
    pub fn log_dir_under(&self, base: &std::path::Path) -> std::path::PathBuf {
        Self::env_value(self.log_dir.as_deref()).map_or_else(|| base.join("storage/logs"), std::path::PathBuf::from)
    }

    /// `config('app.network_broadcast_enabled')`: off unless set true.
    pub fn network_broadcast_enabled(&self) -> bool {
        Self::env_value(self.network_broadcast_enabled.as_deref()).is_some_and(crate::xtream::features::php_env_truthy)
    }

    /// `config('dev.timezone')` (`TZ`): `None` when unset or empty.
    pub fn timezone_override(&self) -> Option<&str> {
        Self::env_value(self.tz.as_deref()).filter(|zone| !zone.is_empty())
    }

    /// An `env()` value, `None` when unset or `null`.
    fn env_value(value: Option<&str>) -> Option<&str> {
        value.filter(|value| !matches!(value.trim().to_lowercase().as_str(), "null" | "(null)"))
    }

    /// `(int) env(..., $default)`.
    fn int_or(value: Option<&str>, default: i64) -> i64 {
        Self::env_value(value).map_or(default, crate::support::numbers::int)
    }

    /// The largest file upload in megabytes: 1024, as the PHP app's, when it's unset or below 1.
    pub fn upload_max_megabytes(&self) -> usize {
        const TERABYTE: i64 = 1024 * 1024;
        match Self::int_or(self.upload_max_mb.as_deref(), 0) {
            ..1 => 1024,
            megabytes => megabytes.min(TERABYTE) as usize,
        }
    }

    /// `config('proxy.allow_private_webhook_urls')`.
    pub fn private_webhook_urls_allowed(&self) -> bool {
        self.allow_private_webhook_urls
            .as_deref()
            .is_some_and(crate::xtream::features::php_env_truthy)
    }

    /// Whether a non-admin's EPG and playlist sources may be on private addresses too: `None`
    /// when unset, which leaves it to the setting (`network_guard::private_sources_allowed()`).
    pub fn private_source_urls_allowed(&self) -> Option<bool> {
        Self::env_value(self.allow_private_source_urls.as_deref()).map(crate::xtream::features::php_env_truthy)
    }

    /// Whether a non-admin's stream checks may reach private addresses too.
    pub fn private_stream_checks_allowed(&self) -> bool {
        self.allow_private_stream_checks
            .as_deref()
            .is_some_and(crate::xtream::features::php_env_truthy)
    }

    /// `config('proxy.normalize_live_output')`: `filter_var(..., FILTER_VALIDATE_BOOLEAN)`.
    pub fn normalize_live_output(&self) -> bool {
        self.m3u_proxy_normalize_live_output
            .as_deref()
            .is_some_and(|value| matches!(value.trim().to_lowercase().as_str(), "1" | "true" | "on" | "yes"))
    }
}

/// The section, from the running application's configuration.
pub fn editor() -> Editor {
    laravel::config().section::<Editor>().clone()
}
