<?php

/**
 * The probes suite: stream probes, case after case on the same database (each case sees what the
 * cases before it measured), with the parity ffprobe (rust-worker/parity/bin/ffprobe) answering
 * from each URL's id: ProbeChannelStreams for live channels and the VOD channel and series
 * episode probes, as the options the editor hands the Rust worker. PHP's side is the recorded
 * golden since the probes moved to the worker (`PARITY_MODE=check` only).
 *
 * Usage: DB_DATABASE=<copy> php probes.php setup <playlist_id>
 *        DB_DATABASE=<copy> php probes.php cases
 *        DB_DATABASE=<copy> php probes.php options <playlist_id> <case> <options.json>   (prints the worker command)
 *
 * Dates a case depends on (failures to retry or not) are set when the case runs, relative to
 * the clock, so recorded goldens don't go stale.
 */

use App\Enums\SeriesProbeScope;
use App\Jobs\ProbeChannelStreams;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Services\RustWorker;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;

require __DIR__.'/bootstrap.php';

Bus::fake();
$mode = $argv[1];

// [kind, settings, prep]
$cases = [
    // Live: the enabled, probe-enabled channels; then named channels (probe opt-out bypassed);
    // then the rest, disabled included, unprobed only
    'live-playlist' => ['live', [], null],
    'live-selected' => ['live', [], null],
    'live-unprobed' => ['live', [], null],
    // VOD: incremental with a 7-day retry window over fresh, old and recent failures and
    // measured titles; then everything again after some measured titles start failing; then a
    // failure threshold that trips early
    'vod-incremental' => ['vod', ['auto_probe_vod_streams_retry_failed_days' => 7], 'vod-dates'],
    'vod-reprobe' => ['vod', ['auto_probe_vod_streams_only_unprobed' => false], 'vod-failing'],
    'vod-breaker' => ['vod', ['auto_probe_vod_streams_failure_threshold' => 5], 'vod-breaker'],
    // The VOD probe actions: named movies (opted out, disabled, measured and AIOStreams ones
    // among them) probed whatever their state
    'vod-named' => ['named', ['auto_probe_vod_streams_failure_threshold' => 0], null],
    // Series: one episode per series (specials never the sample), then per season once the
    // scope narrows, then new episodes of measured seasons, then every episode
    'series-per-series' => ['series', ['auto_probe_series_scope' => SeriesProbeScope::Series->value], null],
    'series-per-season' => ['series', ['auto_probe_series_scope' => SeriesProbeScope::Season->value], null],
    'series-new-episodes' => ['series', ['auto_probe_series_scope' => SeriesProbeScope::Season->value], 'series-new'],
    'series-all' => ['series', ['auto_probe_series_scope' => SeriesProbeScope::All->value], null],
    // The episode probe actions: named episodes (an AIOStreams one among them)
    'series-named' => ['named', [], null],
];

if ($mode === 'cases') {
    echo implode(' ', array_keys($cases)), "\n";

    return;
}

$playlist = Playlist::findOrFail((int) $argv[2]);
$id = $playlist->id;
$episodeUrl = fn (int $number): string => "http://parity.test/series/parity/base/{$number}.mkv";

if ($mode === 'setup') {
    // 120 live channels and 150 movies: a quarter disabled, every seventh opted out of probing
    foreach ([[false, 120], [true, 150]] as [$isVod, $keep]) {
        $keepIds = DB::table('channels')->where('playlist_id', $id)->where('is_vod', $isVod)->orderBy('id')->limit($keep)->pluck('id');
        DB::table('channels')->where('playlist_id', $id)->where('is_vod', $isVod)->whereNotIn('id', $keepIds)->delete();
    }
    DB::statement("update channels set enabled = id % 4 <> 0, probe_enabled = id % 7 <> 0, stream_stats = null, stream_stats_probed_at = null where playlist_id = {$id}");

    // AIOStreams-managed content is never probed, even when named: one live channel (among
    // the selected ones), a movie and an episode
    $integration = MediaServerIntegration::withoutEvents(fn () => MediaServerIntegration::create([
        'name' => 'Parity AIOStreams', 'type' => 'aiostreams', 'user_id' => $playlist->user_id, 'enabled' => true,
        'host' => '127.0.0.1', 'port' => 9, 'ssl' => false, 'api_key' => 'parity',
    ]))->id;
    $aioLive = DB::table('channels')->where('playlist_id', $id)->where('is_vod', false)->where('probe_enabled', false)->orderBy('id')->value('id');
    DB::table('channels')->where('id', $aioLive)->update(['aio_integration_id' => $integration]);
    DB::table('channels')->where('id', DB::table('channels')->where('playlist_id', $id)->where('is_vod', true)->where('enabled', true)->where('probe_enabled', true)->orderByDesc('id')->value('id'))->update(['aio_integration_id' => $integration]);

    // Twelve series with episodes: Season 0 specials (first in a series' order), two seasons,
    // a series with only specials
    $number = 900000;
    foreach (DB::table('series')->where('playlist_id', $id)->orderBy('id')->limit(12)->pluck('id') as $index => $seriesId) {
        $seasons = match (true) {
            $index === 11 => [0 => 2],
            $index % 3 === 0 => [0 => 2, 1 => 4, 2 => 3],
            default => [1 => 4, 2 => 3],
        };
        foreach ($seasons as $seasonNumber => $count) {
            $seasonId = DB::table('seasons')->insertGetId(['name' => "Season {$seasonNumber}", 'season_number' => $seasonNumber, 'import_batch_no' => 'parity', 'user_id' => $playlist->user_id, 'playlist_id' => $id, 'series_id' => $seriesId]);
            for ($episode = 1; $episode <= $count; $episode++) {
                $number += 3;
                DB::table('episodes')->insert([
                    'title' => "S{$seasonNumber}E{$episode}", 'import_batch_no' => 'parity', 'user_id' => $playlist->user_id, 'playlist_id' => $id,
                    'series_id' => $seriesId, 'season_id' => $seasonId, 'season' => $seasonNumber, 'episode_num' => $episode,
                    'url' => $episodeUrl($number), 'enabled' => $episode !== 3, 'probe_enabled' => true,
                ]);
            }
        }
    }
    $aioEpisode = DB::table('episodes')->where('playlist_id', $id)->where('season', 1)->where('episode_num', 2)->orderBy('id')->value('id');
    DB::table('episodes')->where('id', $aioEpisode)->update(['aio_item_id' => 'parity-item']);

    return;
}

[$kind, $settings, $prep] = $cases[$argv[3]];
$playlist->forceFill($settings)->saveQuietly();

// What happened between the runs
match ($prep) {
    'vod-dates' => (function () use ($id): void {
        $vod = DB::table('channels')->where('playlist_id', $id)->where('is_vod', true)->orderBy('id')->pluck('id')->all();
        foreach (array_slice($vod, 0, 60) as $index => $channelId) {
            DB::table('channels')->where('id', $channelId)->update(match ($index % 3) {
                // A failure a month ago (retried), a failure yesterday (not yet), a measurement
                0 => ['stream_stats' => null, 'stream_stats_probed_at' => now()->subDays(30)],
                1 => ['stream_stats' => null, 'stream_stats_probed_at' => now()->subDay()],
                default => ['stream_stats' => json_encode([['stream' => ['codec_type' => 'video', 'codec_name' => 'earlier']]]), 'stream_stats_probed_at' => now()->subDays(3)],
            });
        }
    })(),
    // Some measured titles now answer with a failure (ids ending in 0)
    'vod-failing' => DB::statement("update channels set url = 'http://parity.test/movie/parity/base/' || (3000 + id) * 10 || '.mkv' where playlist_id = {$id} and is_vod and stream_stats is not null and id % 3 = 0"),
    // The next titles fail first, so the threshold trips before the rest are probed
    'vod-breaker' => (function () use ($id): void {
        DB::table('channels')->where('playlist_id', $id)->where('is_vod', true)->update(['stream_stats' => null, 'stream_stats_probed_at' => null]);
        $first = DB::table('channels')->where('playlist_id', $id)->where('is_vod', true)->where('enabled', true)->where('probe_enabled', true)->orderBy('id')->limit(8)->pluck('id');
        DB::table('channels')->whereIn('id', $first)->update(['url' => DB::raw("'http://parity.test/movie/parity/base/' || (2000 + id) * 10 || '.mkv'")]);
    })(),
    // New episodes in seasons that already have a measured episode
    'series-new' => (function () use ($id, $playlist, $episodeUrl): void {
        foreach (DB::table('seasons')->where('playlist_id', $id)->where('season_number', 1)->orderBy('id')->limit(4)->get(['id', 'series_id']) as $index => $season) {
            DB::table('episodes')->insert([
                'title' => 'S1E9', 'import_batch_no' => 'parity', 'user_id' => $playlist->user_id, 'playlist_id' => $id,
                'series_id' => $season->series_id, 'season_id' => $season->id, 'season' => 1, 'episode_num' => 9,
                'url' => $episodeUrl(950000 + $index), 'enabled' => true, 'probe_enabled' => true,
            ]);
        }
    })(),
    default => null,
};

// The items a probe action names
$named = match ($argv[3]) {
    'vod-named' => ['channels' => DB::table('channels')->where('playlist_id', $id)->where('is_vod', true)->where(fn ($q) => $q->where('probe_enabled', false)->orWhere('enabled', false)->orWhereNotNull('aio_integration_id')->orWhereRaw('id % 11 = 0'))->orderBy('id')->pluck('id')->all(), 'episodes' => []],
    'series-named' => ['channels' => [], 'episodes' => DB::table('episodes')->where('playlist_id', $id)->whereRaw('id % 3 = 1 or aio_item_id is not null')->orderBy('id')->pluck('id')->all()],
    default => null,
};
if ($mode === 'php') {
    // PHP's probes moved to the worker: its side is the recorded golden
    fwrite(STDERR, "The probes suite's PHP side was removed: run it with PARITY_MODE=check.\n");
    exit(1);
}

if ($named !== null) {
    // What RustWorker::probeItems() sends
    file_put_contents($argv[4], json_encode([
        'playlist_id' => 0, 'is_series_probe' => $named['channels'] === [] && $named['episodes'] !== [],
        'channel_ids' => $named['channels'], 'episode_ids' => $named['episodes'], 'only_unprobed' => false,
        'include_disabled' => true, 'probe_timeout' => 15, 'batch_concurrency' => 12, 'throttle' => RustWorker::providerThrottle(),
    ], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));
    echo "playlist:probe-vod\n";

    return;
}

if ($kind !== 'live') {
    // What the removed ProbeStreams handed the worker for a playlist's VOD or series probe
    $playlist->refresh();
    file_put_contents($argv[4], json_encode([
        'playlist_id' => $playlist->id,
        'is_series_probe' => $kind === 'series',
        'only_unprobed' => (bool) ($playlist->auto_probe_vod_streams_only_unprobed ?? true),
        'include_disabled' => (bool) ($playlist->auto_probe_vod_streams_include_disabled ?? false),
        'retry_failed_after_days' => max(0, (int) ($playlist->auto_probe_vod_streams_retry_failed_days ?? 7)),
        'failure_threshold' => (int) ($playlist->auto_probe_vod_streams_failure_threshold ?? 0),
        'series_group_column' => ($playlist->auto_probe_series_scope ?? SeriesProbeScope::All)->groupColumn(),
        'probe_timeout' => (int) ($playlist->probe_timeout ?? 15),
        'use_batching' => (bool) ($playlist->probe_use_batching ?? false),
        'batch_concurrency' => (int) config('horizon.defaults.m3u-editor-queue.maxProcesses', 12),
        'throttle' => RustWorker::providerThrottle(),
    ], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));
    echo "playlist:probe-vod\n";

    return;
}

$job = match ($argv[3]) {
    'live-playlist' => new ProbeChannelStreams(playlistId: $id, onlyUnprobed: false, includeDisabled: false),
    'live-selected' => new ProbeChannelStreams(channelIds: DB::table('channels')->where('playlist_id', $id)->where('is_vod', false)->where('probe_enabled', false)->orderBy('id')->limit(6)->pluck('id')->all()),
    default => new ProbeChannelStreams(playlistId: $id, onlyUnprobed: true, includeDisabled: true),
};

$worker = Mockery::mock(RustWorker::class)->makePartial();
$worker->shouldReceive('isEnabled')->andReturnTrue();
$worker->shouldReceive('push')->andReturnUsing(function (string $name, array $data) use ($argv): string {
    file_put_contents($argv[4], json_encode($data['options'], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));
    echo "playlist:probe-live\n";

    return 'parity';
});
app()->instance(RustWorker::class, $worker);
$job->handle();
