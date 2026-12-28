<?php

namespace App\Settings;

use App\Enums\ImageProfile;
use Filament\Support\Enums\Width;
use Spatie\LaravelSettings\Settings;

class GeneralSettings extends Settings
{
    // Notification settings
    public ?bool $suppress_success_notifications = false;

    // General UI settings
    public ?string $navigation_position = 'left';

    public ?bool $show_breadcrumbs = true;

    public ?bool $show_queue_indicator = true;

    public ?bool $privacy_mode = false;

    public ?bool $show_logs = false;

    public ?bool $show_api_docs = false;

    public ?bool $show_queue_manager = false;

    public ?string $content_width = Width::ScreenExtraLarge->value;

    public ?bool $output_wan_address = false;

    public ?string $xtream_api_message = '';

    public ?array $xtream_api_details = null;

    // MediaFlow proxy settings
    public ?string $mediaflow_proxy_url = null;

    public ?string $mediaflow_proxy_port = null;

    public ?string $mediaflow_proxy_password = null;

    public ?string $mediaflow_proxy_user_agent = null;

    public ?bool $mediaflow_proxy_playlist_user_agent = false;

    public ?bool $mediaflow_proxy_rewrite_stream_urls = false;

    // M3U Proxy settings
    public ?bool $enable_failover_resolver = false;

    public ?string $failover_resolver_url = null;

    public ?int $default_stream_profile_id = null;

    public ?int $default_vod_stream_profile_id = null;

    // Default stream file setting profile IDs
    public ?int $default_series_stream_file_setting_id = null;

    public ?int $default_vod_stream_file_setting_id = null;

    public ?string $url_override = null;

    public ?bool $url_override_include_logos = true;

    public ?bool $proxy_stop_oldest_on_limit = false;

    // Null keeps the legacy ENV default until the proxy settings page is saved.
    public ?bool $proxy_normalize_live_output = null;

    public string $proxy_normalization_encoder = 'cpu';

    // Record who watched what through the proxy (Proxy > Watch History).
    public bool $proxy_track_watch_history = false;

    public int $proxy_watch_history_retention_days = 30;

    // Silence detection - detect silent audio streams and trigger failover
    public ?bool $enable_silence_detection = false;

    public ?float $silence_threshold_db = -50.0;

    public ?float $silence_duration = 3.0;

    public ?float $silence_check_interval = 10.0;

    public ?int $silence_failover_threshold = 3;

    public ?float $silence_monitoring_grace_period = 15.0;

    // Failover fail conditions - mark playlists invalid on specific HTTP status codes
    public ?bool $failover_fail_conditions_enabled = false;

    public ?array $failover_fail_conditions = null;

    public ?int $failover_fail_conditions_timeout = 5;

    // Retry the same stream URL once before failing over when a provider drops a healthy live stream
    public ?bool $silent_close_retry_enabled = false;

    public ?int $silent_close_retry_window = 60;

    // Logo cache and placeholders
    public ?bool $logo_cache_permanent = false;

    // Cached content downloads. `enable_cache` gates both new downloads and
    // serving already-cached files.
    public ?bool $enable_cache = false;

    // automatic | never-expire | manual (playlists can override).
    public ?string $cache_retention_mode = 'automatic';

    // Default for the per-playlist "Share cache across playlists" toggle.
    public ?bool $default_share_cache_across_playlists = false;

    public ?string $logo_placeholder_url = null;

    public ?string $episode_placeholder_url = null;

    public ?string $vod_series_poster_placeholder_url = null;

    public ?array $managed_logo_assets = null;

    public ?bool $logo_repository_enabled = false;

    // Artwork image optimization (Settings > Assets). PROXY_IMAGE_RESIZE_* env vars override these.
    public ?bool $image_optimization_enabled = true;

    public ?int $image_poster_width = 600;

    public ?int $image_backdrop_width = 1280;

    public ?int $image_title_logo_width = 800;

    public ?int $image_photo_width = 300;

    public ?int $image_quality = null;

    // SMTP settings
    public ?string $smtp_host = null;

    public ?int $smtp_port = null;

    public ?string $smtp_username = null;

    public ?string $smtp_password = null;

    public ?string $smtp_encryption = null; // e.g. 'tls', 'ssl', or null

    public ?string $smtp_from_address = null;

    // Stream file sync options
    public ?bool $stream_file_sync_enabled = false;

    public ?bool $stream_file_sync_include_category = false;

    public ?bool $stream_file_sync_include_series = false;

    public ?bool $stream_file_sync_include_season = false;

    public ?string $stream_file_sync_location = null;

    public ?array $stream_file_sync_path_structure = null;

    // Stream file sync filename options
    public ?array $stream_file_sync_filename_metadata = null;

    public ?bool $stream_file_sync_filename_year = false;

    public ?bool $stream_file_sync_filename_resolution = false;

    public ?bool $stream_file_sync_filename_codec = false;

    public ?bool $stream_file_sync_filename_tmdb_id = false;

    public ?string $stream_file_sync_tmdb_id_format = 'square';

    public ?bool $stream_file_sync_clean_special_chars = true;

    public ?bool $stream_file_sync_remove_consecutive_chars = true;

    public ?string $stream_file_sync_replace_char = 'space';

    // Stream file sync name filtering options
    public ?bool $stream_file_sync_name_filter_enabled = false;

    public ?array $stream_file_sync_name_filter_patterns = null;

    // Series NFO file generation
    public ?bool $stream_file_sync_generate_nfo = false;

    // VOD stream file sync options
    public ?bool $vod_stream_file_sync_enabled = false;

    public ?bool $vod_stream_file_sync_include_series = false;

    public ?bool $vod_stream_file_sync_include_season = false;

    public ?string $vod_stream_file_sync_location = null;

    public ?array $vod_stream_file_sync_path_structure = null;

    // VOD stream file sync filename options
    public ?array $vod_stream_file_sync_filename_metadata = null;

    public ?bool $vod_stream_file_sync_filename_year = false;

    public ?bool $vod_stream_file_sync_filename_resolution = false;

    public ?bool $vod_stream_file_sync_filename_codec = false;

    public ?bool $vod_stream_file_sync_filename_tmdb_id = false;

    public ?string $vod_stream_file_sync_tmdb_id_format = 'square';

    public ?bool $vod_stream_file_sync_clean_special_chars = true;

    public ?bool $vod_stream_file_sync_remove_consecutive_chars = true;

    public ?string $vod_stream_file_sync_replace_char = 'space';

    // VOD stream file sync name filtering options
    public ?bool $vod_stream_file_sync_name_filter_enabled = false;

    public ?array $vod_stream_file_sync_name_filter_patterns = null;

    // VOD NFO file generation
    public ?bool $vod_stream_file_sync_generate_nfo = false;

    // Video player options
    public ?int $max_concurrent_floating_players = null;

    public ?bool $force_video_player_proxy = false;

    // Resolve m3u-proxy public URL at request time when not explicitly configured
    public ?bool $m3u_proxy_public_url_auto_resolve = false;

    // Sync options
    public ?bool $invalidate_import = false;

    public ?int $invalidate_import_threshold = 100;

    public ?int $invalidate_import_group_threshold = 50;

    public ?int $invalidate_import_series_threshold = 100;

    public ?int $failed_retry_cooldown_minutes = 15;

    // Backup options
    public ?bool $auto_backup_database = false;

    public ?string $auto_backup_database_schedule = null;

    public ?int $auto_backup_database_max_backups = 5;

    public ?int $auto_backup_database_delete_after_days = 0;

    // Provider request delay options
    public ?bool $enable_provider_request_delay = false;

    public ?int $provider_request_delay_ms = 500;

    public ?int $provider_max_concurrent_requests = 2;

    // TMDB integration settings
    public ?string $tmdb_api_key = null;

    public ?bool $tmdb_auto_lookup_on_import = false;

    public ?string $tmdb_auto_lookup_all_new = 'enabled';

    public ?bool $tmdb_auto_enrich_on_fetch = false;

    public ?int $tmdb_rate_limit = 40;

    // Lets users who aren't admins use servers and channels on private addresses
    public bool $allow_private_addresses = false;

    // The same for their playlist, Xtream and EPG sources, unless ALLOW_PRIVATE_SOURCE_URLS is set
    public bool $allow_private_sources = false;

    // AIOStreams integration settings
    public ?int $aiostreams_rate_limit = 20;

    public ?int $aiostreams_max_failover_candidates = 3;

    // Sports providers (ESPN's unofficial public API, TheSportsDB) for the M3U TV Sports screen
    public ?bool $sports_espn_enabled = false;

    public ?string $sports_espn_api_url = null;

    public ?bool $sports_tsdb_enabled = false;

    public ?string $sports_tsdb_api_key = null;

    /** The leagues Sports uses, as league ids. Empty means every league the providers carry. */
    public ?array $sports_league_ids = null;

    public ?string $tmdb_language = 'en-US';

    public ?int $tmdb_confidence_threshold = 80;

    public ?int $tmdb_min_vote_count = 25;

    public ?bool $tmdb_auto_create_groups = false;

    // Network broadcast settings
    public ?int $broadcast_max_concurrent = 10;

    // Allowed playlist URL settings
    public ?array $allowed_urls = null;

    // Display & formatting settings
    public ?string $app_timezone = null;

    public ?string $date_format = null;

    // Copilot / AI assistant settings
    public ?bool $copilot_enabled = false;

    public ?bool $copilot_mgmt_enabled = false;

    public ?string $copilot_provider = null;

    public ?string $copilot_model = null;

    public ?string $copilot_api_key = null;

    public ?string $copilot_url = null;

    public ?string $copilot_system_prompt = null;

    public ?array $copilot_global_tools = null;

    public ?array $copilot_quick_actions = null;

    // Alerts - Slack / Discord / Telegram / Email integration
    public ?bool $discord_alerts_enabled = false;

    public ?string $discord_webhook_url = null;

    public ?bool $slack_alerts_enabled = false;

    public ?string $slack_webhook_url = null;

    public ?bool $telegram_alerts_enabled = false;

    public ?string $telegram_bot_token = null;

    public ?string $telegram_chat_id = null;

    /** Send alerts by email, using the shared SMTP settings (Settings > SMTP) */
    public ?bool $email_alerts_enabled = false;

    /** @var array<int, string>|null Email addresses that receive alerts */
    public ?array $email_alerts_recipients = null;

    /** Forward queued job failures to enabled alert channels */
    public ?bool $alerts_on_job_failed = false;

    /** Forward playlist import failures to enabled alert channels */
    public ?bool $alerts_on_import_failed = false;

    /** Forward invalidated playlist syncs to enabled alert channels */
    public ?bool $alerts_on_sync_invalidated = false;

    /** Notify playlist owners before an Xtream provider subscription expires */
    public ?bool $alerts_on_subscription_expiring = false;

    /** Number of days before expiry that a subscription warning is sent */
    public ?int $subscription_expiry_warning_days = 7;

    /**
     * TV App notification channels available for subscription.
     * Each entry: ['name' => 'channel_slug', 'label' => 'Optional display label'].
     * Empty array means no predefined channels (discovery only via received notifications).
     */
    public array $tv_notification_channels = [];

    // Mobile push notifications (m3u-push-relay) - on by default, since the
    // app ships pointed at a working community relay (see config/services.php).
    // The relay URL itself is config-only (not exposed here) - see PushRelayService.
    public ?bool $push_relay_enabled = true;

    // App output toggle for xAPI integration
    // This setting allows users to enable or disable the app output for xAPI integration.
    public ?bool $app_output_enabled = true;

    // Trakt-style device pairing (M3U TV onboarding without typing a password
    // on the remote). Also requires app_output_enabled, since all M3U TV
    // features depend on the enhanced Xtream API output.
    public ?bool $device_pairing_enabled = true;

    // Admin-managed navigation menu (Settings > Navigation) - global, applies to all users.
    // 'default' | 'simplified' | 'custom'. Informational only: records which preset the
    // live admin_nav_layout last came from.
    public ?string $admin_nav_active_preset = 'default';

    /**
     * Live order/visibility override applied to the admin sidebar for all users.
     * Null means "use the canonical Default order with nothing hidden".
     *
     * Shape: ['groups' => ['order' => [...], 'hidden' => [...]], 'items' => ['<group_key>' => ['order' => [...], 'hidden' => [...]]]].
     */
    public ?array $admin_nav_layout = null;

    /**
     * Minutes a failed playlist or EPG sync waits before it is retried. The
     * FAILED_RETRY_COOLDOWN_MINUTES environment variable overrides the saved setting.
     */
    public function failedRetryCooldownMinutes(): int
    {
        return (int) (config('dev.failed_retry_cooldown_minutes') ?: ($this->failed_retry_cooldown_minutes ?: 15));
    }

    /**
     * Whether cached artwork is downscaled to its profile size. The
     * PROXY_IMAGE_RESIZE_ENABLED environment variable overrides the saved setting.
     */
    public function imageOptimizationEnabled(): bool
    {
        return (bool) (config('proxy.image_resize_enabled') ?? $this->image_optimization_enabled ?? true);
    }

    /**
     * Max width cached artwork is stored at for [$profile], capped by
     * PROXY_IMAGE_RESIZE_MAX. The profile's env var overrides the saved setting.
     */
    public function imageProfileWidth(ImageProfile $profile): int
    {
        $width = (int) (config($profile->configKey()) ?: ($this->{$profile->settingKey()} ?: $profile->defaultWidth()));

        return max(1, min($width, (int) config('proxy.image_resize_max', 1920)));
    }

    /**
     * Encoder quality (1-100) for optimized artwork, or null for the image
     * driver's default. PROXY_IMAGE_RESIZE_QUALITY overrides the saved setting.
     */
    public function imageQuality(): ?int
    {
        $quality = (int) (config('proxy.image_resize_quality') ?: $this->image_quality);

        return $quality > 0 ? min($quality, 100) : null;
    }

    public static function group(): string
    {
        return 'general';
    }
}
