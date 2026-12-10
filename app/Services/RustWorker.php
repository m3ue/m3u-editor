<?php

namespace App\Services;

use App\Enums\Status;
use App\Enums\SyncRunPhase;
use App\Jobs\MergeChannels;
use App\Jobs\MergeEpisodes;
use App\Jobs\ProbeChannelStreams;
use App\Jobs\SyncSeriesStrmFiles;
use App\Jobs\SyncVodStrmFiles;
use App\Models\Epg;
use App\Models\EpgMap;
use App\Models\MediaServerIntegration;
use App\Models\Network;
use App\Models\Playlist;
use App\Models\PlaylistSyncStatus;
use App\Models\PostProcess;
use App\Services\WatchHistory\WatchHistoryScrobbler;
use App\Settings\GeneralSettings;
use Carbon\CarbonInterface;
use Illuminate\Support\Collection;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\Redis;
use Illuminate\Support\Str;
use Throwable;

/**
 * Hands jobs to the Laravel for Rust worker (rust-worker/).
 *
 * Jobs go onto the worker's Redis queue in Laravel for Rust's payload format. The worker
 * reports back by pushing plain `Class@method` jobs onto the editor's own queues (see
 * App\Jobs\RustWorker), so PHP keeps every follow-up step: notifications, status, mapping.
 */
class RustWorker
{
    /**
     * The worker's queue for cached content downloads (`<queue>-cache`), worked by its own
     * supervisor so long downloads don't hold up the rest.
     */
    public const CACHE_QUEUE_SUFFIX = '-cache';

    /** DVR post-processing and comskip go on their own queue, worked by the Rust app's `rust-dvr-queue`. */
    public const DVR_QUEUE_SUFFIX = '-dvr';

    /**
     * Whether jobs go to the Rust worker: always, on the PostgreSQL the app requires (the
     * SQLite test database keeps the PHP jobs until they're removed).
     */
    public function isEnabled(): bool
    {
        return DB::connection()->getDriverName() === 'pgsql';
    }

    /**
     * Queue an EPG import (`epg.process-import`, SchedulesDirect syncs included) after
     * `$delaySeconds`, timed now so a reset of the EPG in the meantime drops it. Unless forced,
     * an EPG that is processing, or synced with auto sync off, is left alone.
     */
    public function processEpgImport(Epg $epg, bool $force = false, int $delaySeconds = 0): string
    {
        return $this->push('epg.process-import', [
            'epg_id' => $epg->id,
            'force' => $force,
            'queued_at' => microtime(true),
        ], delaySeconds: $delaySeconds);
    }

    /**
     * Queue an EPG cache rebuild (`epg.start-cache`, in place of the GenerateEpgCache job): the
     * worker parses the XMLTV into the cache, populates the DVR programmes and completes it,
     * notifying the owner when $notify is set.
     */
    public function startEpgCache(Epg $epg, bool $notify): string
    {
        return $this->push('epg.start-cache', ['uuid' => $epg->uuid, 'notify' => $notify]);
    }

    /**
     * Queue the Rust DVR epg_programmes population, reading the EPG's built programme store
     * (the epg:populate-dvr command, with `standalone` set so the cache isn't finished again).
     *
     * @param  array{has_dvr: bool, notify: bool, started_at: float, standalone?: bool}  $context
     */
    public function populateDvrProgrammes(Epg $epg, string $storePath, int $estimatedTotal, array $context): string
    {
        return $this->push('epg.populate-dvr', [
            'epg_id' => $epg->id,
            'store' => $storePath,
            'timezone' => date_default_timezone_get(),
            'estimated_total' => $estimatedTotal,
            'context' => $context,
        ]);
    }

    /**
     * Queue the Rust comskip reprocessing of a finished DVR recording (`dvr.comskip`, in place
     * of ProcessComskipOnRecording).
     */
    public function reprocessDvrComskip(int $recordingId): string
    {
        return $this->push('dvr.comskip', ['recording_id' => $recordingId], self::DVR_QUEUE_SUFFIX);
    }

    /**
     * Queue the Rust stop of a running DVR recording (`dvr.stop`, in place of StopDvrRecording),
     * unless one is already waiting: the Rust app shares the job's unique lock, and releases it
     * once the stop has run. Returns null when one was already queued.
     */
    public function stopDvrRecording(int $recordingId): ?string
    {
        if (! Cache::lock("laravel_unique_job:App\\Jobs\\StopDvrRecording:{$recordingId}", 60)->get()) {
            return null;
        }

        return $this->push('dvr.stop', ['recording_id' => $recordingId], self::DVR_QUEUE_SUFFIX);
    }

    /**
     * Queue the Rust start of a scheduled DVR recording (`dvr.start`, in place of
     * StartDvrRecording), unless one is already waiting: the Rust app takes the same lock when
     * its scheduler starts a recording, and releases it once the start has run. Returns null
     * when one was already queued.
     */
    public function startDvrRecording(int $recordingId): ?string
    {
        if (! Cache::lock("dvr.start:{$recordingId}", 120)->get()) {
            return null;
        }

        return $this->push('dvr.start', ['recording_id' => $recordingId, 'resume' => false], self::DVR_QUEUE_SUFFIX);
    }

    /**
     * Queue a Rust DVR scheduler tick (`dvr.tick`, in place of DvrSchedulerTick): due recordings
     * started, ended ones stopped, lost ones resumed. Returns null when one is already waiting.
     */
    public function tickDvrScheduler(): ?string
    {
        if (! Cache::lock('dvr.tick', 120)->get()) {
            return null;
        }

        return $this->push('dvr.tick', [], self::DVR_QUEUE_SUFFIX);
    }

    /**
     * Queue a Rust DVR deep scan (`dvr.deep_scan`, in place of DvrDeepScan): the enabled rules
     * of these playlists' DVR settings (every rule without any) matched over the lookahead.
     * Unique per owner set; returns null when the same scan is already waiting.
     *
     * @param  array<int, int>  $playlistIds
     * @param  array<int, int>  $customPlaylistIds
     * @param  array<int, int>  $mergedPlaylistIds
     */
    public function deepScanDvr(array $playlistIds = [], array $customPlaylistIds = [], array $mergedPlaylistIds = []): ?string
    {
        $lock = 'dvr.deep_scan:p:'.implode(',', $playlistIds).'|c:'.implode(',', $customPlaylistIds).'|m:'.implode(',', $mergedPlaylistIds);
        if (! Cache::lock($lock, 120)->get()) {
            return null;
        }

        return $this->push('dvr.deep_scan', [
            'playlist_ids' => array_values($playlistIds),
            'custom_playlist_ids' => array_values($customPlaylistIds),
            'merged_playlist_ids' => array_values($mergedPlaylistIds),
        ], self::DVR_QUEUE_SUFFIX);
    }

    /**
     * Queue the Rust Plex DVR channel map sync (`media-server.plex-dvr-sync`, in place of
     * SyncPlexDvrJob::dispatchIfConfigured()) half a minute out, so bursts of channel, playlist
     * and EPG changes collapse into one sync, when a Plex integration manages a DVR. The Rust
     * app shares the job's unique lock. Whether a sync was asked for.
     */
    public function syncPlexDvr(?int $integrationId = null, string $trigger = 'unknown'): bool
    {
        if (! MediaServerIntegration::query()->eligibleForPlexDvr($integrationId)->exists()) {
            Log::debug('SyncPlexDvrJob: skipped dispatch, no eligible Plex DVR integration', [
                'integration_id' => $integrationId,
                'trigger' => $trigger,
            ]);

            return false;
        }

        $scope = $integrationId ?? 'all';
        if (Cache::lock("laravel_unique_job:App\\Jobs\\SyncPlexDvrJob:sync-plex-dvr-{$scope}", 120)->get()) {
            $this->push('media-server.plex-dvr-sync', ['integration_id' => $integrationId, 'trigger' => $trigger], delaySeconds: 30);
        }

        return true;
    }

    /**
     * Queue the Rust sports AED profile refresh (`sports.refresh-aed-profile`, in place of
     * RefreshSportsAedProfile): the profile's games fetched one batch of leagues at a time, its
     * cached guides cleared when they changed. `$force` (a manual refresh) refetches the games
     * and clears the guides whatever changed. The Rust app shares the job's unique lock, so a
     * refresh already queued or running takes the request.
     */
    public function refreshSportsAedProfile(int $profileId, bool $force = false): void
    {
        if (Cache::lock("laravel_unique_job:App\\Jobs\\RefreshSportsAedProfile:sports_aed_refresh_{$profileId}", 1800)->get()) {
            $this->push('sports.refresh-aed-profile', ['profile_id' => $profileId, 'force' => $force]);
        }
    }

    /** AIOStreams resolves go on their own queue, worked by the Rust app's `rust-aiostreams-queue`. */
    public const AIOSTREAMS_QUEUE_SUFFIX = '-aiostreams';

    /**
     * Queue the Rust resolve of an AIOStreams movie's streams (`aiostreams.resolve-channel`, in
     * place of ResolveAioStreamsChannel): its best stream stored as its URL and the rest as its
     * failover chain. The Rust app shares the job's unique lock (held until the resolve
     * starts), so repeated triggers within two minutes collapse into one.
     */
    public function resolveAioStreamsChannel(int $channelId): void
    {
        if (Cache::lock("laravel_unique_job:App\\Jobs\\ResolveAioStreamsChannel:resolve-aio-channel-{$channelId}", 120)->get()) {
            $this->push('aiostreams.resolve-channel', ['channel_id' => $channelId, 'attempt' => 1], $this->aioStreamsQueueSuffix());
        }
    }

    /**
     * Queue the Rust resolve of an AIOStreams episode's streams (`aiostreams.resolve-episode`,
     * in place of ResolveAioStreamsEpisode), as resolveAioStreamsChannel() does for movies.
     */
    public function resolveAioStreamsEpisode(int $episodeId): void
    {
        if (Cache::lock("laravel_unique_job:App\\Jobs\\ResolveAioStreamsEpisode:resolve-aio-episode-{$episodeId}", 120)->get()) {
            $this->push('aiostreams.resolve-episode', ['episode_id' => $episodeId, 'attempt' => 1], $this->aioStreamsQueueSuffix());
        }
    }

    /**
     * Queue the Rust bulk "Add to Library" of AIOStreams titles (`aiostreams.add-to-library`, in
     * place of AddAioStreamsItemsToLibrary): each title's meta fetched and added as the browse
     * page's single buttons add it, then one summary notification.
     *
     * @param  array<int, array{type: string, id: string}>  $items
     */
    public function addAioStreamsItemsToLibrary(int $integrationId, array $items, ?int $profileId, bool $includeLatestSeason): void
    {
        $this->push('aiostreams.add-to-library', [
            'integration_id' => $integrationId,
            'items' => array_values($items),
            'profile_id' => $profileId,
            'include_latest_season' => $includeLatestSeason,
        ]);
    }

    /**
     * Queue a network broadcast change on the Rust worker (`network.broadcast`, in place of
     * the removed NetworkBroadcastService): `start_now` (with `notify`, the owner hears how it went),
     * `start_requested` (an on-demand broadcast waits for a viewer), `start_on_connection` (a
     * viewer was seen, so it starts now), `stop`, `restart`, or `stop_deleted` for a network
     * being deleted (only the proxy's broadcast for its uuid is cleared).
     *
     * @param  'start_now'|'start_requested'|'start_on_connection'|'stop'|'restart'|'stop_deleted'  $action
     */
    public function controlNetworkBroadcast(Network $network, string $action, bool $notify = false): void
    {
        $this->push('network.broadcast', [
            'network_id' => $network->id,
            'action' => $action,
            'uuid' => $network->uuid,
            'notify' => $notify,
        ]);
    }

    /**
     * Queue the Rust handling of a network broadcast callback from the proxy
     * (`network.broadcast-callback`): the next programme starts, or the failed broadcast
     * recovers with backoff.
     *
     * @param  'programme_ended'|'broadcast_failed'  $event
     * @param  array<string, mixed>  $data
     */
    public function handleNetworkBroadcastCallback(Network $network, string $event, array $data): void
    {
        $this->push('network.broadcast-callback', [
            'network_id' => $network->id,
            'event' => $event,
            'data' => (object) $data,
        ]);
    }

    /**
     * Queue the Rust summary of a set of AIOStreams resolves (`aiostreams.notify-resolution`,
     * in place of NotifyAioStreamsResolutionComplete): polled from 15 seconds out until none is
     * pending, then one notification to the owner.
     *
     * @param  array<int>  $channelIds
     * @param  array<int>  $episodeIds
     */
    public function notifyAioStreamsResolution(array $channelIds, array $episodeIds, ?int $userId, string $context): void
    {
        $this->push('aiostreams.notify-resolution', [
            'channel_ids' => array_values(array_map('intval', $channelIds)),
            'episode_ids' => array_values(array_map('intval', $episodeIds)),
            'user_id' => $userId,
            'context' => $context,
            'attempt' => 1,
        ], delaySeconds: 15);
    }

    /**
     * With AIOStreams turned off its supervisor isn't running, so a resolve stays on the main
     * queue, where the worker drops it instead of it waiting forever.
     */
    private function aioStreamsQueueSuffix(): string
    {
        return config('services.aiostreams.enabled', true) ? self::AIOSTREAMS_QUEUE_SUFFIX : '';
    }

    /**
     * Queue the Rust push of one watch progress row to one watch history account
     * (`watch-history.push-progress`, in place of PushWatchHistoryProgress) a quiet period
     * out. The Rust app shares the job's unique lock, so the saves a player makes every few
     * seconds collapse into the one queued push.
     */
    public function pushWatchHistoryProgress(int $integrationId, int $progressId): void
    {
        if (Cache::lock("laravel_unique_job:App\\Jobs\\PushWatchHistoryProgress:{$integrationId}:{$progressId}", 21600)->get()) {
            $this->push('watch-history.push-progress', ['integration_id' => $integrationId, 'progress_id' => $progressId], delaySeconds: WatchHistoryScrobbler::QUIET_SECONDS);
        }
    }

    /**
     * Queue the Rust import or export between a Playlist Auth's watch progress and a watch
     * history account (`watch-history.sync`, in place of SyncWatchHistoryIntegration), which
     * notifies the owner when it finishes. A sync already queued or running for the pair
     * takes the request.
     *
     * @param  'import'|'replace'|'export'|'sync'  $mode
     */
    public function syncWatchHistoryIntegration(int $integrationId, int $playlistAuthId, string $mode): void
    {
        if (Cache::lock("laravel_unique_job:App\\Jobs\\SyncWatchHistoryIntegration:{$integrationId}:{$playlistAuthId}", 1800)->get()) {
            $this->push('watch-history.sync', ['integration_id' => $integrationId, 'playlist_auth_id' => $playlistAuthId, 'mode' => $mode]);
        }
    }

    /**
     * Queue the Rust DVR retention run (`dvr.retention`, in place of DvrRetentionCleanup): the
     * keepLast, retention_days and disk quota policies enforced on the enabled settings' local
     * disks, with the owners told of recordings gone missing.
     */
    public function enforceDvrRetention(): string
    {
        return $this->push('dvr.retention', [
            'options' => ['default_disk' => config('dvr.storage_disk'), 'disks' => DvrRetentionService::localDisks()],
            'timezone' => date_default_timezone_get(),
            'context' => [],
        ]);
    }

    /**
     * Queue the Rust post-processing of a finished DVR recording (`dvr.post_process`, in place
     * of PostProcessDvrRecording) after `$delaySeconds`.
     */
    public function postProcessDvrRecording(int $recordingId, int $delaySeconds = 0): string
    {
        return $this->push('dvr.post_process', ['recording_id' => $recordingId], self::DVR_QUEUE_SUFFIX, $delaySeconds);
    }

    /**
     * Queue the Rust TMDB/TVMaze enrichment of a completed DVR recording (`dvr.enrich`, in place
     * of EnrichDvrMetadata), which then queues its NFOs and its VOD integration.
     */
    public function enrichDvrRecording(int $recordingId): string
    {
        return $this->push('dvr.enrich', ['recording_id' => $recordingId], self::DVR_QUEUE_SUFFIX);
    }

    /**
     * Queue the Rust VOD library integration of a completed DVR recording (`dvr.integrate`, in
     * place of IntegrateDvrRecordingToVod).
     */
    public function integrateDvrRecording(int $recordingId): string
    {
        return $this->push('dvr.integrate', ['recording_id' => $recordingId], self::DVR_QUEUE_SUFFIX);
    }

    /**
     * Queue the Rust `.nfo` sidecar generation for a completed DVR recording (`dvr.nfo`, in
     * place of GenerateDvrNfo).
     */
    public function generateDvrNfo(int $recordingId): string
    {
        return $this->push('dvr.nfo', ['recording_id' => $recordingId]);
    }

    /**
     * Queue a playlist import (`playlist.import`): the
     * playlist marked processing, then its Xtream or M3U sync. `force` skips the processing
     * and auto-sync guards.
     */
    public function importPlaylist(Playlist $playlist, bool $force = false, bool $isNew = false, ?int $syncRunId = null): string
    {
        return $this->push('playlist.import', [
            'playlist_id' => $playlist->id,
            'force' => $force,
            'is_new' => $isNew,
            'sync_run_id' => $syncRunId,
            'queued_at' => microtime(true),
        ]);
    }

    /**
     * Queue the Rust upsert of an import's staged channel rows.
     *
     * @param  array<string, mixed>  $options
     * @param  array<string, mixed>  $context
     */
    public function importPlaylistChunks(array $options, array $context): string
    {
        return $this->push('playlist.import-chunks', [
            'options' => $options,
            'context' => $context,
        ]);
    }

    /**
     * Queue the Rust run of the playlist's saved find & replace and sort rules, in place of
     * RunPlaylistFindReplaceRules and RunPlaylistSortAlpha; the worker finishes it with
     * $context. $findReplace or $sortAlpha leaves the other part out (a queued
     * RunPlaylistFindReplaceRules or RunPlaylistSortAlpha alone).
     *
     * @param  array{sync_run_id: ?int, chain?: ?string}  $context
     */
    public function runFindReplaceRules(Playlist $playlist, array $context, bool $findReplace = true, bool $sortAlpha = true): string
    {
        return $this->push('playlist.find-replace-rules', [
            'playlist_id' => $playlist->id,
            'user_id' => $playlist->user_id,
            'rules' => $findReplace ? array_values($playlist->find_replace_rules ?? []) : [],
            'sort_rules' => $sortAlpha ? array_values($playlist->sort_alpha_config ?? []) : [],
            'timezone' => date_default_timezone_get(),
            'context' => $context,
        ]);
    }

    /**
     * Queue the Rust run of a Find & Replace job or its reset in place of its PHP
     * work. The worker sends the job's notification (when $notify) and resumes $chain.
     *
     * @param  class-string  $job
     * @param  array<string, mixed>  $options  the job's rustOptions()
     */
    public function findReplace(string $job, array $options, int $userId, bool $notify, ?string $chain): string
    {
        return $this->push('find-replace', [
            'options' => $options,
            'timezone' => date_default_timezone_get(),
            'context' => ['job' => $job, 'user_id' => $userId, 'notify' => $notify, 'chain' => $chain],
        ]);
    }

    /**
     * Sync a media server integration (`media-server.start`): the worker marks it processing,
     * sets its playlist up, syncs the library, then finishes the sync and notifies the owner.
     */
    public function syncMediaServer(int $integrationId): string
    {
        return $this->push('media-server.start', ['integration_id' => $integrationId]);
    }

    /**
     * Run a Channel Scrubber in place of ProcessChannelScrubber (`channel-scrubber.run`): the
     * worker starts the run, checks its channels, then finishes it and notifies the owner.
     */
    public function runChannelScrubber(int $channelScrubberId): string
    {
        return $this->push('channel-scrubber.run', ['channel_scrubber_id' => $channelScrubberId]);
    }

    /**
     * Queue the Rust run of an EPG map (exact and similarity matching, then the channel
     * updates) for MapPlaylistChannelsToEpg, which then completes (or fails) the map itself.
     *
     * @param  array<int>  $channelIds
     * @param  array<string, mixed>  $settings
     */
    public function mapEpgChannels(Epg $epg, EpgMap $map, array $channelIds, array $settings, string $batchNo, int $channelCount, CarbonInterface $start, float $queuedAt): string
    {
        return $this->push('epg.map-channels', [
            'options' => [
                'epg_id' => $epg->id,
                'map_id' => $map->id,
                'batch_no' => $batchNo,
                'channel_ids' => array_map('intval', $channelIds),
                'settings' => (object) $settings,
                'total_channels' => $channelCount,
                'queued_at' => $queuedAt,
            ],
            'timezone' => date_default_timezone_get(),
            'context' => [
                'epg_id' => $epg->id,
                'map_id' => $map->id,
                'batch_no' => $batchNo,
                'channel_count' => $channelCount,
                'start' => $start->format('Y-m-d\TH:i:s.uP'),
                'queued_at' => $queuedAt,
            ],
        ]);
    }

    /**
     * Queue the Rust build of an EPG map's review candidates, which marks the review ready
     * and notifies when done (the panel's build when the worker's panel API is off).
     * The review reasons go translated (in this locale), with their `:field` left in.
     */
    public function buildEpgMapCandidates(EpgMap $map): string
    {
        return $this->push('epg.build-map-candidates', [
            'options' => [
                'map_id' => $map->id,
                'epg_id' => $map->epg_id,
                'user_id' => $map->user_id,
                'playlist_id' => $map->playlist_id,
                'channels' => $map->channels ?: null,
                'group_ids' => $map->group_ids ?: null,
                'settings' => (object) ($map->settings ?? []),
                'reasons' => [
                    'exact' => __('Exact normalized :field'),
                    'words' => __('Same normalized words via :field'),
                    'containment' => __('Strong normalized containment via :field'),
                    'similar' => __('Similar normalized :field'),
                    'preferred_region' => __('; preferred region'),
                ],
            ],
            'timezone' => date_default_timezone_get(),
        ]);
    }

    /**
     * Queue the Rust call of an account's userInfo() for UpdateXtreamStats.
     * The worker stores the status.
     *
     * @param  array{type: string, id: int}  $context
     */
    public function fetchXtreamStats(string $uniqueId, XtreamService $xtream, array $context): string
    {
        return $this->push('xtream.stats', [
            'unique_id' => $uniqueId,
            'xtream' => $xtream->rustConnection(),
            'rate_limited' => $xtream->isRateLimited(),
            'context' => $context,
        ]);
    }

    /**
     * Queue the Rust calls of profiles' userInfo() for RefreshPlaylistProfiles, 3-5 seconds
     * apart when $pause. The worker stores the results.
     *
     * @param  list<array{profile_id: int, xtream: array<string, mixed>|null, rate_limited: bool}>  $profiles
     */
    public function refreshPlaylistProfiles(array $profiles, bool $pause): string
    {
        return $this->push('xtream.refresh-profiles', [
            'profiles' => $profiles,
            'pause' => $pause,
            'context' => [],
        ]);
    }

    /**
     * Queue the Rust series import of SyncXtreamSeries, which then fetches the enabled series'
     * episodes.
     *
     * @param  array<string, mixed>  $options
     */
    public function syncXtreamSeries(array $options, array $context): string
    {
        return $this->push('xtream.sync-series', [
            'options' => $options,
            'timezone' => date_default_timezone_get(),
            'context' => $context,
        ]);
    }

    /**
     * Queue the Rust run of the playlist's channel enable/disable rules, in place of
     * RunPlaylistChannelEnableDisableRules; the worker finishes it with $context.
     *
     * @param  array{sync_run_id: ?int, chain?: ?string}  $context
     */
    public function runChannelEnableRules(Playlist $playlist, array $context): string
    {
        return $this->push('playlist.channel-enable-rules', [
            'playlist_id' => $playlist->id,
            'rules' => array_values($playlist->channel_enable_rules ?? []),
            'timezone' => date_default_timezone_get(),
            'context' => $context,
        ]);
    }

    /**
     * Queue the Rust run of a sync's channel merges, in place of their MergeChannels jobs;
     * the worker finishes it with $context.
     *
     * @param  list<MergeChannels>  $merges
     * @param  array{sync_run_id: ?int, chain?: ?string}  $context
     */
    public function mergeChannels(Playlist $playlist, array $merges, array $context): string
    {
        return $this->push('playlist.channel-merge', [
            'playlist_id' => $playlist->id,
            'merges' => array_map(fn (MergeChannels $merge): array => $merge->rustOptions(), $merges),
            'timezone' => date_default_timezone_get(),
            'context' => $context,
        ]);
    }

    /**
     * Queue the Rust run of a sync's series merge, in place of its MergeEpisodes job; the
     * worker finishes it with $context.
     *
     * @param  array{sync_run_id: ?int, chain?: ?string}  $context
     */
    public function mergeSeries(Playlist $playlist, MergeEpisodes $merge, array $context): string
    {
        return $this->push('playlist.series-merge', [
            'playlist_id' => $playlist->id,
            'merge' => $merge->rustOptions(),
            'timezone' => date_default_timezone_get(),
            'context' => $context,
        ]);
    }

    /**
    /**
     * Sync one of a playlist's Custom Playlist Sync rules for its pipeline phase, in place of
     * AutoSyncGroupsToCustomPlaylist (`playlist.custom-playlist-sync`).
     *
     * @param  array<string, mixed>  $options  AutoSyncGroupsToCustomPlaylist::rustOptions()
     * @param  array<string, mixed>  $context
     */
    public function syncCustomPlaylist(int $playlistId, array $options, array $context): string
    {
        return $this->push('playlist.custom-playlist-sync', [
            'playlist_id' => $playlistId,
            'options' => $options,
            'context' => $context,
        ]);
    }

    /**
     * Add items or whole groups to a custom playlist, or detach items from it, in place of
     * AddItemsToCustomPlaylist, AddGroupsToCustomPlaylist and DetachItemsFromCustomPlaylist
     * (`custom-playlist.add-items`, `custom-playlist.add-groups`, `custom-playlist.detach-items`):
     * the worker resolves and attaches the tags, runs the pivot and tag writes in chunks, then
     * notifies the user.
     *
     * @param  'add-items'|'add-groups'|'detach-items'  $operation
     * @param  array<int>  $ids  the Channel or Series ids (the Group or Category ids for add-groups)
     * @param  array<string, mixed>  $data  the form's mode, category and new_category
     * @param  'channel'|'vod'|'series'  $type
     */
    public function editCustomPlaylist(string $operation, int $userId, int $customPlaylistId, array $ids, array $data, string $type): string
    {
        return $this->push("custom-playlist.{$operation}", ['request' => [
            'user_id' => $userId,
            'custom_playlist_id' => $customPlaylistId,
            'ids' => array_values(array_map(intval(...), $ids)),
            'data' => $data,
            'type' => $type,
        ]]);
    }

    /**
     * Duplicate a custom playlist in place of DuplicateCustomPlaylist
     * (`custom-playlist.duplicate`): the worker copies it under `$name` (else "{name} (Copy)")
     * with its tags, bouquets and links, then notifies the user.
     */
    public function duplicateCustomPlaylist(int $customPlaylistId, ?string $name = null): string
    {
        return $this->push('custom-playlist.duplicate', ['options' => [
            'custom_playlist_id' => $customPlaylistId,
            'name' => $name,
        ]]);
    }

    /**
     * Probe a playlist's live channels for its Live Probe phase, in place of
     * ProbeChannelStreams (`playlist.probe-live-streams`).
     *
     * @param  array<string, mixed>  $context
     */
    public function probeLiveStreams(?Playlist $playlist, ProbeChannelStreams $probe, array $context): string
    {
        return $this->push('playlist.probe-live-streams', [
            'options' => $probe->rustOptions($playlist),
            'timezone' => date_default_timezone_get(),
            'context' => $context,
        ]);
    }

    /**
     * Probe named VOD channels and episodes (the probe actions), in place of a chain of
     * ProbeStreamsChunk jobs: every one of them, whatever its probe opt-out, never AIOStreams
     * content. The worker notifies $notifyUserId once it finished.
     *
     * @param  array<int>  $channelIds
     * @param  array<int>  $episodeIds
     */
    public function probeItems(array $channelIds = [], array $episodeIds = [], ?int $notifyUserId = null): string
    {
        $channelIds = array_values(array_map('intval', $channelIds));
        $episodeIds = array_values(array_map('intval', $episodeIds));

        return $this->push('playlist.probe-vod-streams', [
            'options' => [
                'playlist_id' => 0,
                'is_series_probe' => $channelIds === [] && $episodeIds !== [],
                'channel_ids' => $channelIds,
                'episode_ids' => $episodeIds,
                'only_unprobed' => false,
                'include_disabled' => true,
                'probe_timeout' => 15,
                'batch_concurrency' => (int) config('horizon.defaults.m3u-editor-queue.maxProcesses', 12),
                'throttle' => self::providerThrottle(),
            ],
            'timezone' => date_default_timezone_get(),
            'context' => [
                'sync_run_id' => null,
                'channel_ids' => $channelIds,
                'episode_ids' => $episodeIds,
                'notify_user_id' => $notifyUserId,
            ],
        ]);
    }

    /**
     * Sync a playlist's VOD STRM files for its VOD STRM phases, in place of SyncVodStrmFiles'
     * batch chain (`playlist.sync-vod-strm`).
     *
     * @param  array<string, mixed>  $context
     */
    public function syncVodStrmFiles(SyncVodStrmFiles $sync, array $context): string
    {
        return $this->push('playlist.sync-vod-strm', [
            'options' => $sync->rustOptions(app(GeneralSettings::class)),
            'timezone' => date_default_timezone_get(),
            'context' => $context,
        ]);
    }

    /**
     * Sync a playlist's series STRM files for its Series STRM phases, in place of
     * SyncSeriesStrmFiles' batch chain (`playlist.sync-series-strm`).
     *
     * @param  array<string, mixed>  $context
     */
    public function syncSeriesStrmFiles(SyncSeriesStrmFiles $sync, array $context): string
    {
        return $this->push('playlist.sync-series-strm', [
            'options' => $sync->rustOptions(app(GeneralSettings::class)),
            'timezone' => date_default_timezone_get(),
            'context' => $context,
        ]);
    }

    /**
     * Run follow-up steps in order (`follow-ups`), in place of a chain of FetchTmdbIds,
     * RunPlaylistFindReplaceRules, SyncVodStrmFiles, SyncSeriesStrmFiles and
     * MatchMediaServerSources. Each step is `['step' => tmdb_lookup|series_strm|vod_strm|find_replace|match_sources, ...]`.
     *
     * @param  list<array<string, mixed>>  $steps
     */
    public function runFollowUps(array $steps): string
    {
        return $this->push('follow-ups', ['steps' => $steps]);
    }

    /**
     * Fetch VOD metadata from the Xtream provider (`vod.process`), in place of
     * ProcessVodChannels: the named channels (the fetch actions), or a playlist's due movies.
     * $force fetches channels fetched before again.
     *
     * @param  array<int>|null  $channelIds
     */
    public function processVodMetadata(?int $playlistId, ?array $channelIds = null, bool $force = false): string
    {
        return $this->push('vod.process', [
            'channel_ids' => $channelIds === null ? null : array_values(array_map('intval', $channelIds)),
            'playlist_id' => $playlistId,
            'force' => $force,
        ]);
    }

    /**
     * Fetch series metadata from the Xtream provider (`series.process`), in place of
     * ProcessM3uImportSeries (`import`) and ProcessM3uImportSeriesEpisodes: named series, a
     * playlist's eligible series, or those of every playlist of the user's.
     *
     * @param  array{series_ids?: list<int>, playlist_id?: int|null, all_playlists?: bool, user_id?: int|null, notify?: bool, overwrite_existing?: bool, sync_stream_files?: bool|null, import?: bool}  $arguments
     */
    public function processSeriesMetadata(array $arguments): string
    {
        return $this->push('series.process', $arguments);
    }

    /**
     * Hand a job back to the editor after `$delaySeconds` (`editor.request-job`): the worker
     * waits out the delay, then queues App\Jobs\RustWorker\PanelJobRequested with `$job`
     * and `$data`.
     *
     * @param  array<string, mixed>  $data
     */
    public function requestEditorJob(string $job, array $data, int $delaySeconds = 0): string
    {
        return $this->push('editor.request-job', ['job' => $job, 'data' => $data], delaySeconds: $delaySeconds);
    }

    /**
     * Refresh a playlist's Dynamic Groups outside a sync run (`playlist.refresh-dynamic-groups`):
     * the worker collects the rules' TMDB ids behind the shared TMDB rate limit and syncs the
     * groups with them, after `$delaySeconds`.
     */
    public function refreshDynamicGroups(int $playlistId, int $delaySeconds = 0): string
    {
        return $this->push('playlist.refresh-dynamic-groups', ['playlist_id' => $playlistId], delaySeconds: $delaySeconds);
    }

    /**
     * Look up TMDB ids for FetchTmdbIds' scope (`playlist.lookup-tmdb-ids`): the worker resolves
     * the scope to its VOD channels and series, then looks them up and finishes the job.
     *
     * @param  array<string, mixed>  $scope
     * @param  array<string, mixed>  $options
     * @param  array<string, mixed>  $context
     */
    public function lookupTmdbIds(array $scope, array $options, array $context): string
    {
        return $this->push('playlist.lookup-tmdb-ids', [
            'scope' => $scope,
            'options' => $options,
            'timezone' => date_default_timezone_get(),
            'context' => $context,
        ]);
    }

    /**
     * The General Settings' provider request throttling, for the worker's provider requests.
     *
     * @return array{enabled: bool, delay_ms: int, max_concurrent: int}
     */
    public static function providerThrottle(): array
    {
        $settings = app(GeneralSettings::class);

        return [
            'enabled' => (bool) $settings->enable_provider_request_delay,
            'delay_ms' => (int) ($settings->provider_request_delay_ms ?? 0),
            'max_concurrent' => (int) ($settings->provider_max_concurrent_requests ?? 2),
        ];
    }

    /**
     * Detach the rest of a job's chain (the jobs after it, and the chain's catch callbacks) so
     * the Rust worker's callback resumes it once the work is done (see resumeChain()). Null when
     * the job isn't part of a chain.
     */
    public function takeChain(object $job): ?string
    {
        $chained = $job->chained ?? [];
        $catch = $job->chainCatchCallbacks ?? [];
        if ($chained === [] && $catch === []) {
            return null;
        }

        $chain = base64_encode(serialize([
            'chained' => $chained,
            'connection' => $job->chainConnection ?? null,
            'queue' => $job->chainQueue ?? null,
            'catch' => $catch,
        ]));

        // The queue worker dispatches the next job when handle() returns: leave that to the callback
        $job->chained = [];
        $job->chainCatchCallbacks = [];

        return $chain;
    }

    /**
     * Dispatch the next job of a chain the Rust worker's run took over, as Queueable's
     * dispatchNextJobInChain() would have.
     */
    public function resumeChain(?string $chain): void
    {
        $state = $this->chainState($chain);
        if ($state === null || $state['chained'] === []) {
            return;
        }

        $remaining = $state['chained'];
        $next = unserialize(array_shift($remaining));
        $next->chained = $remaining;
        $next->onConnection($next->connection ?: $state['connection']);
        $next->onQueue($next->queue ?: $state['queue']);
        $next->chainConnection = $state['connection'];
        $next->chainQueue = $state['queue'];
        $next->chainCatchCallbacks = $state['catch'];

        dispatch($next);
    }

    /**
     * Run the catch callbacks of a chain the Rust worker's run took over, as a failed job's
     * invokeChainCatchCallbacks() would have.
     */
    public function failChain(?string $chain, Throwable $exception): void
    {
        $state = $this->chainState($chain);
        if ($state === null) {
            return;
        }

        (new Collection($state['catch']))->each(fn (callable $callback) => $callback($exception));
    }

    /**
     * @return array{chained: array<int, string>, connection: ?string, queue: ?string, catch: array<int, callable>}|null
     */
    private function chainState(?string $chain): ?array
    {
        if ($chain === null || $chain === '') {
            return null;
        }

        // Serialized by takeChain() and carried through the worker's own queue, like any job payload
        return unserialize(base64_decode($chain));
    }

    /**
     * Record a sync reset where the Rust worker's guard reads it (see SkipIfSyncReset).
     */
    public function recordReset(string $model, int|string $id, float $resetAt, int $ttlSeconds): void
    {
        Redis::connection('rust-worker')->command('set', ["sync-reset:{$model}:{$id}", (string) $resetAt, 'EX', $ttlSeconds]);
    }

    /**
     * Queue the Rust download of a claimed cached content row (`cache.download`) on the
     * worker's own download queue, in place of DownloadCachedContentFile's transfer. The worker
     * finishes it: it releases the playlist's lock and queues any further attempt itself.
     *
     * @param  array{file_id: int, url: string, user_agent: string, timeout: int, max_redirects: int, disk_root: string, relative_path: string}  $options
     * @param  array<string, mixed>  $context
     */
    public function downloadCachedContent(array $options, array $context): string
    {
        return $this->push('cache.download', [
            'options' => [...$options, 'throttle' => self::providerThrottle()],
            'timezone' => date_default_timezone_get(),
            'context' => $context,
        ], self::CACHE_QUEUE_SUFFIX);
    }

    /**
     * Queue the Rust run (`post-process.run`) of each enabled post
     * process of $model for $event. A deleted playlist or EPG goes with its attributes, as its
     * row is gone by the time the worker runs.
     */
    public function runPostProcesses(Playlist|Epg $model, string $event, ?PlaylistSyncStatus $lastSync = null, bool $deleted = false): void
    {
        $target = [
            'type' => $model instanceof Epg ? 'epg' : 'playlist',
            'id' => $model->id,
            'attributes' => $deleted ? [
                'id' => $model->id,
                'uuid' => (string) $model->uuid,
                'name' => (string) $model->name,
                'url' => $model->url,
                // A model created in this request doesn't carry the column's default
                'status' => ($model->status ?? Status::Pending)->value,
                'sync_time' => $model->sync_time === null ? null : (float) $model->sync_time,
                'user_id' => $model->user_id,
            ] : null,
        ];

        // A playlist's assignments saved before its morph alias still name the class
        $types = array_unique([$model->getMorphClass(), $model::class]);
        PostProcess::query()
            ->join('processables', 'processables.post_process_id', '=', 'post_processes.id')
            ->whereIn('processables.processable_type', $types)
            ->where('processables.processable_id', $model->id)
            ->where('post_processes.event', $event)
            ->where('post_processes.enabled', true)
            ->orderBy('processables.id')
            ->pluck('post_processes.id')
            ->each(fn (int $postProcessId) => $this->push('post-process.run', [
                'post_process_id' => $postProcessId,
                'target' => $target,
                'sync_status_id' => $lastSync?->id,
            ]));
    }

    /**
     * Complete a sync run's phase (`sync.complete-phase`, in place of
     * SyncPipelineService::completePhase()'s own progression).
     */
    public function completeSyncPhase(int $syncRunId, SyncRunPhase $phase): string
    {
        return $this->push('sync.complete-phase', [
            'sync_run_id' => $syncRunId,
            'phase' => $phase->value,
        ]);
    }

    /**
     * SyncCompleted's listener (`sync.completed`): what follows a finished sync of a playlist,
     * custom playlist or EPG (`$model` names which), and the pipeline run it finished, if any.
     */
    public function syncCompleted(string $model, int $id, ?int $syncRunId): string
    {
        return $this->push('sync.completed', ['model' => $model, 'id' => $id, 'sync_run_id' => $syncRunId]);
    }

    /**
     * Push a job onto the Rust worker's queue (Laravel for Rust queue payload version 1), or
     * onto one of its other queues (the queue name with `$queueSuffix`), available now or after
     * `$delaySeconds`.
     *
     * @param  array<string, mixed>  $data  the Rust job struct's fields
     */
    public function push(string $job, array $data, string $queueSuffix = '', int $delaySeconds = 0): string
    {
        $id = Str::uuid7()->toString();
        $queue = config('services.rust_worker.queue').$queueSuffix;
        $payload = json_encode([
            'version' => 1,
            'id' => $id,
            'job' => $job,
            'data' => $data,
            'dispatched_at' => now()->getTimestamp(),
        ], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES);

        // Same writes as the Rust redis driver's push: the payload by delivery id, then the delivery
        // id on the available list with a token for workers blocked waiting on the queue, or on the
        // delayed set scored by when it's due (Unix milliseconds).
        Redis::connection('rust-worker')->command('eval', [
            <<<'LUA'
                redis.call('hset', KEYS[2], ARGV[1], ARGV[2])
                if ARGV[3] ~= '0' then
                    redis.call('zadd', KEYS[4], ARGV[3], ARGV[1])
                else
                    redis.call('rpush', KEYS[1], ARGV[1])
                    redis.call('rpush', KEYS[3], 1)
                end
                LUA,
            4,
            "queues:{{$queue}}",
            "queues:{{$queue}}:payloads",
            "queues:{{$queue}}:notify",
            "queues:{{$queue}}:delayed",
            Str::uuid7()->toString(),
            $payload,
            $delaySeconds > 0 ? (string) now()->addSeconds($delaySeconds)->getTimestampMs() : '0',
        ]);

        return $id;
    }
}
