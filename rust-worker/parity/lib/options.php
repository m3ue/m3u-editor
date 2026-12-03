<?php

/**
 * Writes the options the editor would send the Rust worker for a job.
 *
 * Usage: DB_DATABASE=<copy> php options.php <kind> <args...>
 *   xtream <playlist_id> <out>          playlist.import-xtream
 *   m3u <playlist_id> <out>             playlist.import-m3u
 *   complete <job.ser> <out>            playlist.import-complete (a dumped ProcessM3uImportComplete)
 *   vod-metadata <playlist_id> <out>    playlist.fetch-vod-metadata (sequential chunks)
 *   series-metadata <playlist_id> <out> <overwrite:0|1> <pipeline:0|1>
 *   timezone                            the app timezone, for the worker's TZ
 */

use App\Jobs\ProcessM3uImport;
use App\Jobs\ProcessM3uImportComplete;
use App\Jobs\ProcessM3uImportSeriesEpisodes;
use App\Jobs\ProcessVodChannels;
use App\Models\Playlist;
use App\Services\RustWorker;
use App\Services\XtreamService;
use App\Settings\GeneralSettings;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Str;

require __DIR__.'/bootstrap.php';

$kind = $argv[1];
$write = fn (string $out, array $options) => file_put_contents($out, json_encode($options, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES));

if ($kind === 'timezone') {
    echo date_default_timezone_get(), "\n";

    return;
}

if ($kind === 'complete') {
    /** @var ProcessM3uImportComplete $job */
    $job = unserialize(file_get_contents($argv[2]));
    $playlist = Playlist::findOrFail($job->playlistId);
    $write($argv[3], [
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
    ]);

    return;
}

$playlist = Playlist::findOrFail((int) $argv[2]);
$out = $argv[3];

if ($kind === 'xtream') {
    $job = new ProcessM3uImport($playlist, force: true);
    $options = (new ReflectionMethod($job, 'xtreamImportOptions'))
        ->invoke($job, $playlist, $playlist->xtream_config['url'], Str::orderedUuid()->toString());
    $write($out, $options);
} elseif ($kind === 'm3u') {
    $job = new ProcessM3uImport($playlist, force: true);
    $options = (new ReflectionMethod($job, 'm3uImportOptions'))->invoke($job, $playlist, Str::orderedUuid()->toString());
    foreach (['canMergeEnabled' => 'can_merge_enabled', 'epgMapEnabled' => 'epg_map_enabled', 'probeEnabled' => 'probe_enabled'] as $property => $key) {
        $options['chunk_options'][$key] = $job->{$property};
    }
    $write($out, $options);
} elseif ($kind === 'vod-metadata') {
    Bus::fake();
    (new ProcessVodChannels(playlist: $playlist))->handle(app(XtreamService::class));
    $jobs = Bus::dispatchedBatches()[0]?->jobs?->all() ?? [];
    $xtream = app(XtreamService::class)->init(playlist: $playlist, retryLimit: 5);
    $write($out, [
        'playlist_id' => $playlist->id,
        'chunks' => array_map(fn ($job) => $job->channelIds, $jobs),
        'xtream' => $xtream?->rustConnection(),
        'rate_limited' => $xtream?->isRateLimited() ?? false,
        'throttle' => RustWorker::providerThrottle(),
        'batch_concurrency' => 1,
    ]);
} elseif ($kind === 'series-metadata') {
    $overwrite = (bool) ($argv[4] ?? false);
    $pipeline = (bool) ($argv[5] ?? true);
    $xtream = app(XtreamService::class)->init(playlist: $playlist, retryLimit: 5);
    $write($out, [
        'playlist_id' => $playlist->id,
        'user_id' => $playlist->user_id,
        'total' => ProcessM3uImportSeriesEpisodes::eligibleSeriesQuery($playlist->user_id, $playlist->id, $overwrite)->count(),
        'xtream' => $xtream?->rustConnection(),
        'rate_limited' => $xtream?->isRateLimited() ?? false,
        'preserve_series_metadata' => ! $overwrite && (bool) $playlist->preserve_series_metadata,
        'overwrite_existing' => $overwrite,
        'abort_on_failure' => $pipeline,
        'throttle' => RustWorker::providerThrottle(),
    ]);
} else {
    fwrite(STDERR, "Unknown kind {$kind}\n");
    exit(1);
}
