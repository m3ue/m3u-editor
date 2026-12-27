<?php

namespace App\Models;

use App\Enums\EpgSourceType;
use App\Enums\PlaylistChannelId;
use App\Enums\PlaylistSourceType;
use App\Enums\SeriesProbeScope;
use App\Enums\Status;
use App\Jobs\MatchMediaServerSources;
use App\Jobs\SyncSeriesStrmFiles;
use App\Jobs\SyncVodStrmFiles;
use App\Jobs\UpdateXtreamStats;
use App\Services\DvrVodIntegrationService;
use App\Settings\GeneralSettings;
use App\Traits\HasDefaultAuth;
use App\Traits\ShortUrlTrait;
use Carbon\CarbonInterface;
use Cron\CronExpression;
use Illuminate\Database\Eloquent\Casts\Attribute;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Database\Eloquent\Factories\HasFactory;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Database\Eloquent\Relations\BelongsTo;
use Illuminate\Database\Eloquent\Relations\BelongsToMany;
use Illuminate\Database\Eloquent\Relations\HasMany;
use Illuminate\Database\Eloquent\Relations\HasOne;
use Illuminate\Database\Eloquent\Relations\MorphMany;
use Illuminate\Database\Eloquent\Relations\MorphToMany;
use Illuminate\Support\Facades\Cache;

class Playlist extends Model
{
    use HasDefaultAuth;
    use HasFactory;
    use ShortUrlTrait;

    /**
     * Raw provider data, kept out of the form state Filament sends to the browser.
     *
     * @var list<string>
     */
    protected $hidden = ['xtream_status'];

    /**
     * The attributes that should be cast to native types.
     *
     * @var array
     */
    protected $casts = [
        'id' => 'integer',
        'channels' => 'integer',
        'synced' => 'datetime',
        'uploads' => 'array',
        'user_id' => 'integer',
        'sync_time' => 'float',
        'processing' => 'array',
        'dummy_epg' => 'boolean',
        'dummy_epg_days' => 'integer',
        'dummy_epg_fallback_order' => 'array',
        'output_tvg_type' => 'boolean',
        'import_prefs' => 'array',
        'groups' => 'array',
        'xtream_config' => 'array',
        'xtream_fallback_urls' => 'array',
        'xtream_status' => 'array',
        'short_urls' => 'array',
        'proxy_options' => 'array',
        'short_urls_enabled' => 'boolean',
        'backup_before_sync' => 'boolean',
        'hdhr_enabled' => 'boolean',
        'm3u_enabled' => 'boolean',
        'xapi_enabled' => 'boolean',
        'xmltv_enabled' => 'boolean',
        'sync_logs_enabled' => 'boolean',
        'include_series_in_m3u' => 'boolean',
        'include_vod_in_m3u' => 'boolean',
        'sort_by_channel_number' => 'boolean',
        'auto_fetch_series_metadata' => 'boolean',
        'auto_sync_series_stream_files' => 'boolean',
        'preserve_series_metadata' => 'boolean',
        'preserve_vod_metadata' => 'boolean',
        'auto_merge_channels_enabled' => 'boolean',
        'auto_merge_deactivate_failover' => 'boolean',
        'auto_merge_config' => 'array',
        'auto_probe_streams' => 'boolean',
        'reclassify_vod_groups_to_tmdb_genres' => 'boolean',
        'reclassify_series_categories_to_tmdb_genres' => 'boolean',
        'prefer_media_server_sources' => 'boolean',
        'auto_probe_streams_only_unprobed' => 'boolean',
        'auto_probe_streams_include_disabled' => 'boolean',
        'auto_probe_vod_streams' => 'boolean',
        'auto_probe_vod_streams_only_unprobed' => 'boolean',
        'auto_probe_vod_streams_include_disabled' => 'boolean',
        'auto_probe_vod_streams_retry_failed_days' => 'integer',
        'auto_probe_vod_streams_failure_threshold' => 'integer',
        'auto_probe_series_scope' => SeriesProbeScope::class,
        'probe_use_batching' => 'boolean',
        'probe_timeout' => 'integer',
        'find_replace_rules' => 'array',
        'url_find_replace_rules' => 'array',
        'sort_alpha_config' => 'array',
        'channel_enable_rules' => 'array',
        'auto_sync_to_custom_config' => 'array',
        'dynamic_groups_config' => 'array',
        'emby_config' => 'array',
        'custom_headers' => 'array',
        'strict_live_ts' => 'boolean',
        'use_sticky_session' => 'boolean',
        'profiles_enabled' => 'boolean',
        'bypass_provider_limits' => 'boolean',
        'enable_provider_affinity' => 'boolean',
        'profiles_redirect' => 'boolean',
        'profiles_redirect_poll_provider' => 'boolean',
        'profiles_redirect_cache_seconds' => 'integer',
        'profiles_redirect_hold_seconds' => 'integer',
        'is_network_playlist' => 'boolean',
        'status' => Status::class,
        'id_channel_by' => PlaylistChannelId::class,
        'source_type' => PlaylistSourceType::class,
        'disable_catchup' => 'boolean',
        'disable_m3u_xtream_format' => 'boolean',
        'enable_channels' => 'boolean',
        'enable_vod_channels' => 'boolean',
        'enable_series' => 'boolean',
        'auto_retry_503_count' => 'integer',
        'auto_retry_503_last_at' => 'datetime',
        'auto_resync_on_failure' => 'boolean',
        'auto_resync_retries' => 'integer',
        'resync_attempt' => 'integer',
        'share_cache_across_playlists' => 'boolean',
        'cache_prefetch_episodes' => 'integer',
        'cache_prefetch_keep_days' => 'integer',
    ];

    protected static function booted(): void
    {
        // Rebuild (or clear) media source matches whenever the toggle flips.
        // On → match the current content; off → the rebuild deletes the rows.
        // Uses the job's own ::dispatch (not the global dispatch() helper):
        // the helper's PendingDispatch path acquires ShouldBeUnique locks
        // before the bus fake sees the job, which silently drops it in tests.
        static::updated(function (Playlist $playlist): void {
            if ($playlist->wasChanged('prefer_media_server_sources')) {
                MatchMediaServerSources::dispatch($playlist->id);
            }

            // Stored links follow the default login: legacy DVR VOD URLs carrying the
            // owner login are re-signed, and STRM files are rewritten with the new
            // internal password (HasDefaultAuth rotates the secret on every change).
            if ($playlist->wasChanged(['default_auth_mode', 'internal_auth_secret'])) {
                app(DvrVodIntegrationService::class)->refreshStreamUrls($playlist);
                $playlist->dispatchStrmRefresh();
            }
        });
    }

    /**
     * Rewrite this playlist's STRM files outside a sync run, for whichever of its
     * VOD/series STRM syncs are enabled.
     */
    public function dispatchStrmRefresh(): void
    {
        if ($this->auto_sync_vod_stream_files) {
            dispatch(new SyncVodStrmFiles(notify: false, playlist: $this));
        }

        if ($this->auto_sync_series_stream_files) {
            dispatch(new SyncSeriesStrmFiles(
                notify: false,
                playlist_id: $this->id,
                user_id: $this->user_id,
            ));
        }
    }

    public function getFolderPathAttribute(): string
    {
        return "playlist/{$this->uuid}";
    }

    /**
     * The playlist's sync schedule as a cron expression ("24hr" is stored as a legacy alias).
     */
    public function syncCronExpression(): CronExpression
    {
        return new CronExpression(self::normalizeSyncInterval($this->sync_interval));
    }

    /**
     * Next time a regular scheduled sync would run after the given moment, or null
     * when the stored interval is missing or not a valid cron expression.
     */
    public function nextScheduledSyncAfter(CarbonInterface $from): ?CarbonInterface
    {
        return self::nextSyncForInterval($this->sync_interval, $from);
    }

    /**
     * Next run of a sync interval after the given moment (defaults to now), or null
     * when the interval is missing or not a valid cron expression. Static so forms can
     * preview an unsaved interval.
     */
    public static function nextSyncForInterval(?string $interval, ?CarbonInterface $from = null): ?CarbonInterface
    {
        $from ??= now();
        $expression = self::normalizeSyncInterval($interval);

        if ($expression === '' || ! CronExpression::isValidExpression($expression)) {
            return null;
        }

        return $from->copy()->setTimestamp(
            (new CronExpression($expression))->getNextRunDate($from->toDateTimeImmutable())->getTimestamp()
        );
    }

    private static function normalizeSyncInterval(?string $interval): string
    {
        return $interval === '24hr' ? '0 0 * * *' : (string) $interval;
    }

    /**
     * Effective cache retention mode: this playlist's override when set,
     * otherwise the global `general.cache_retention_mode` (default
     * `automatic`). Values: automatic, never-expire, manual.
     */
    public function effectiveCacheRetentionMode(): string
    {
        $override = $this->cache_retention_mode;
        if (is_string($override) && $override !== '') {
            return $override;
        }

        $global = app(GeneralSettings::class)->cache_retention_mode ?? null;

        return is_string($global) && $global !== '' ? $global : 'automatic';
    }

    public function getFilePathAttribute(): string
    {
        return "playlist/{$this->uuid}/playlist.m3u";
    }

    public function isProcessing(): bool
    {
        return collect($this->processing ?? [])->values()->contains(true);
    }

    public function isProcessingLive(): bool
    {
        return $this->processing['live_processing'] ?? false;
    }

    public function isProcessingVod(): bool
    {
        return $this->processing['vod_processing'] ?? false;
    }

    public function isProcessingSeries(): bool
    {
        return $this->processing['series_processing'] ?? false;
    }

    /**
     * Returns true if this playlist is backed by a media server integration
     * (Emby, Jellyfin, Plex, LocalMedia). Standard playlists (m3u, xtream, local, null)
     * return false.
     */
    public function isMediaServerPlaylist(): bool
    {
        return in_array($this->source_type, [
            PlaylistSourceType::Emby,
            PlaylistSourceType::Jellyfin,
            PlaylistSourceType::Plex,
            PlaylistSourceType::LocalMedia,
            PlaylistSourceType::AIOStreams,
        ]);
    }

    /**
     * @return BelongsTo<User, $this>
     */
    public function user(): BelongsTo
    {
        return $this->belongsTo(User::class);
    }

    /**
     * The server file path this playlist's url names, when it may be read.
     * Only admin-owned playlists may read one: imported lines become channel
     * URLs, so for anyone else it would expose files such as .env
     * (GHSA-5wjc-mxfx-h27x).
     */
    public function readableLocalPath(): ?string
    {
        if (! $this->url || str_starts_with($this->url, 'http')) {
            return null;
        }

        return $this->user?->isAdmin() ? $this->url : null;
    }

    /**
     * Get the media server integration that owns this playlist (if any).
     */
    public function mediaServerIntegration(): HasOne
    {
        return $this->hasOne(MediaServerIntegration::class);
    }

    /**
     * The AIOStreams integration that this playlist is permitted to access.
     */
    public function aiostreamsIntegration(): BelongsTo
    {
        return $this->belongsTo(MediaServerIntegration::class, 'aiostreams_integration_id');
    }

    /**
     * Get networks associated with this playlist's media server integration.
     */
    public function getNetworks(): Collection
    {
        $integration = $this->mediaServerIntegration;
        if (! $integration) {
            // Fallback: get user's networks not linked to any specific integration
            return Network::where('user_id', $this->user_id)
                ->whereNull('media_server_integration_id')
                ->where('enabled', true)
                ->orderBy('channel_number')
                ->orderBy('name')
                ->get();
        }

        return $integration->networks()
            ->where('enabled', true)
            ->orderBy('channel_number')
            ->orderBy('name')
            ->get();
    }

    public function streamProfile(): BelongsTo
    {
        return $this->belongsTo(StreamProfile::class, 'stream_profile_id');
    }

    public function vodStreamProfile(): BelongsTo
    {
        return $this->belongsTo(StreamProfile::class, 'vod_stream_profile_id');
    }

    public function channels(): HasMany
    {
        return $this->hasMany(Channel::class);
    }

    /**
     * Get networks that output to this playlist (for network playlists).
     */
    public function networks(): HasMany
    {
        return $this->hasMany(Network::class, 'network_playlist_id');
    }

    public function enabled_channels(): HasMany
    {
        return $this->channels()
            ->where('enabled', true);
    }

    public function live_channels(): HasMany
    {
        return $this->channels()
            ->where('is_vod', false);
    }

    public function enabled_live_channels(): HasMany
    {
        return $this->live_channels()
            ->where('enabled', true);
    }

    public function vod_channels(): HasMany
    {
        return $this->channels()
            ->where('is_vod', true);
    }

    public function enabled_vod_channels(): HasMany
    {
        return $this->vod_channels()
            ->where('enabled', true);
    }

    public function groups(): HasMany
    {
        return $this->hasMany(Group::class);
    }

    public function liveGroups(): HasMany
    {
        return $this->groups()->where('type', 'live');
    }

    public function vodGroups(): HasMany
    {
        return $this->groups()->where('type', 'vod');
    }

    public function sourceGroups(): HasMany
    {
        return $this->hasMany(SourceGroup::class);
    }

    public function sourceCategories(): HasMany
    {
        return $this->hasMany(SourceCategory::class);
    }

    public function dynamicGroups(): HasMany
    {
        return $this->hasMany(DynamicGroup::class);
    }

    public function mergedPlaylists(): BelongsToMany
    {
        return $this->belongsToMany(MergedPlaylist::class, 'merged_playlist_playlist');
    }

    public function epgMaps(): HasMany
    {
        return $this->hasMany(EpgMap::class);
    }

    /**
     * EPGs tied to this playlist as the same provider source. Optional link
     * used for DNS failover URL sync and optimized EPG import.
     */
    public function epgs(): HasMany
    {
        return $this->hasMany(Epg::class);
    }

    public function dvrSetting(): HasOne
    {
        return $this->hasOne(DvrSetting::class);
    }

    public function requestSetting(): HasOne
    {
        return $this->hasOne(PlaylistRequestSetting::class);
    }

    public function channelScrubbers(): HasMany
    {
        return $this->hasMany(ChannelScrubber::class);
    }

    public function playlistAuths(): MorphToMany
    {
        return $this->morphToMany(PlaylistAuth::class, 'authenticatable');
    }

    public function postProcesses(): MorphToMany
    {
        return $this->morphToMany(PostProcess::class, 'processable');
    }

    public function syncStatuses(): HasMany
    {
        return $this->hasMany(PlaylistSyncStatus::class)
            ->orderBy('created_at', 'desc');
    }

    public function syncRuns(): HasMany
    {
        return $this->hasMany(SyncRun::class)
            ->orderBy('created_at', 'desc');
    }

    public function categories(): HasMany
    {
        return $this->hasMany(Category::class);
    }

    public function series(): HasMany
    {
        return $this->hasMany(Series::class);
    }

    public function enabled_series(): HasMany
    {
        return $this->series()->where('enabled', true);
    }

    public function seasons(): HasMany
    {
        return $this->hasMany(Season::class);
    }

    public function episodes(): HasMany
    {
        return $this->hasMany(Episode::class);
    }

    public function playlistViewers(): MorphMany
    {
        return $this->morphMany(PlaylistViewer::class, 'viewerable');
    }

    public function aliases(): HasMany
    {
        return $this->hasMany(PlaylistAlias::class);
    }

    public function bouquets(): HasMany
    {
        return $this->hasMany(Bouquet::class);
    }

    public function enabledAliases(): HasMany
    {
        return $this->aliases()->where('enabled', true)->orderBy('priority');
    }

    public function profiles(): HasMany
    {
        return $this->hasMany(PlaylistProfile::class);
    }

    public function enabledProfiles(): HasMany
    {
        return $this->profiles()->where('enabled', true)->orderBy('priority');
    }

    /**
     * Whether pooled provider profiles hand players a redirect to the selected
     * account's provider URL instead of proxying the stream (see
     * ProviderProfileRedirectService).
     */
    public function usesProfileRedirect(): bool
    {
        return (bool) $this->profiles_enabled && (bool) $this->profiles_redirect;
    }

    /**
     * Whether pooled provider profiles require streams to go through m3u-proxy
     * (profiles enabled, not in Redirect mode).
     */
    public function poolsProfilesThroughProxy(): bool
    {
        return (bool) $this->profiles_enabled && ! $this->profiles_redirect;
    }

    /**
     * Whether Redirect mode can count connections by polling the provider. Only
     * Xtream accounts expose active_cons; M3U accounts always count locally.
     */
    public function pollsProviderForProfileRedirect(): bool
    {
        return $this->usesProfileRedirect()
            && (bool) $this->xtream
            && (bool) $this->profiles_redirect_poll_provider;
    }

    public function primaryProfile(): ?PlaylistProfile
    {
        return $this->profiles()->where('is_primary', true)->first();
    }

    public function getAllConfigs(): array
    {
        $configs = [];

        // Primary config
        if ($this->xtream_config) {
            $configs[] = [
                'type' => 'primary',
                'id' => $this->id,
                'config' => $this->xtream_config,
                'priority' => -1, // Primary always has highest priority
            ];
        }

        // Alias configs
        foreach ($this->enabledAliases as $alias) {
            if ($alias->xtream_config) {
                $configs[] = [
                    'type' => 'alias',
                    'id' => $alias->id,
                    'config' => $alias->xtream_config,
                    'priority' => $alias->priority,
                ];
            }
        }

        return collect($configs)->sortBy('priority')->values()->all();
    }

    public function enableProxy(): Attribute
    {
        return Attribute::make(
            get: function ($value) {
                if ($value) {
                    // Check playlist user has access to proxy features
                    if (! $this->user?->canUseProxy()) {
                        return false;
                    }
                }

                return $value;
            }
        );
    }

    /**
     * Get the provider base URL used to configure credential swapping on an alias.
     *
     * Xtream imports store the URL explicitly. M3U imports take it from one of their
     * stream URLs, since that is what the alias matches against, and only when the
     * stream URL is Xtream-shaped (the only shape whose credentials can be swapped).
     */
    public function getProviderUrlForAlias(): ?string
    {
        $xtreamUrl = $this->xtream_config['url'] ?? null;
        if (filled($xtreamUrl)) {
            return rtrim($xtreamUrl, '/');
        }

        $streamUrl = $this->channels()->whereNotNull('url')->value('url');

        return $streamUrl ? PlaylistAlias::parseXtreamStreamUrl($streamUrl)['url'] ?? null : null;
    }

    /**
     * Get all Xtream URLs in priority order: primary first, then fallbacks.
     *
     * @return string[]
     */
    public function getOrderedXtreamUrls(): array
    {
        $urls = [];

        $primary = $this->xtream_config['url'] ?? null;
        if ($primary) {
            $urls[] = rtrim($primary, '/');
        }

        foreach ($this->xtream_fallback_urls ?? [] as $url) {
            $normalized = rtrim((string) $url, '/');
            if ($normalized !== '' && ! in_array($normalized, $urls)) {
                $urls[] = $normalized;
            }
        }

        return $urls;
    }

    /**
     * Promote a specific URL to primary, demoting the current primary to fallbacks.
     * Use this when you know which URL actually works (e.g. after a successful failover).
     */
    public function promoteXtreamUrl(string $workingUrl): void
    {
        $allUrls = $this->getOrderedXtreamUrls();

        // Normalize the working URL to ensure it matches the stored format (no trailing slash, no spaces)
        // It might, or might not be, cleaned up already, so we normalize it here to be safe.
        $workingUrl = rtrim($workingUrl, '/');
        $workingUrl = str($workingUrl)->replace(' ', '%20')->toString();

        if (! in_array($workingUrl, $allUrls)) {
            return;
        }

        $oldPrimaryUrl = rtrim($this->xtream_config['url'] ?? '', '/');

        $newFallbacks = array_values(array_filter(
            $allUrls,
            fn (string $u) => $u !== $workingUrl
        ));

        $config = $this->xtream_config;
        $config['url'] = $workingUrl;

        // Keep any tied provider EPG's URL pointing at the working endpoint.
        $username = urlencode($this->xtream_config['username'] ?? '');
        $password = urlencode($this->xtream_config['password'] ?? '');
        $newEpgUrl = "{$workingUrl}/xmltv.php?username={$username}&password={$password}";

        // Primary path: EPGs explicitly tied to this playlist as the same
        // provider. The provider tie survives DNS failover rewriting the host,
        // which URL string matching cannot. Limited to remote URL EPGs so a
        // uploaded file or a SchedulesDirect EPG a user linked is never touched.
        Epg::query()
            ->where('playlist_id', $this->id)
            ->where('source_type', EpgSourceType::URL)
            ->where('is_merged', false)
            ->whereNotNull('url')
            ->where('url', 'like', 'http%')
            ->update(['url' => $newEpgUrl]);

        // Fallback path (untied EPGs): match on any of the now non-primary URLs,
        // guarding against a previous failover having already moved the EPG to a
        // fallback URL. Retained for EPGs not yet reconciled to a provider tie.
        if (! empty($newFallbacks)) {
            $oldEpgUrls = array_map(
                fn (string $url) => $url."/xmltv.php?username={$username}&password={$password}",
                $newFallbacks
            );

            Epg::where('user_id', $this->user_id)
                ->whereNull('playlist_id')
                ->whereIn('url', $oldEpgUrls)
                ->update(['url' => $newEpgUrl]);
        }

        // Propagate the new URL to aliases that inherit DNS failover from this playlist.
        // Match against all non-primary URLs rather than just the old primary, because a
        // prior failover may have already moved the alias entry to a different fallback URL.
        if ($oldPrimaryUrl && $oldPrimaryUrl !== $workingUrl) {
            $this->aliases()
                ->where('inherit_dns_failover', true)
                ->chunkById(20, function (Collection $aliases) use ($newFallbacks, $workingUrl): void {
                    foreach ($aliases as $alias) {
                        $entries = $alias->xtream_config;
                        $changed = false;

                        foreach ($entries as &$entry) {
                            if (in_array(rtrim((string) ($entry['url'] ?? ''), '/'), $newFallbacks)) {
                                $entry['url'] = $workingUrl;
                                $changed = true;
                            }
                        }
                        unset($entry);

                        if ($changed) {
                            $alias->update(['xtream_config' => $entries]);
                        }
                    }
                });
        }

        $this->update([
            'xtream_config' => $config,
            'xtream_fallback_urls' => $newFallbacks,
        ]);
    }

    public function xtreamStatus(): Attribute
    {
        return Attribute::make(
            get: function ($value, $attributes) {
                $key = "p:{$attributes['id']}:xtream_status";
                $cached = Cache::get($key);
                if ($cached !== null) {
                    return $cached;
                }

                // Dispatch job to update in background if not cached/cache expired
                UpdateXtreamStats::dispatch($this);

                // Return stored value from database
                $results = is_string($value)
                    ? json_decode($value, true)
                    : ($value ?? []);

                return $results;
            }
        );
    }

    /**
     * Remove the given IDs from every matching auto-sync rule on this playlist.
     *
     * @param  array<int>  $ids  Group or Category IDs to strip out
     * @param  string  $type  Rule type to target: 'live_groups', 'vod_groups', or 'series_categories'
     */
    public function pruneAutoSyncGroupIds(array $ids, string $type): void
    {
        $config = $this->auto_sync_to_custom_config ?? [];
        if (empty($config) || empty($ids)) {
            return;
        }

        $changed = false;
        foreach ($config as &$rule) {
            if (($rule['type'] ?? '') !== $type) {
                continue;
            }
            $before = (array) ($rule['groups'] ?? []);
            $after = array_values(array_filter($before, fn ($id) => ! in_array((int) $id, $ids)));
            if (count($after) !== count($before)) {
                $rule['groups'] = $after;
                $changed = true;
            }
        }
        unset($rule);

        if ($changed) {
            $this->updateQuietly(['auto_sync_to_custom_config' => $config]);
        }
    }
}
