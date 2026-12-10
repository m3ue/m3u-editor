<?php

namespace App\Services;

use App\Enums\SyncRunPhase;
use App\Jobs\MergeChannels;
use App\Jobs\MergeEpisodes;
use App\Jobs\ProbeChannelStreams;
use App\Jobs\ProcessM3uImport;
use App\Jobs\ProcessM3uImportComplete;
use App\Jobs\SyncSeriesStrmFiles;
use App\Jobs\SyncVodStrmFiles;
use App\Models\Epg;
use App\Models\EpgMap;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\PlaylistSyncStatus;
use App\Models\PostProcess;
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
     * Queue the Rust EPG channel import in place of ProcessEpgImport's parse and chunk jobs.
     * The context comes back unchanged to App\Jobs\RustWorker\EpgChannelsImported, which
     * then owns the download at $downloadPath (the worker drops it and fails the import itself
     * when the import fails).
     */
    public function importEpgChannels(Epg $epg, string $filePath, ?string $downloadPath, float $queuedAt, CarbonInterface $startedAt): string
    {
        return $this->push('epg.import-channels', [
            'epg_id' => $epg->id,
            'file' => $filePath,
            'timezone' => date_default_timezone_get(),
            'context' => [
                'download_path' => $downloadPath,
                'queued_at' => $queuedAt,
                'started_at' => (float) $startedAt->format('U.u'),
            ],
        ]);
    }

    /**
     * Queue the Rust EPG cache build: the worker parses the XMLTV into channels.json and
     * programmes.sqlite under $cacheRoot, then
     * App\Jobs\RustWorker\EpgCacheGenerated finishes the job (the worker fails the cache
     * itself when the build fails).
     *
     * @param  array{has_dvr: bool, progress_ceiling: int, total_channels: int, total_programmes: int}  $plan  from EpgCacheService::cacheBuildPlan()
     */
    public function generateEpgCache(Epg $epg, string $filePath, string $cacheRoot, array $plan, bool $notify, float $startedAt): string
    {
        return $this->push('epg.generate-cache', [
            'epg_id' => $epg->id,
            'uuid' => $epg->uuid,
            'file' => $filePath,
            'cache_root' => $cacheRoot,
            // Per-day buckets follow the app timezone, which may come from the General Settings
            'timezone' => date_default_timezone_get(),
            'progress_ceiling' => $plan['progress_ceiling'],
            'total_channels' => (int) $plan['total_channels'],
            'total_programmes' => (int) $plan['total_programmes'],
            'context' => [
                'has_dvr' => $plan['has_dvr'],
                'notify' => $notify,
                'started_at' => $startedAt,
            ],
        ]);
    }

    /**
     * Queue the Rust DVR epg_programmes population, reading the EPG's freshly built programme
     * store. App\Jobs\RustWorker\EpgDvrProgrammesPopulated
     * gets $context back and finishes the cache (the worker fails the cache itself when the
     * population fails).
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
     * Queue the Rust Xtream import in place of ProcessM3uImport::processXtreamApi() after the
     * base URL is resolved. App\Jobs\RustWorker\PlaylistImportStaged (or PlaylistImportFailed)
     * gets $context back and runs the editor-side steps.
     *
     * @param  array<string, mixed>  $options  from ProcessM3uImport::xtreamImportOptions()
     * @param  array{started_at: float, queued_at: ?float, is_new: bool, sync_run_id: ?int, backup: bool, chunk_options: array<string, bool>}  $context
     */
    public function importXtreamPlaylist(Playlist $playlist, array $options, array $context): string
    {
        return $this->push('playlist.import-xtream', [
            'options' => $options,
            'context' => $context,
        ]);
    }

    /**
     * Queue the Rust M3U import in place of ProcessM3uImport::processM3uPlus() once the batch
     * is numbered. App\Jobs\RustWorker\PlaylistImportStaged (or PlaylistImportFailed) gets
     * $context back.
     *
     * @param  array<string, mixed>  $options  from ProcessM3uImport::m3uImportOptions()
     * @param  array<string, mixed>  $context
     */
    public function importM3uPlaylist(Playlist $playlist, array $options, array $context): string
    {
        return $this->push('playlist.import-m3u', [
            'options' => $options,
            'context' => $context,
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
     * Queue the Rust series import of an Xtream import's series categories.
     * App\Jobs\RustWorker\PlaylistSeriesImported (or PlaylistImportFailed) gets $context back.
     *
     * @param  list<array{category_id: mixed, category_name: mixed, auto_enable: bool}>  $categories
     * @param  array<string, mixed>  $context
     */
    public function importPlaylistSeries(Playlist $playlist, string $batchNo, array $categories, array $context): string
    {
        $xtreamConfig = $playlist->xtream_config ?? [];

        return $this->push('playlist.import-series', [
            'options' => [
                'playlist_id' => $playlist->id,
                'user_id' => $playlist->user_id,
                'batch_no' => $batchNo,
                'base_url' => (string) ($xtreamConfig['url'] ?? ''),
                'username' => (string) ($xtreamConfig['username'] ?? ''),
                'password' => (string) ($xtreamConfig['password'] ?? ''),
                'user_agent' => $playlist->user_agent ?: ProcessM3uImport::DEFAULT_USER_AGENT,
                'verify_tls' => ! $playlist->disable_ssl_verification,
                'throttle' => self::providerThrottle(),
                'timezone' => date_default_timezone_get(),
                'queued_at' => $context['queued_at'] ?? null,
                'categories' => $categories,
            ],
            'context' => $context,
        ]);
    }

    /**
     * Queue the Rust half of ProcessM3uImportComplete (counts, invalidation, sync log and
     * cleanup). App\Jobs\RustWorker\PlaylistImportCompleted (or PlaylistImportFailed) gets
     * $context back and runs the rest of the job.
     *
     * @param  array<string, mixed>  $context
     */
    public function completeImport(ProcessM3uImportComplete $job, array $context): string
    {
        $playlist = Playlist::findOrFail($job->playlistId);

        return $this->push('playlist.import-complete', [
            'options' => [
                'playlist_id' => $job->playlistId,
                'user_id' => $job->userId,
                'batch_no' => $job->batchNo,
                'started_at' => (float) $job->start->format('U.u'),
                'is_new' => $job->isNew,
                'max_hit' => $job->maxHit,
                'running_live_import' => $job->runningLiveImport,
                'running_vod_import' => $job->runningVodImport,
                'running_series_import' => $job->runningSeriesImport,
                'previous_series_batch_no' => $job->previousSeriesBatchNo,
                'invalidate' => $job->resolveInvalidation(app(GeneralSettings::class)),
                'sync_logs_disabled' => ProcessM3uImportComplete::syncLogsDisabled($playlist),
                'log_limit' => (int) config('dev.max_channels'),
                'timezone' => date_default_timezone_get(),
                'queued_at' => $context['queued_at'] ?? null,
            ],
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
     * Queue the Rust run of a Find & Replace job or its reset (one of FindReplaceRun::JOBS), in
     * place of its PHP work. App\Jobs\RustWorker\FindReplaceRun sends the job's notification
     * (when $notify) and resumes $chain.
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
     * Queue the Rust series import of SyncXtreamSeries. App\Jobs\RustWorker\XtreamSeriesSynced
     * queues the enabled series' episodes.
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
     * Rebuild a playlist's media source matches for its Media Source Match phase, in place of
     * MatchMediaServerSources (`playlist.media-source-match`).
     * App\Jobs\RustWorker\MediaSourcesMatched gets $context back.
     *
     * @param  array{sync_run_id: ?int, chain?: ?string}  $context
     */
    public function matchMediaSources(Playlist $playlist, array $context): string
    {
        return $this->push('playlist.media-source-match', [
            'playlist_id' => $playlist->id,
            'timezone' => date_default_timezone_get(),
            'context' => $context,
        ]);
    }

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
     * Fetch a playlist's due VOD metadata from its Xtream provider for ProcessVodChannels
     * (`playlist.fetch-vod-metadata`).
     *
     * @param  array<int, array<int, int>>  $chunks
     * @param  array<string, mixed>  $context
     */
    public function fetchVodMetadata(Playlist $playlist, array $chunks, array $context, bool $refresh = false): string
    {
        return $this->pushVodMetadata($playlist, $chunks, $context, false, $refresh);
    }

    /**
     * Fetch named VOD channels' metadata (the fetch actions, through ProcessVodChannels):
     * the playlist's progress is left alone, and
     * App\Jobs\RustWorker\VodMetadataFetched notifies $notifyUserId and looks the fetched
     * channels' TMDB ids up instead of finishing a playlist run. $refresh fetches channels
     * fetched before again (Overwrite Existing Metadata).
     *
     * @param  array<int>  $channelIds  channels of $playlist
     */
    public function fetchVodMetadataItems(Playlist $playlist, array $channelIds, ?int $notifyUserId, bool $refresh = false): string
    {
        $channelIds = array_values(array_map('intval', $channelIds));
        sort($channelIds);

        return $this->pushVodMetadata($playlist, array_chunk($channelIds, 100), [
            'sync_run_id' => null,
            'items' => true,
            'notify_user_id' => $notifyUserId,
            'channel_ids' => $channelIds,
        ], true, $refresh);
    }

    /**
     * @param  array<int, array<int, int>>  $chunks
     * @param  array<string, mixed>  $context
     */
    private function pushVodMetadata(Playlist $playlist, array $chunks, array $context, bool $items, bool $refresh): string
    {
        $xtream = app(XtreamService::class)->init(playlist: $playlist, retryLimit: 5);

        return $this->push('playlist.fetch-vod-metadata', [
            'options' => [
                'playlist_id' => $playlist->id,
                'chunks' => $chunks,
                'xtream' => $xtream ? $xtream->rustConnection() : null,
                'rate_limited' => $xtream ? $xtream->isRateLimited() : false,
                'throttle' => self::providerThrottle(),
                'batch_concurrency' => (int) config('horizon.defaults.m3u-editor-queue.maxProcesses', 12),
                'items' => $items,
                'refresh' => $refresh,
            ],
            'timezone' => date_default_timezone_get(),
            'context' => $context,
        ]);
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
     * Fetch a playlist's series metadata for its Series Metadata phase, in place of
     * ProcessM3uImportSeriesEpisodes' chains of batches (`playlist.fetch-series-metadata`).
     *
     * @param  array<string, mixed>  $options
     * @param  array<string, mixed>  $context
     */
    public function fetchSeriesMetadata(Playlist $playlist, array $options, array $context): string
    {
        $xtream = app(XtreamService::class)->init(playlist: $playlist, retryLimit: 5);

        return $this->push('playlist.fetch-series-metadata', [
            'options' => [
                ...$options,
                'xtream' => $xtream ? $xtream->rustConnection() : null,
                'rate_limited' => $xtream ? $xtream->isRateLimited() : false,
                'throttle' => self::providerThrottle(),
            ],
            'timezone' => date_default_timezone_get(),
            'context' => $context,
        ]);
    }

    /**
     * Fetch named series' metadata (the fetch actions and failover repairs, through
     * ProcessM3uImportSeriesEpisodes), eligible or not, without the playlist's progress:
     * App\Jobs\RustWorker\SeriesMetadataFetched notifies and queues the fetched series'
     * TMDB lookup and STRM sync as Series::fetchMetadata() does.
     *
     * @param  array<int>  $seriesIds  series of $playlist
     */
    public function fetchSeriesMetadataItems(Playlist $playlist, array $seriesIds, bool $overwriteExisting, bool $notify, bool $syncStreamFiles): string
    {
        $seriesIds = array_values(array_map('intval', $seriesIds));
        sort($seriesIds);

        return $this->fetchSeriesMetadata($playlist, [
            'playlist_id' => $playlist->id,
            'user_id' => $playlist->user_id,
            'total' => count($seriesIds),
            'preserve_series_metadata' => ! $overwriteExisting && (bool) $playlist->preserve_series_metadata,
            'overwrite_existing' => $overwriteExisting,
            'abort_on_failure' => false,
            'series_ids' => $seriesIds,
        ], [
            'sync_run_id' => null,
            'items' => true,
            'series_ids' => $seriesIds,
            'notify' => $notify,
            'overwrite_existing' => $overwriteExisting,
            'sync_stream_files' => $syncStreamFiles,
        ]);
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
                'status' => $model->status->value,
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
     * Start a built sync run at its first pending phase (`sync.start-run`,
     * SyncPipelineService::startRun()).
     */
    public function startSyncRun(int $syncRunId): string
    {
        return $this->push('sync.start-run', ['sync_run_id' => $syncRunId]);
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
