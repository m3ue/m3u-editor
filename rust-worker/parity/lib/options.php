<?php

/**
 * What the parity suites read from the editor for a Rust run.
 *
 * Usage: DB_DATABASE=<copy> php options.php <kind> <args...>
 *   complete <job.ser> <out>            the run of a dumped ProcessM3uImportComplete, for the
 *                                       worker's playlist:import-complete
 *   timezone                            the app timezone, for the worker's TZ
 */

use Illuminate\Support\Carbon;

require __DIR__.'/bootstrap.php';

$kind = $argv[1];

if ($kind === 'timezone') {
    echo date_default_timezone_get(), "\n";

    return;
}

if ($kind === 'complete') {
    // The job class is gone: its properties are read from the incomplete object
    $job = (array) unserialize(file_get_contents($argv[2]), ['allowed_classes' => [Carbon::class]]);
    /** @var Carbon $start */
    $start = $job['start'];
    file_put_contents($argv[3], json_encode([
        'playlist_id' => $job['playlistId'],
        'batch_no' => $job['batchNo'],
        'started_at' => (float) $start->format('U.u'),
        // Older dumps predate some properties: the class's defaults filled them in
        'is_new' => $job['isNew'] ?? false,
        'max_hit' => $job['maxHit'] ?? false,
        'running_live_import' => $job['runningLiveImport'] ?? true,
        'running_vod_import' => $job['runningVodImport'] ?? true,
        'running_series_import' => $job['runningSeriesImport'] ?? false,
        'previous_series_batch_no' => $job['previousSeriesBatchNo'] ?? null,
    ], JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES));

    return;
}

fwrite(STDERR, "Unknown kind {$kind}\n");
exit(1);
