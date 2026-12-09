<?php

/**
 * The phase-dispatch suite: SyncPipelineService::dispatchPhase() for the phases the worker
 * dispatches itself (Find & Replace with and without enabled rules, Channel Enable Rules, the
 * VOD and Series probes over customized and default probe settings, Media Source Match, the
 * VOD and Series STRM passes over the stream file settings and both login modes, Channel and
 * Series Merge, VOD Metadata with due movies and none), in PHP with its pushes recorded or as the
 * worker's `sync:dispatch-phase`. Each side prints one JSON line per job it would queue. The
 * `*-finish-*` runs instead feed a fetch's outcome to the phase's finish (VodMetadataFetched and
 * ProcessVodChannelsComplete, SeriesMetadataFetched and CheckSeriesImportProgress or the batch's
 * failed()), and the `custom-done-*` runs feed a finished Custom Playlist Sync rule to its finish
 * (PlaylistRulesRun). The `strm-done-*`, `rules-done-*`, `probe-*` and `tmdb-done-*` runs feed a
 * worker run's outcome to its finish: media server refreshes, post processes, the auto-probe and
 * a resumed chain. PHP's side of those cases is a golden recorded before the callbacks moved to
 * the worker (812ff128e). The suite then compares the playlists' and runs' status and the
 * notifications. The clock is pinned (PARITY_NOW).
 *
 * Usage: DB_DATABASE=<copy> php phase_dispatch.php setup <playlist_id>
 *        DB_DATABASE=<copy> php phase_dispatch.php php <playlist_id>
 *        DB_DATABASE=<copy> php phase_dispatch.php options <playlist_id> <out.json>
 *        DB_DATABASE=<copy> php phase_dispatch.php callbacks <playlist_id> <worker_output>
 *        DB_DATABASE=<copy> php phase_dispatch.php status <playlist_id>
 */

use App\Enums\SyncRunPhase;
use App\Jobs\CompleteSyncPhase;
use App\Jobs\FetchTmdbIds;
use App\Jobs\FireStreamFilesSyncedEvent;
use App\Jobs\ProcessM3uImportSeries;
use App\Jobs\ProcessM3uImportSeriesEpisodes;
use App\Jobs\ProcessVodChannels;
use App\Jobs\ProcessVodChannelsComplete;
use App\Jobs\QueueDynamicGroupCacheDownloads;
use App\Jobs\RefreshMediaServerLibraryJob;
use App\Jobs\RunCustomPlaylistProcessing;
use App\Jobs\RustWorker\DynamicGroupIdsCollected;
use App\Jobs\RustWorker\PlaylistRulesRun;
use App\Jobs\RustWorker\SeriesMetadataFetched;
use App\Jobs\RustWorker\VodMetadataFetched;
use App\Jobs\SyncDynamicGroups;
use App\Jobs\SyncPlexDvrJob;
use App\Models\Channel;
use App\Models\ChannelScrubber;
use App\Models\CustomPlaylist;
use App\Models\DynamicGroup;
use App\Models\Episode;
use App\Models\Group;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\PostProcess;
use App\Models\Season;
use App\Models\Series;
use App\Models\StreamFileSetting;
use App\Models\SyncRun;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Http;
use Spatie\Tags\Tag;

require __DIR__.'/bootstrap.php';

/**
 * The PHP job a chain the worker hands back carries, printed as the scrubber the goldens
 * recorded (ProcessChannelScrubber moved to the worker, so no PHP chain holds one any more).
 */
class ParityChainedScrubber
{
    use Queueable;

    public function __construct(public int $channelScrubberId) {}

    public function handle(): void {}
}

$mode = $argv[1];
$playlist = Playlist::findOrFail((int) $argv[2]);

/** Each case's phase, and its playlist: the configured one (false), the plain one with no rules and default settings (true), or the edge-case merge playlist ('merge'). */
$cases = [
    'find-replace' => ['find_replace', false],
    'find-replace-none-enabled' => ['find_replace', true],
    'enable-rules' => ['channel_enable_rules', false],
    'vod-probe' => ['vod_probe', false],
    'series-probe' => ['series_probe', false],
    'vod-probe-defaults' => ['vod_probe', true],
    'series-probe-defaults' => ['series_probe', true],
    'media-source-match' => ['media_source_match', false],
    'vod-strm' => ['vod_strm', false],
    'vod-strm-post-probe' => ['vod_strm_post_probe', false],
    'series-strm' => ['series_strm', false],
    'series-strm-post-probe' => ['series_strm_post_probe', false],
    'vod-strm-uuid-login' => ['vod_strm', true],
    'series-strm-uuid-login' => ['series_strm', true],
    'channel-merge' => ['channel_merge', false],
    'channel-merge-none' => ['channel_merge', true],
    'channel-merge-edge' => ['channel_merge', 'merge'],
    'series-merge' => ['series_merge', false],
    'series-merge-none' => ['series_merge', true],
    'series-merge-edge' => ['series_merge', 'merge'],
    'vod-metadata' => ['vod_metadata', false],
    'vod-metadata-none' => ['vod_metadata', true],
    'vod-finish-ok' => ['vod_metadata', false],
    'vod-finish-partial' => ['vod_metadata', false],
    'vod-finish-all-failed' => ['vod_metadata', 'merge'],
    'vod-finish-run-failed' => ['vod_metadata', true],
    'series-metadata' => ['series_metadata', false],
    'series-metadata-none' => ['series_metadata', true],
    'series-finish-ok' => ['series_metadata', false],
    'series-finish-quiet' => ['series_metadata', true],
    'series-finish-failed-series' => ['series_metadata', 'merge'],
    'series-finish-rate-limited' => ['series_metadata', true],
    'series-finish-run-failed' => ['series_metadata', 'merge'],
    'vod-tmdb' => ['vod_tmdb', false],
    'series-tmdb' => ['series_tmdb', false],
    'vod-tmdb-none' => ['vod_tmdb', true],
    'series-tmdb-none' => ['series_tmdb', 'merge'],
    'live-probe' => ['live_probe', false],
    'live-probe-off' => ['live_probe', true],
    'custom-sync' => ['custom_playlist_sync', false],
    'custom-sync-none' => ['custom_playlist_sync', true],
    'custom-sync-missing' => ['custom_playlist_sync', 'merge'],
    'custom-done-next' => ['custom_playlist_sync', false],
    'custom-done-series' => ['custom_playlist_sync', false],
    'custom-done-last' => ['custom_playlist_sync', false],
    'dynamic-groups' => ['dynamic_groups', false],
    'dynamic-groups-none' => ['dynamic_groups', true],
    'dynamic-collected' => ['dynamic_groups', false],
    'strm-done-vod' => ['vod_strm', false],
    'strm-done-vod-selected' => ['vod_strm_post_probe', false],
    'strm-done-series' => ['series_strm', false],
    'strm-done-failed' => ['series_strm_post_probe', false],
    'strm-done-outside' => ['vod_strm', 'merge'],
    'strm-done-series-outside' => ['series_strm', 'merge'],
    'rules-done-find-replace' => ['find_replace', false],
    'rules-done-sort-only' => ['find_replace', true],
    'rules-done-enable' => ['channel_enable_rules', false],
    'rules-done-enable-none' => ['channel_enable_rules', true],
    'rules-done-merge' => ['channel_merge', false],
    'rules-done-series-merge' => ['series_merge', 'merge'],
    'rules-done-chain' => ['find_replace', 'merge'],
    'probe-started-live' => ['live_probe', false],
    'probe-started-vod' => ['vod_probe', false],
    'probe-done-live' => ['live_probe', false],
    'probe-done-live-named' => ['live_probe', false],
    'probe-done-vod' => ['vod_probe', false],
    'probe-done-series-paused' => ['series_probe', false],
    'probe-done-vod-named' => ['vod_probe', false],
    'probe-done-empty' => ['series_probe', false],
    'probe-done-failed' => ['live_probe', false],
    'probe-done-vod-failed' => ['vod_probe', 'merge'],
    'tmdb-done-vod' => ['vod_tmdb', false],
    'tmdb-done-series-batched' => ['series_tmdb', false],
    'tmdb-done-failed' => ['vod_tmdb', 'merge'],
    'tmdb-done-outside' => ['vod_tmdb', true],
    'tmdb-done-outside-failed' => ['vod_tmdb', true],
];

/**
 * A finish case's fetch outcome (the worker's `playlist.fetch-vod-metadata` result), or null
 * for a dispatch case. Its release dates name the configured playlist's first VOD channels.
 *
 * @return array{stage: string, result: array<string, mixed>}|null
 */
/** A series fetch's context, as fetchPlaylist() sends it, started 125.4 seconds before the pinned clock. */
$seriesContext = fn (int $total, bool $notify): array => ['total' => $total, 'notify' => $notify, 'overwrite_existing' => false, 'sync_stream_files' => true, 'started_at' => Carbon\Carbon::parse(getenv('PARITY_NOW'))->getTimestamp() - 125.4];
$fetched = function (string $case) use ($playlist, $seriesContext): ?array {
    $movies = Channel::query()->where('playlist_id', $playlist->id)->where('is_vod', true)->orderBy('id')->limit(3)->pluck('id')->all();

    return match ($case) {
        'vod-finish-ok' => ['stage' => 'completed', 'result' => ['attempted' => 5, 'failed' => 0, 'total_chunks' => 1, 'failed_chunks' => 0, 'cooldown_started' => false, 'promoted_url' => null, 'release_dates' => [(string) $movies[0] => '2019-05-01', (string) $movies[1] => 'not a date']]],
        'vod-finish-partial' => ['stage' => 'completed', 'result' => ['attempted' => 10, 'failed' => 3, 'total_chunks' => 3, 'failed_chunks' => 1, 'cooldown_started' => false, 'promoted_url' => null, 'release_dates' => [(string) $movies[2] => '2001']]],
        'vod-finish-all-failed' => ['stage' => 'completed', 'result' => ['attempted' => 4, 'failed' => 4, 'total_chunks' => 1, 'failed_chunks' => 0, 'cooldown_started' => false, 'promoted_url' => null]],
        'vod-finish-run-failed' => ['stage' => 'failed', 'result' => ['message' => 'provider unreachable']],
        'series-finish-ok' => ['stage' => 'completed', 'result' => ['processed' => 150, 'failed_series' => null, 'rate_limited' => false, 'cooldown_started' => false, 'promoted_url' => null], 'context' => $seriesContext(150, true)],
        'series-finish-quiet' => ['stage' => 'completed', 'result' => ['processed' => 3, 'failed_series' => null, 'rate_limited' => false, 'cooldown_started' => false, 'promoted_url' => null], 'context' => $seriesContext(3, false)],
        'series-finish-failed-series' => ['stage' => 'completed', 'result' => ['processed' => 7, 'failed_series' => ['id' => 42, 'name' => 'Broken Show'], 'rate_limited' => false, 'cooldown_started' => false, 'promoted_url' => null], 'context' => $seriesContext(20, true)],
        'series-finish-rate-limited' => ['stage' => 'completed', 'result' => ['processed' => 2, 'failed_series' => null, 'rate_limited' => true, 'cooldown_started' => false, 'promoted_url' => null], 'context' => $seriesContext(20, true)],
        'series-finish-run-failed' => ['stage' => 'failed', 'result' => ['message' => str_repeat('The provider closed the connection. ', 9)], 'context' => $seriesContext(20, true)],
        default => null,
    };
};

/**
 * A Custom Playlist Sync rule's arguments (AutoSyncGroupsToCustomPlaylist::arguments()), from
 * the configured playlist's rule at the index as the dispatcher builds it.
 */
$ruleArguments = function (int $index) use ($playlist): array {
    $rule = Playlist::findOrFail($playlist->id)->auto_sync_to_custom_config[$index];
    $isSeries = $rule['type'] === 'series_categories';

    return [
        'userId' => $playlist->user_id,
        'playlistId' => $playlist->id,
        'groupIds' => array_map('intval', $rule['groups']),
        'customPlaylistId' => (int) $rule['custom_playlist_id'],
        'data' => ['mode' => $rule['mode'] ?? 'original', 'category' => $rule['category'] ?? null, 'new_category' => $rule['new_category'] ?? null],
        'type' => $isSeries ? 'series' : 'channel',
        'syncMode' => $rule['sync_mode'] ?? 'full_sync',
        'channelIds' => $isSeries ? [] : array_map('intval', $rule['channels'] ?? []),
        'channelNamePatterns' => $isSeries ? [] : array_values(array_filter($rule['channel_name_patterns'] ?? [], 'is_string')),
    ];
};
/** A rule-done case's finished rule, the rules after it and its active groups, or null. */
$ruleDone = function (string $case) use ($ruleArguments): ?array {
    return match ($case) {
        'custom-done-next' => (function () use ($ruleArguments): array {
            $rule = $ruleArguments(0);

            return ['rule' => $rule, 'pending' => [$ruleArguments(1), $ruleArguments(2)], 'active_group_ids' => Group::query()->whereIn('id', $rule['groupIds'])->orderBy('id')->pluck('id')->all()];
        })(),
        'custom-done-series' => ['rule' => $ruleArguments(1), 'pending' => [$ruleArguments(2)], 'active_group_ids' => []],
        'custom-done-last' => ['rule' => $ruleArguments(2), 'pending' => [], 'active_group_ids' => $ruleArguments(2)['groupIds']],
        default => null,
    };
};

/**
 * A collected Dynamic Groups case's TMDB ids by rule index: the hot movies (a shared id, an
 * unknown one), the popular shows, and nothing for the rule TMDB returned nothing for.
 */
$dynamicCollected = function (string $case) use ($playlist): ?array {
    if ($case !== 'dynamic-collected') {
        return null;
    }
    $movies = Channel::query()->where('playlist_id', $playlist->id)->where('is_vod', true)->whereNotNull('tmdb_id')->orderBy('id')->limit(6)->pluck('tmdb_id')->all();
    $shows = Series::query()->where('playlist_id', $playlist->id)->whereNotNull('tmdb_id')->orderBy('id')->limit(4)->pluck('tmdb_id')->all();

    // Strings, as the worker's collection sends them
    return ['0' => array_map('strval', ['999999999', ...array_reverse($movies)]), '1' => array_map('strval', $shows), '4' => []];
};

/**
 * A finished worker run's case: the callback that took its outcome and the data it got
 * (`{callback, data}`), or null. Outside the pipeline a run has no sync run.
 *
 * @return array{callback: string, data: array<string, mixed>}|null
 */
$finished = function (string $case, int $runId, int $playlistId) use ($playlist): ?array {
    $strm = fn (string $kind, ?string $phase, array $result, array $context = []): array => ['callback' => 'StrmFilesSynced', 'data' => ['playlist_id' => $playlistId, 'kind' => $kind, 'stage' => 'completed', 'result' => $result, 'context' => ['sync_run_id' => $runId, 'completion_phase' => $phase, ...$context]]];
    $rules = fn (string $kind, array $result, array $context = []): array => ['callback' => 'PlaylistRulesRun', 'data' => ['playlist_id' => $playlistId, 'kind' => $kind, 'result' => $result, 'context' => ['sync_run_id' => $runId, ...$context]]];
    $movies = fn (): array => Channel::query()->where('playlist_id', $playlist->id)->where('is_vod', true)->orderBy('id')->limit(3)->pluck('id')->all();
    $sort = ['live' => 2, 'vod' => 0, 'series' => 1, 'completed_in' => 0.5];
    $probe = fn (string $kind, string $stage, array $result, array $context = [], ?int $playlistId = null): array => ['callback' => 'StreamProbeProgress', 'data' => ['playlist_id' => $playlistId ?? $playlist->id, 'kind' => $kind, 'stage' => $stage, 'result' => $result, 'context' => ['sync_run_id' => $runId, ...$context]]];
    $tmdb = fn (string $stage, array $result, array $context): array => ['callback' => 'TmdbIdsFetched', 'data' => ['playlist_id' => $playlistId, 'stage' => $stage, 'result' => $result, 'context' => ['sync_run_id' => $runId, 'completion_phase' => null, 'batched' => false, 'send_completion_notification' => false, 'user_id' => $playlist->user_id, ...$context]]];
    $postCompletion = fn (): string => base64_encode(serialize([new ParityChainedScrubber((int) ChannelScrubber::query()->orderBy('id')->value('id'))]));
    // The setup stamps these as probed at noon (start is the probe pass's)
    $start = '2026-11-30 00:00:00';
    $probedLive = fn (): array => Channel::query()->where('playlist_id', $playlist->id)->where('is_vod', false)->whereNotNull('stream_stats_probed_at')->orderBy('id')->limit(2)->pluck('id')->all();
    $probedMovies = fn (): array => Channel::query()->where('playlist_id', $playlist->id)->where('is_vod', true)->whereNotNull('stream_stats_probed_at')->orderBy('id')->pluck('id')->all();
    $probedEpisodes = fn (): array => Episode::query()->where('playlist_id', $playlist->id)->whereNotNull('stream_stats_probed_at')->orderBy('id')->pluck('id')->all();

    return match ($case) {
        'strm-done-vod' => $strm('vod', 'vod_strm', ['total' => 40, 'sync_locations' => 1, 'orphans_removed' => 2], ['notify' => true]),
        'strm-done-vod-selected' => $strm('vod', 'vod_strm_post_probe', ['total' => 3, 'sync_locations' => 1, 'orphans_removed' => 0], ['notify' => false, 'channel_ids' => $movies()]),
        'strm-done-series' => $strm('series', 'series_strm', ['total' => 10, 'sync_locations' => 1, 'orphans_removed' => 0, 'errors' => [['series_name' => 'Broken "Show"', 'message' => 'Permission denied'], ['series_name' => '', 'message' => '']]], ['notify' => true]),
        'strm-done-failed' => ['callback' => 'StrmFilesSynced', 'data' => ['playlist_id' => $playlistId, 'kind' => 'series', 'stage' => 'failed', 'result' => ['message' => 'disk full'], 'context' => ['sync_run_id' => $runId, 'completion_phase' => 'series_strm_post_probe', 'notify' => false]]],
        'strm-done-outside' => $strm('vod', null, ['total' => 5, 'sync_locations' => 1, 'orphans_removed' => 0], ['sync_run_id' => null, 'notify' => true]),
        'strm-done-series-outside' => $strm('series', null, ['total' => 5, 'sync_locations' => 1, 'orphans_removed' => 0, 'errors' => []], ['sync_run_id' => null]),
        'rules-done-find-replace' => $rules('find_replace', ['find_replace' => ['live_channels' => 1, 'vod_channels' => 0, 'series' => 2, 'live_groups' => 0, 'vod_groups' => 1, 'categories' => 3, 'completed_in' => 1.25], 'sort_alpha' => $sort]),
        'rules-done-sort-only' => $rules('find_replace', ['find_replace' => null, 'sort_alpha' => ['live' => 0, 'vod' => 0, 'series' => 0, 'completed_in' => 0.0]]),
        'rules-done-enable' => $rules('channel_enable', ['ran' => true, 'enabled' => 4, 'disabled' => 0, 'invalid_rules' => ['Bad (regex'], 'completed_in' => 2.0]),
        'rules-done-enable-none' => $rules('channel_enable', ['ran' => false, 'enabled' => 0, 'disabled' => 0, 'invalid_rules' => [], 'completed_in' => 0.01]),
        'rules-done-merge' => $rules('channel_merge', ['merges' => [['processed' => 12, 'deactivated' => 3, 'enabled_changed' => true], ['processed' => 0, 'deactivated' => 0, 'enabled_changed' => false]]], ['user_id' => $playlist->user_id]),
        'rules-done-series-merge' => $rules('series_merge', ['linked_series' => 5, 'processed_episodes' => 40, 'deactivated_episodes' => 2]),
        // Queued on its own: the chain the job was part of resumes (a scrubber)
        // Genre reclassify runs on the playlists the lookup touched (the configured one opts in)
        'tmdb-done-vod' => $tmdb('completed', ['found' => 3, 'not_found' => 1, 'skipped' => 2, 'errors' => 0], ['completion_phase' => 'vod_tmdb', 'vod_playlist_ids' => [$playlist->id], 'series_playlist_ids' => []]),
        'tmdb-done-series-batched' => $tmdb('completed', ['found' => 120, 'not_found' => 7, 'skipped' => 0, 'errors' => 2], ['completion_phase' => 'series_tmdb', 'batched' => true]),
        'tmdb-done-failed' => $tmdb('failed', ['message' => null], ['completion_phase' => 'vod_tmdb', 'vod_playlist_ids' => [$playlistId], 'series_playlist_ids' => []]),
        // Outside the pipeline: the post-completion jobs run (not after a failed small run)
        'tmdb-done-outside' => $tmdb('completed', ['found' => 0, 'not_found' => 0, 'skipped' => 0, 'errors' => 0], ['sync_run_id' => null, 'send_completion_notification' => true, 'vod_playlist_ids' => [], 'series_playlist_ids' => [$playlist->id], 'post_completion' => $postCompletion()]),
        'tmdb-done-outside-failed' => $tmdb('failed', ['message' => 'TMDB unreachable'], ['sync_run_id' => null, 'post_completion' => $postCompletion()]),
        'probe-started-live' => $probe('live', 'started', ['total' => 7]),
        'probe-started-vod' => $probe('vod', 'started', ['total' => 12]),
        'probe-done-live' => $probe('live', 'completed', ['total' => 6, 'start' => $start]),
        // Named channels (no playlist): their first channel's user
        'probe-done-live-named' => $probe('live', 'completed', ['total' => 2, 'start' => $start], ['channel_ids' => $probedLive()], 0),
        'probe-done-vod' => $probe('vod', 'completed', ['total' => 9, 'start' => $start, 'inferred' => 1, 'breaker' => null]),
        'probe-done-series-paused' => $probe('series', 'completed', ['total' => 40, 'start' => $start, 'inferred' => 0, 'breaker' => ['attempted' => 25, 'failed' => 20, 'tripped' => true], 'failure_threshold' => 55]),
        'probe-done-vod-named' => $probe('vod', 'completed', ['total' => 4, 'start' => $start, 'inferred' => 0, 'breaker' => ['attempted' => 4, 'failed' => 1, 'tripped' => false]], ['channel_ids' => $probedMovies(), 'episode_ids' => array_slice($probedEpisodes(), 0, 1), 'notify_user_id' => $playlist->user_id], 0),
        'probe-done-empty' => $probe('series', 'empty', ['inferred' => 0]),
        'probe-done-failed' => $probe('live', 'failed', ['message' => 'ffprobe not found']),
        'probe-done-vod-failed' => $probe('vod', 'failed', ['message' => 'Playlist "Merge" was deleted'], ['sync_run_id' => null], 0),
        'rules-done-chain' => $rules('find_replace', ['find_replace' => null, 'sort_alpha' => $sort], ['sync_run_id' => null, 'chain' => app(RustWorker::class)->takeChain((new ParityChainedScrubber(1))->chain([new ParityChainedScrubber((int) ChannelScrubber::query()->orderBy('id')->value('id'))]))]),
        default => null,
    };
};

if ($mode === 'setup') {
    $plain = Playlist::factory()->for($playlist->user)->createQuietly([
        'name' => 'Plain Playlist',
        'find_replace_rules' => [['enabled' => false, 'column' => 'title', 'find_replace' => 'x', 'replace_with' => 'y']],
    ]);
    $playlist->forceFill([
        'find_replace_rules' => [
            ['enabled' => true, 'target' => 'channels', 'column' => 'title', 'find_replace' => 'HD', 'replace_with' => '', 'use_regex' => false],
            ['enabled' => false, 'target' => 'channels', 'column' => 'name', 'find_replace' => 'x', 'replace_with' => 'y', 'use_regex' => false],
        ],
        'sort_alpha_config' => [['enabled' => true, 'target' => 'live_groups', 'column' => 'title', 'sort' => 'ASC', 'group' => []]],
        'channel_enable_rules' => [
            ['enabled' => true, 'action' => 'disable', 'column' => 'title', 'pattern' => 'Test', 'use_regex' => false],
            ['enabled' => false, 'action' => 'enable', 'column' => 'name', 'pattern' => 'x', 'use_regex' => false],
        ],
        'probe_timeout' => 30,
        'probe_use_batching' => true,
        'auto_probe_vod_streams_only_unprobed' => false,
        'auto_probe_vod_streams_include_disabled' => true,
        'auto_probe_vod_streams_retry_failed_days' => -2,
        'auto_probe_vod_streams_failure_threshold' => 55,
        'auto_probe_series_scope' => 'season',
        'default_auth_mode' => 'disabled',
        'internal_auth_secret' => 'parity-secret',
        'prefer_media_server_sources' => true,
        'auto_merge_channels_enabled' => true,
        'auto_merge_deactivate_failover' => true,
        'auto_probe_streams' => true,
        'auto_probe_streams_only_unprobed' => false,
        'auto_probe_streams_include_disabled' => true,
        'auto_merge_config' => [
            'merge_vod' => '1',
            'merge_series' => true,
            'merge_key' => 'tmdb_id',
            'check_resolution' => true,
            'force_complete_remerge' => 1,
            'prefer_catchup_as_primary' => true,
            'new_channels_only' => false,
            'scrubber_aware_master_selection' => true,
            'preferred_playlist_id' => (string) $plain->id,
            'failover_playlists' => [['playlist_failover_id' => $plain->id], (string) ($plain->id + 50), $playlist->id, ['playlist_failover_id' => null], 0],
            'priority_attributes' => ['resolution', 'codec'],
            'group_priorities' => [['group_id' => 3, 'weight' => 10]],
            'prefer_codec' => 'hevc',
            'regex_patterns' => ['/\\bHD\\b/i'],
            'fallback_name_matching_enabled' => true,
            'fallback_alias_rules' => [['from' => 'A', 'to' => 'B']],
        ],
    ])->saveQuietly();
    // Edge cases: an unknown merge key, falsy weighted options, a zero preferred playlist
    $merge = Playlist::factory()->for($playlist->user)->createQuietly([
        'name' => 'Merge Playlist',
        'auto_merge_channels_enabled' => true,
        'auto_merge_config' => [
            'merge_vod' => true,
            'merge_series' => 'yes',
            'merge_key' => 'title',
            'exclude_disabled_groups' => '0',
            'priority_keywords' => [],
            'preferred_playlist_id' => 0,
            'failover_playlists' => [$plain->id, $plain->id],
            'regex_patterns' => [],
            'fallback_name_matching_enabled' => '0',
        ],
    ]);
    // Two recurring scrubbers and a one-off on the configured playlist, a recurring one on the plain one
    foreach ([[$playlist, true], [$playlist, false], [$playlist, true], [$plain, true]] as $index => [$owner, $recurring]) {
        ChannelScrubber::query()->insert(['name' => "Parity scrubber {$index}", 'user_id' => $owner->user_id, 'playlist_id' => $owner->id, 'recurring' => $recurring, 'created_at' => now(), 'updated_at' => now()]);
    }
    // 250 due movies (three chunks); the rest were fetched already
    Channel::query()->where('playlist_id', $playlist->id)->where('is_vod', true)->update(['last_metadata_fetch' => now()]);
    $due = Channel::query()->where('playlist_id', $playlist->id)->where('is_vod', true)->whereNotNull('source_id')->orderBy('id')->offset(20)->limit(250)->pluck('id');
    Channel::query()->whereIn('id', $due)->update(['enabled' => true, 'last_metadata_fetch' => null]);
    // 150 series due for metadata; the rest disabled
    Series::query()->where('playlist_id', $playlist->id)->update(['enabled' => false]);
    $dueSeries = Series::query()->where('playlist_id', $playlist->id)->orderBy('id')->limit(150)->pluck('id');
    Series::query()->whereIn('id', $dueSeries)->update(['enabled' => true, 'last_metadata_fetch' => null]);
    // One stream file setting with every field set, one with the nullable ones left null
    $vodSetting = StreamFileSetting::factory()->for($playlist->user)->create([
        'type' => 'vod',
        'location' => '/media/vod',
        'url_type' => 'direct',
        'path_structure' => ['group', 'title'],
        'filename_metadata' => ['year', 'tmdb_id'],
        'folder_metadata' => ['year'],
        'tmdb_id_format' => 'curly',
        'tmdb_id_apply_to' => 'both',
        'name_filter_enabled' => true,
        'name_filter_patterns' => ['HD', '4K'],
        'refresh_media_server' => true,
        'refresh_delay_seconds' => 12,
        'trash_guide_naming_enabled' => true,
        'movie_format' => '{title} ({year})',
        'version_detection_pattern' => '\\d+p',
        'group_versions' => false,
        'use_stream_stats' => false,
        'trash_movie_components' => ['quality'],
    ]);
    $seriesSetting = StreamFileSetting::factory()->for($playlist->user)->create(['type' => 'series']);
    DB::table('stream_file_settings')->where('id', $seriesSetting->id)->update([
        'path_structure' => null,
        'filename_metadata' => null,
        'name_filter_patterns' => null,
        'trash_movie_components' => null,
        'trash_episode_components' => null,
    ]);
    $strmSettings = [
        'default_vod_stream_file_setting_id' => $vodSetting->id,
        'vod_stream_file_sync_location' => '/legacy/vod',
        'vod_stream_file_sync_path_structure' => ['group', 'year'],
        'vod_stream_file_sync_generate_nfo' => true,
        'stream_file_sync_enabled' => true,
        'stream_file_sync_include_series' => false,
        'stream_file_sync_replace_char' => 'dash',
    ];
    foreach ($strmSettings as $name => $value) {
        DB::table('settings')->updateOrInsert(['group' => 'general', 'name' => $name], ['payload' => json_encode($value), 'locked' => false]);
    }
    // A TMDB lookup's settings: every new or enabled item, a name filter on the VOD side
    foreach (['tmdb_api_key' => 'parity-tmdb-key', 'tmdb_language' => 'de-DE', 'tmdb_rate_limit' => 25, 'tmdb_auto_lookup_all_new' => 'both', 'tmdb_confidence_threshold' => 82, 'tmdb_auto_create_groups' => true, 'vod_stream_file_sync_name_filter_enabled' => true, 'vod_stream_file_sync_name_filter_patterns' => ['4K', 'HDR']] as $name => $value) {
        DB::table('settings')->updateOrInsert(['group' => 'general', 'name' => $name], ['payload' => json_encode($value), 'locked' => false]);
    }
    foreach (['enable_provider_request_delay' => 'true', 'provider_request_delay_ms' => '250', 'provider_max_concurrent_requests' => '4'] as $name => $payload) {
        DB::table('settings')->updateOrInsert(['group' => 'general', 'name' => $name], ['payload' => $payload, 'locked' => false]);
    }

    // Custom Playlist Sync: two targets (the live one with a processing rule), a tag the "select"
    // rule finds by its slug, a soft-deleted and a blank-named group, and two live groups created
    // this run for the "new only" rule
    $liveTarget = CustomPlaylist::factory()->for($playlist->user)->createQuietly([
        'name' => 'Auto Live',
        'uuid' => 'parity-auto-live',
        'processing_config' => [['enabled' => true, 'type' => 'sort', 'target' => 'groups'], ['enabled' => false, 'type' => 'renumber']],
    ]);
    $seriesTarget = CustomPlaylist::factory()->for($playlist->user)->createQuietly(['name' => 'Auto Series', 'uuid' => 'parity-auto-series']);
    Tag::findOrCreate('Movies Picks', 'parity-auto-live');
    $live = Group::query()->where('playlist_id', $playlist->id)->where('type', 'live')->orderBy('id')->limit(6)->pluck('id')->all();
    $vod = Group::query()->where('playlist_id', $playlist->id)->where('type', 'vod')->orderBy('id')->limit(2)->pluck('id')->all();
    $categories = DB::table('categories')->where('playlist_id', $playlist->id)->orderBy('id')->limit(2)->pluck('id')->all();
    DB::table('groups')->where('playlist_id', $playlist->id)->update(['new' => false]);
    DB::table('groups')->where('id', $live[2])->update(['deleted_at' => now()]);
    DB::table('groups')->where('id', $live[3])->update(['name' => '  ']);
    DB::table('groups')->whereIn('id', [$live[4], $live[5]])->update(['new' => true, 'created_at' => now()]);
    DB::table('groups')->where('id', $live[1])->update(['new' => true]);
    $playlist->forceFill(['auto_sync_to_custom_config' => [
        ['enabled' => true, 'custom_playlist_id' => $liveTarget->id, 'type' => 'live_groups', 'group_filter' => 'selected', 'groups' => [$live[0], (string) $live[1], $live[2], $live[3], 999999], 'mode' => 'original', 'sync_mode' => 'full_sync', 'channels' => ['12', 7], 'channel_name_patterns' => ['^US: (News|Sports)', 'a/b', '', 5]],
        ['enabled' => '1', 'custom_playlist_id' => (string) $liveTarget->id, 'type' => 'vod_groups', 'groups' => $vod, 'mode' => 'select', 'category' => 'movies-picks', 'sync_mode' => 'add_only'],
        ['enabled' => true, 'custom_playlist_id' => $seriesTarget->id, 'type' => 'series_categories', 'groups' => $categories, 'mode' => 'create', 'new_category' => 'Binge Ready', 'sync_mode' => 'full_sync', 'channels' => [1]],
        ['enabled' => true, 'custom_playlist_id' => $liveTarget->id, 'type' => 'live_groups', 'group_filter' => 'new_only', 'mode' => 'original', 'sync_mode' => 'full_sync', 'channels' => [3]],
        ['enabled' => false, 'custom_playlist_id' => $liveTarget->id, 'type' => 'live_groups', 'groups' => [$live[0], $live[2]]],
        ['enabled' => true, 'custom_playlist_id' => 0, 'type' => 'live_groups', 'groups' => [$live[0]]],
        ['enabled' => true, 'custom_playlist_id' => $liveTarget->id, 'type' => 'live_groups', 'groups' => []],
        ['enabled' => true, 'custom_playlist_id' => $liveTarget->id, 'type' => 'vod_groups', 'group_filter' => 'new_only'],
    ]])->saveQuietly();
    $merge->forceFill(['auto_sync_to_custom_config' => [['enabled' => true, 'custom_playlist_id' => 987654, 'type' => 'live_groups', 'groups' => [$live[0]]]]])->saveQuietly();

    // Dynamic Groups: shared TMDB ids across the movies, rules of every shape (a padded name, a
    // disabled rule, an invalid one, one TMDB returns nothing for), a row whose rule is gone and
    // one the sync updates, and member caching on
    DB::table('channels')->where('playlist_id', $playlist->id)->where('is_vod', true)->whereIn('id', Channel::query()->where('playlist_id', $playlist->id)->where('is_vod', true)->orderBy('id')->limit(30)->pluck('id'))->update(['tmdb_id' => DB::raw('(800000 + id % 7)::text')]);
    DB::table('series')->where('playlist_id', $playlist->id)->whereIn('id', Series::query()->where('playlist_id', $playlist->id)->orderBy('id')->limit(12)->pluck('id'))->update(['tmdb_id' => DB::raw('(810000 + id % 5)::text')]);
    $playlist->forceFill(['dynamic_groups_config' => [
        ['type' => 'vod', 'source' => 'trending', 'name' => ' Hot Movies ', 'enabled' => true, 'tmdb_params' => ['time_window' => 'day', 'pages' => 2, 'path' => 'a/b'], 'cache_enabled' => true],
        ['type' => 'series', 'source' => 'popular', 'name' => 'Popular Shows', 'enabled' => '1'],
        ['type' => 'vod', 'source' => 'popular', 'name' => 'Off Movies', 'enabled' => false, 'tmdb_params' => ['region' => 'US']],
        ['type' => 'vod', 'source' => '', 'name' => 'Invalid'],
        ['type' => 'vod', 'source' => 'now_playing', 'name' => 'Nothing Yet', 'enabled' => true],
    ]])->saveQuietly();
    DynamicGroup::query()->insert([
        ['playlist_id' => $playlist->id, 'user_id' => $playlist->user_id, 'type' => 'vod', 'source' => 'upcoming', 'name' => 'Old Group', 'tmdb_params' => '[]', 'sort_order' => 9, 'enabled' => true, 'created_at' => now()->subDay(), 'updated_at' => now()->subDay()],
        ['playlist_id' => $playlist->id, 'user_id' => $playlist->user_id, 'type' => 'series', 'source' => 'popular', 'name' => 'Popular Shows', 'tmdb_params' => '{"pages":1}', 'sort_order' => 7, 'enabled' => false, 'created_at' => now()->subDay(), 'updated_at' => now()->subDay()],
    ]);
    DB::table('settings')->updateOrInsert(['group' => 'general', 'name' => 'enable_cache'], ['payload' => 'true', 'locked' => false]);

    // The STRM finish: the global VOD setting and a VOD group's refresh one server, the series
    // setting (on two series) another, a setting nothing uses a third; post processes on the
    // synced events, one disabled; the merge playlist auto-probes
    $servers = collect(['Parity Jellyfin', 'Parity Emby', 'Parity Unused'])->map(fn (string $name) => MediaServerIntegration::factory()->for($playlist->user)->create(['name' => $name, 'type' => 'jellyfin']));
    $vodSetting->forceFill(['media_server_integration_id' => $servers[0]->id])->save();
    $groupSetting = StreamFileSetting::factory()->for($playlist->user)->create(['type' => 'vod', 'refresh_media_server' => true, 'media_server_integration_id' => $servers[1]->id, 'refresh_delay_seconds' => 30]);
    DB::table('groups')->where('id', $vod[0])->update(['stream_file_setting_id' => $groupSetting->id]);
    $seriesSetting->forceFill(['refresh_media_server' => true, 'media_server_integration_id' => $servers[1]->id, 'refresh_delay_seconds' => 8])->save();
    DB::table('series')->whereIn('id', Series::query()->where('playlist_id', $playlist->id)->orderBy('id')->limit(2)->pluck('id'))->update(['stream_file_setting_id' => $seriesSetting->id]);
    StreamFileSetting::factory()->for($playlist->user)->create(['type' => 'vod', 'refresh_media_server' => true, 'media_server_integration_id' => $servers[2]->id]);
    foreach ([['vod_stream_files_synced', true], ['series_stream_files_synced', true], ['vod_stream_files_synced', false]] as [$event, $enabled]) {
        foreach ([$playlist, $merge] as $owner) {
            $owner->postProcesses()->attach(PostProcess::factory()->for($playlist->user)->create(['name' => "Parity {$event}", 'event' => $event, 'enabled' => $enabled]));
        }
    }
    $merge->forceFill(['auto_probe_vod_streams' => true])->saveQuietly();

    // Genre reclassify: the configured playlist opts in for both; its first VOD channels carry
    // genres of every shape (one disabled), the rest none; a padded lower-cased "action" group
    // already exists; series outside the protected categories carry genres (one a DVR series)
    $playlist->forceFill(['reclassify_vod_groups_to_tmdb_genres' => true, 'reclassify_series_categories_to_tmdb_genres' => true])->saveQuietly();
    $merge->forceFill(['reclassify_vod_groups_to_tmdb_genres' => false])->saveQuietly();
    Group::factory()->createQuietly(['playlist_id' => $playlist->id, 'user_id' => $playlist->user_id, 'name' => ' action ', 'name_internal' => ' action ', 'type' => 'vod', 'enabled' => false, 'custom' => true]);
    $genres = ['Action, Comedy', 'Drama', ['Science Fiction', 'Action'], 'Western', 'Uncategorized', 'DOCUMENTARY', '', ['', 'Drama'], 'Drama'];
    foreach (Channel::query()->where('playlist_id', $playlist->id)->where('is_vod', true)->orderBy('id')->limit(count($genres))->get(['id', 'info']) as $index => $channel) {
        DB::table('channels')->where('id', $channel->id)->update(['info' => json_encode([...($channel->info ?? []), 'genre' => $genres[$index]]), 'enabled' => $index !== 8]);
    }
    foreach (['Kids', 'Animation, Drama', 'reality', null, 'Drama', 'Kids'] as $index => $genre) {
        // Outside the categories the series Custom Playlist Sync rule selects (protected)
        $series = Series::query()->where('playlist_id', $playlist->id)->whereNotIn('category_id', $categories)->orderBy('id')->skip($index)->first();
        DB::table('series')->where('id', $series->id)->update(['genre' => $genre, 'enabled' => true, 'import_batch_no' => $index === 5 ? 'dvr' : $series->import_batch_no]);
    }

    // The probe finish: three live channels, three VOD channels (one failed) and three of four
    // new episodes (one inferred) probed since the pass started, one live channel before it
    $probedAt = '2026-11-30 12:00:00';
    $stats = json_encode([['stream' => ['codec_type' => 'video', 'codec_name' => 'h264']]]);
    $live = Channel::query()->where('playlist_id', $playlist->id)->where('is_vod', false)->orderBy('id')->limit(4)->pluck('id');
    DB::table('channels')->whereIn('id', $live->take(3))->update(['stream_stats' => $stats, 'stream_stats_probed_at' => $probedAt]);
    DB::table('channels')->where('id', $live->last())->update(['stream_stats' => $stats, 'stream_stats_probed_at' => '2026-11-29 12:00:00']);
    $movies = Channel::query()->where('playlist_id', $playlist->id)->where('is_vod', true)->orderBy('id')->limit(3)->pluck('id');
    DB::table('channels')->whereIn('id', $movies->take(2))->update(['stream_stats' => $stats, 'stream_stats_probed_at' => $probedAt]);
    DB::table('channels')->where('id', $movies->last())->update(['stream_stats_probed_at' => $probedAt]);
    $show = Series::query()->where('playlist_id', $playlist->id)->orderBy('id')->firstOrFail();
    $season = Season::factory()->createQuietly(['user_id' => $playlist->user_id, 'playlist_id' => $playlist->id, 'category_id' => $show->category_id, 'series_id' => $show->id, 'season_number' => 1]);
    $episodes = collect(range(1, 4))->map(fn (int $number): int => Episode::factory()->createQuietly(['user_id' => $playlist->user_id, 'playlist_id' => $playlist->id, 'series_id' => $show->id, 'season_id' => $season->id, 'season' => 1, 'episode_num' => $number])->id)->take(3);
    DB::table('episodes')->whereIn('id', $episodes)->update(['stream_stats' => $stats, 'stream_stats_probed_at' => $probedAt]);
    DB::table('episodes')->where('id', $episodes->last())->update(['stream_stats_inferred_from_id' => $episodes->first()]);

    foreach ($cases as $name => [$phase, $onPlain]) {
        $target = match ($onPlain) {
            'merge' => $merge,
            true => $plain,
            false => $playlist,
        };
        SyncRun::create([
            'playlist_id' => $target->id,
            'user_id' => $target->user_id,
            'trigger' => $name,
            'status' => 'running',
            'current_phase' => $phase,
            'phases' => ['import', $phase, 'sync_completed'],
            'phase_statuses' => ['import' => 'completed'],
            'context' => ['playlist_id' => $target->id, 'user_id' => $target->user_id],
            'started_at' => now(),
        ]);
    }
    echo count($cases)." phase dispatch runs\n";

    return;
}

$runs = SyncRun::query()->whereIn('trigger', array_keys($cases))->orderBy('id')->get();

/**
 * The same summary of a push the worker's sync:dispatch-phase prints.
 *
 * @param  array<string, mixed>  $data
 * @return array<string, mixed>
 */
$summary = fn (string $job, array $data): array => match ($job) {
    'playlist.find-replace-rules' => ['job' => $job, 'playlist_id' => $data['playlist_id'], 'user_id' => $data['user_id'], 'rules' => count($data['rules']), 'sort_rules' => count($data['sort_rules']), 'timezone' => $data['timezone'], 'context' => $data['context']],
    'playlist.channel-enable-rules' => ['job' => $job, 'playlist_id' => $data['playlist_id'], 'rules' => count($data['rules']), 'timezone' => $data['timezone'], 'context' => $data['context']],
    'playlist.probe-vod-streams', 'playlist.probe-live-streams' => ['job' => $job, 'options' => $data['options'], 'timezone' => $data['timezone'], 'context' => $data['context']],
    'playlist.media-source-match' => ['job' => $job, 'playlist_id' => $data['playlist_id'], 'timezone' => $data['timezone'], 'context' => $data['context']],
    'playlist.sync-vod-strm', 'playlist.sync-series-strm' => ['job' => $job, 'options' => $data['options'], 'timezone' => $data['timezone'], 'context' => $data['context']],
    'playlist.channel-merge' => ['job' => $job, 'playlist_id' => $data['playlist_id'], 'merges' => $data['merges'], 'timezone' => $data['timezone'], 'context' => $data['context']],
    'playlist.series-merge' => ['job' => $job, 'playlist_id' => $data['playlist_id'], 'merge' => $data['merge'], 'timezone' => $data['timezone'], 'context' => $data['context']],
    'sync.complete-phase' => ['job' => 'complete', 'sync_run_id' => $data['sync_run_id'], 'phase' => $data['phase']],
    // The provider's account is hashed: its URL and credentials stay out of the output
    'playlist.fetch-series-metadata' => ['job' => $job, 'options' => array_diff_key($data['options'] + ['refresh' => false, 'prefer_tmdb' => false], ['xtream' => true]), 'account' => $data['options']['xtream'] === null ? null : hash('sha256', $data['options']['xtream']['server'].'|'.$data['options']['xtream']['username'].'|'.$data['options']['xtream']['password']), 'timezone' => $data['timezone'], 'context' => [...array_diff_key($data['context'], ['started_at' => true]), 'started' => isset($data['context']['started_at'])]],
    'playlist.fetch-vod-metadata' => ['job' => $job, 'playlist_id' => $data['options']['playlist_id'], 'chunks' => array_map('count', $data['options']['chunks']), 'first' => $data['options']['chunks'][0][0] ?? null, 'last' => last(last($data['options']['chunks']) ?: [null]), 'account' => $data['options']['xtream'] === null ? null : hash('sha256', $data['options']['xtream']['server'].'|'.$data['options']['xtream']['username'].'|'.$data['options']['xtream']['password']), 'fallback_urls' => count($data['options']['xtream']['fallback_urls'] ?? []), 'user_agent' => $data['options']['xtream']['user_agent'] ?? null, 'verify_tls' => $data['options']['xtream']['verify_tls'] ?? null, 'retry_limit' => $data['options']['xtream']['retry_limit'] ?? null, 'rate_limited' => $data['options']['rate_limited'], 'throttle' => $data['options']['throttle'], 'batch_concurrency' => $data['options']['batch_concurrency'], 'items' => $data['options']['items'], 'refresh' => $data['options']['refresh'], 'timezone' => $data['timezone'], 'context' => $data['context']],
    // The TMDB key is hashed
    'playlist.fetch-tmdb-ids' => ['job' => $job, 'options' => [...$data['options'], 'tmdb' => ['key' => hash('sha256', $data['options']['tmdb']['api_key']), 'language' => $data['options']['tmdb']['language'], 'rate_limit' => $data['options']['tmdb']['rate_limit']]], 'timezone' => $data['timezone'], 'context' => $data['context']],
    'playlist.dynamic-group-ids' => ['job' => $job, 'playlist_id' => $data['playlist_id'], 'tmdb' => ['key' => hash('sha256', $data['tmdb']['api_key']), 'language' => $data['tmdb']['language'], 'rate_limit' => $data['tmdb']['rate_limit']], 'rules' => $data['rules'], 'context' => $data['context']],
    'playlist.custom-playlist-sync' => ['job' => $job, 'playlist_id' => $data['playlist_id'], 'options' => $data['options'] + ['active_group_ids' => [], 'owns_all_tracked_rows' => false, 'sibling_group_ids' => []], 'context' => $data['context']],
    'custom-playlist.processing' => ['job' => $job, 'options' => $data['options'], 'context' => $data['context']],
    'media-server-refresh' => ['job' => $job, 'integration_id' => $data['integration_id'], 'notify' => $data['notify'], 'delay' => $data['delay']],
    'post-process.run' => ['job' => $job, 'post_process_id' => $data['post_process_id'], 'target' => $data['target'], 'sync_status_id' => $data['sync_status_id']],
    default => ['job' => $job],
};

/** The scrubbers queued since the last call, as lines. */
$printedScrubbers = [];
$queuedScrubbers = function () use (&$printedScrubbers): void {
    foreach (Bus::dispatched(ParityChainedScrubber::class) as $job) {
        if (! isset($printedScrubbers[spl_object_id($job)])) {
            $printedScrubbers[spl_object_id($job)] = true;
            echo json_encode(['job' => 'scrubber', 'channel_scrubber_id' => $job->channelScrubberId]), "\n";
        }
    }
};

/** The dynamic group cache downloads queued since the last call, as lines. */
$printedCacheDownloads = [];
$queuedCacheDownloads = function () use (&$printedCacheDownloads): void {
    foreach (Bus::dispatched(QueueDynamicGroupCacheDownloads::class) as $job) {
        if (! isset($printedCacheDownloads[spl_object_id($job)])) {
            $printedCacheDownloads[spl_object_id($job)] = true;
            echo json_encode(['job' => 'dynamic-cache', 'dynamic_group_id' => $job->dynamicGroupId]), "\n";
        }
    }
};

/** The media server refreshes and Plex DVR syncs queued since the last call, as lines. */
$printedMediaJobs = [];
$queuedMediaJobs = function () use (&$printedMediaJobs): void {
    foreach (Bus::dispatched(RefreshMediaServerLibraryJob::class) as $job) {
        if (! isset($printedMediaJobs[spl_object_id($job)])) {
            $printedMediaJobs[spl_object_id($job)] = true;
            echo json_encode(['job' => 'media-server-refresh', 'integration_id' => $job->integration->id, 'notify' => $job->notify, 'delay' => (int) now()->diffInSeconds($job->delay)]), "\n";
        }
    }
    foreach (Bus::dispatched(SyncPlexDvrJob::class) as $job) {
        if (! isset($printedMediaJobs[spl_object_id($job)])) {
            $printedMediaJobs[spl_object_id($job)] = true;
            echo json_encode(['job' => 'plex-dvr-sync', 'trigger' => $job->trigger]), "\n";
        }
    }
};

/**
 * TMDB answered by the api-tester's parity TMDB (`PARITY_PROVIDER`), as the worker's
 * TMDB_BASE_URL points it there, with the genre lists cached by neither side beforehand.
 */
$tmdbFake = function (): void {
    $provider = getenv('PARITY_PROVIDER');
    Cache::forget('tmdb_genres_movie_de-DE');
    Cache::forget('tmdb_genres_tv_de-DE');
    Http::fake(['api.themoviedb.org/*' => function ($request) use ($provider) {
        $response = Http::get(str_replace('https://api.themoviedb.org', "{$provider}/tmdb", $request->url()));

        return Http::response($response->body(), $response->status(), ['Content-Type' => 'application/json']);
    }]);
};

/** The pushes the mocked worker recorded: [job, data] pairs. */
$pushed = [];
$mockWorker = function () use (&$pushed): void {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('push')->andReturnUsing(function (string $job, array $data, string $queueSuffix = '', int $delaySeconds = 0) use (&$pushed): string {
        // A library refresh the worker holds for its delay prints as the delayed refresh did
        $pushed[] = $job === 'editor.request-job' && $data['job'] === 'held_media_server_library_refresh'
            ? ['media-server-refresh', [...$data['data'], 'delay' => $delaySeconds]]
            : [$job, $data];

        return 'parity';
    });
    app()->instance(RustWorker::class, $worker);
};

if ($mode === 'php') {
    Carbon\Carbon::setTestNow(Carbon\Carbon::parse(getenv('PARITY_NOW')));
    Bus::fake();
    $mockWorker();
    $tmdbFake();

    $handled = [];
    // The jobs the phase queued that the worker now runs itself, run here as their queue would
    $runQueued = function () use (&$handled): void {
        foreach ([ProcessVodChannels::class, ProcessVodChannelsComplete::class, ProcessM3uImportSeries::class, ProcessM3uImportSeriesEpisodes::class, FetchTmdbIds::class, RunCustomPlaylistProcessing::class, SyncDynamicGroups::class, FireStreamFilesSyncedEvent::class] as $class) {
            foreach (Bus::dispatched($class) as $job) {
                if (isset($handled[spl_object_id($job)])) {
                    continue;
                }
                $handled[spl_object_id($job)] = true;
                app()->call([$job, 'handle']);
            }
        }
    };
    foreach ($runs as $run) {
        $pushed = [];
        // SyncDynamicGroups completes its phase directly: as the CompleteSyncPhase the worker queues
        $pipeline = Mockery::mock(SyncPipelineService::class)->makePartial();
        $pipeline->shouldReceive('completePhase')->andReturnUsing(fn (int $runId, SyncRunPhase $phase) => dispatch(new CompleteSyncPhase($runId, $phase)));
        app()->instance(SyncPipelineService::class, str_starts_with($run->trigger, 'dynamic-') ? $pipeline : new SyncPipelineService);
        if (($done = $finished($run->trigger, $run->id, $run->playlist_id)) !== null) {
            $job = Mockery::mock(Job::class);
            $job->shouldReceive('delete');
            app('App\\Jobs\\RustWorker\\'.$done['callback'])->handle($job, $done['data']);
        } elseif (($ids = $dynamicCollected($run->trigger)) !== null) {
            $job = Mockery::mock(Job::class);
            $job->shouldReceive('delete');
            (new DynamicGroupIdsCollected)->handle($job, ['playlist_id' => $run->playlist_id, 'stage' => 'completed', 'result' => ['ids' => $ids], 'context' => ['sync_run_id' => $run->id]]);
        } elseif (($done = $ruleDone($run->trigger)) !== null) {
            $job = Mockery::mock(Job::class);
            $job->shouldReceive('delete');
            (new PlaylistRulesRun)->handle($job, ['playlist_id' => $run->playlist_id, 'kind' => 'custom_playlist_sync', 'result' => ['active_group_ids' => $done['active_group_ids']], 'context' => ['sync_run_id' => $run->id, 'rule' => $done['rule'], 'pending' => $done['pending']]]);
        } elseif (($outcome = $fetched($run->trigger)) !== null) {
            $job = Mockery::mock(Job::class);
            $job->shouldReceive('delete');
            $callback = str_starts_with($run->trigger, 'series-') ? new SeriesMetadataFetched : new VodMetadataFetched;
            $callback->handle($job, ['playlist_id' => $run->playlist_id, 'stage' => $outcome['stage'], 'result' => $outcome['result'], 'context' => [...($outcome['context'] ?? []), 'sync_run_id' => $run->id]]);
        } else {
            app(SyncPipelineService::class)->dispatchPhase($run, SyncRunPhase::from($cases[$run->trigger][0]));
        }
        $runQueued();
        $runQueued();
        $runQueued();
        foreach ($pushed as [$job, $data]) {
            // The same summary the worker's sync:dispatch-phase prints
            echo json_encode($summary($job, $data)), "\n";
        }
        $queuedScrubbers();
        foreach (Bus::dispatched(CompleteSyncPhase::class, fn (CompleteSyncPhase $job): bool => $job->syncRunId === $run->id) as $job) {
            echo json_encode(['job' => 'complete', 'sync_run_id' => $job->syncRunId, 'phase' => $job->phase->value]), "\n";
        }
        $queuedCacheDownloads();
        $queuedMediaJobs();
    }

    return;
}

if ($mode === 'callbacks') {
    // The worker's lines, its editor callbacks run here (on its copy) as the editor's queue
    // would, each replaced by the pushes it made
    Carbon\Carbon::setTestNow(Carbon\Carbon::parse(getenv('PARITY_NOW')));
    Bus::fake();
    $mockWorker();
    $tmdbFake();
    foreach (file($argv[3], FILE_IGNORE_NEW_LINES) as $line) {
        $row = str_starts_with($line, '{') ? json_decode($line, true) : null;
        if (($row['job'] ?? null) !== 'callback') {
            echo $line, "\n";

            continue;
        }
        $pushed = [];
        [$class, $method] = explode('@', $row['callback']);
        $job = Mockery::mock(Job::class);
        $job->shouldReceive('delete');
        app($class)->{$method}($job, $row['data']);
        foreach ($pushed as [$name, $data]) {
            echo json_encode($summary($name, $data)), "\n";
        }
        $queuedScrubbers();
        $queuedCacheDownloads();
        $queuedMediaJobs();
    }

    return;
}

if ($mode === 'options') {
    file_put_contents($argv[3], json_encode($runs->map(fn (SyncRun $run): array => [
        'sync_run_id' => $run->id,
        'phase' => $cases[$run->trigger][0],
        'rule_done' => $ruleDone($run->trigger),
        'dynamic_collected' => $dynamicCollected($run->trigger),
        'finished' => $finished($run->trigger, $run->id, $run->playlist_id),
        'fetched' => $fetched($run->trigger) === null ? null : ['kind' => str_starts_with($run->trigger, 'series-') ? 'series' : 'vod', ...$fetched($run->trigger)],
    ])->all(), JSON_PRETTY_PRINT));
}

if ($mode === 'status') {
    // Each playlist's status and its VOD channels' years, after every case ran
    foreach (Playlist::query()->orderBy('id')->get() as $each) {
        $processing = $each->processing ?? [];
        ksort($processing);
        echo json_encode([
            'playlist' => $each->name,
            'status' => $each->status->value ?? $each->status,
            'errors' => $each->errors,
            'progress' => (float) $each->progress,
            'vod_progress' => (float) $each->vod_progress,
            'series_progress' => (float) $each->series_progress,
            'processing' => $processing,
            'auto_sync' => $each->auto_sync_to_custom_config,
            'years' => md5(Channel::query()->where('playlist_id', $each->id)->where('is_vod', true)->orderBy('id')->pluck('year')->implode(',')),
        ]), "\n";
    }
    // The dynamic groups, their members and their snapshots
    foreach (DB::table('dynamic_groups')->orderBy('playlist_id')->orderBy('type')->orderBy('source')->orderBy('name')->get() as $group) {
        $items = DB::table('dynamic_group_items')->where('dynamic_group_id', $group->id)->orderBy('item_type')->orderBy('item_id')->get(['item_type', 'item_id', 'position'])->map(fn ($item) => [$item->item_type, $item->item_id, $item->position])->all();
        $snapshots = DB::table('dynamic_group_item_snapshots')->join('sync_runs', 'sync_runs.id', '=', 'dynamic_group_item_snapshots.sync_run_id')->where('dynamic_group_id', $group->id)->orderBy('item_type')->orderBy('item_id')->get(['sync_runs.trigger', 'item_type', 'item_id', 'captured_at'])->map(fn ($row) => [$row->trigger, $row->item_type, $row->item_id, $row->captured_at])->all();
        echo json_encode([
            'dynamic_group' => $group->name,
            'type' => $group->type,
            'source' => $group->source,
            'tmdb_params' => $group->tmdb_params,
            'sort_order' => $group->sort_order,
            'enabled' => (bool) $group->enabled,
            'last_synced_at' => $group->last_synced_at,
            'updated_at' => $group->updated_at,
            'items' => $items,
            'snapshots' => $snapshots,
        ]), "\n";
    }
    // The Custom Playlist Sync rules' tags (their stored JSON text) and what they're attached to
    foreach (DB::table('tags')->where('type', 'like', 'parity-auto-%')->orderBy('id')->get() as $tag) {
        echo json_encode([
            'tag' => $tag->id,
            'name' => $tag->name,
            'slug' => $tag->slug,
            'type' => $tag->type,
            'order_column' => $tag->order_column,
            'created_at' => $tag->created_at,
            'updated_at' => $tag->updated_at,
            'custom_playlists' => DB::table('taggables')->where('tag_id', $tag->id)->where('taggable_type', 'custom_playlist')->orderBy('taggable_id')->pluck('taggable_id')->all(),
        ]), "\n";
    }
    // Where genre reclassify left the configured playlist's VOD channels and series, and its
    // VOD groups and categories (the ones it created among them)
    $vodGroups = Channel::query()->where('playlist_id', $playlist->id)->where('is_vod', true)->orderBy('id')->get(['id', 'group', 'group_id', 'updated_at']);
    $groupNames = Group::withTrashed()->whereIn('id', $vodGroups->pluck('group_id')->filter())->pluck('name', 'id');
    echo json_encode(['vod_groups' => $vodGroups->map(fn (Channel $channel) => [$channel->group, $groupNames[$channel->group_id] ?? null, (string) $channel->updated_at])->all()]), "\n";
    $seriesCategories = Series::query()->where('playlist_id', $playlist->id)->orderBy('id')->get(['id', 'category_id', 'updated_at']);
    $categoryNames = DB::table('categories')->whereIn('id', $seriesCategories->pluck('category_id')->filter())->pluck('name', 'id');
    echo json_encode(['series_categories' => $seriesCategories->map(fn (Series $series) => [$categoryNames[$series->category_id] ?? null, (string) $series->updated_at])->all()]), "\n";
    foreach (DB::table('groups')->where('playlist_id', $playlist->id)->where('type', 'vod')->orderBy('name')->orderBy('id')->get() as $group) {
        echo json_encode(['group' => $group->name, 'name_internal' => $group->name_internal, 'type' => $group->type, 'custom' => $group->custom, 'enabled' => $group->enabled, 'user_id' => $group->user_id, 'created_at' => $group->created_at, 'deleted_at' => $group->deleted_at]), "\n";
    }
    foreach (DB::table('categories')->where('playlist_id', $playlist->id)->orderBy('name')->orderBy('id')->get() as $category) {
        echo json_encode(['category' => $category->name, 'name_internal' => $category->name_internal, 'enabled' => $category->enabled, 'user_id' => $category->user_id, 'created_at' => $category->created_at]), "\n";
    }
    foreach (SyncRun::query()->orderBy('id')->get() as $each) {
        echo json_encode(['run' => $each->trigger, 'status' => $each->status, 'current_phase' => $each->current_phase, 'progress_message' => $each->progress_message, 'statuses' => collect($each->phase_statuses)->map(fn ($status) => is_array($status) ? $status['status'] ?? null : $status)->all()]), "\n";
    }
}
