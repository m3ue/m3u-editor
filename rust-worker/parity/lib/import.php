<?php

/**
 * Runs the editor's PHP import of a playlist: ProcessM3uImport::handle(), then each job of the
 * chain it queues, in order (the queue is faked). Prints per-phase timings.
 *
 * Usage: DB_DATABASE=<copy> php import.php <playlist_id> [--stop-before-series] [--stop-before-complete[=<dump>]]
 * --stop-before-complete=<dump> serializes the ProcessM3uImportComplete job to <dump>.
 */

use App\Jobs\ProcessM3uImport;
use App\Jobs\ProcessM3uImportChunk;
use App\Jobs\ProcessM3uImportComplete;
use App\Jobs\ProcessM3uImportSeriesChunk;
use App\Jobs\ProcessM3uVodImportChunk;
use App\Models\Playlist;
use Illuminate\Support\Facades\Bus;

require __DIR__.'/bootstrap.php';

$playlist = Playlist::findOrFail((int) $argv[1]);
$flags = array_slice($argv, 2);
$stopBeforeSeries = in_array('--stop-before-series', $flags, true);
$stopBeforeComplete = false;
$dump = null;
foreach ($flags as $flag) {
    if (str_starts_with($flag, '--stop-before-complete')) {
        $stopBeforeComplete = true;
        $dump = explode('=', $flag, 2)[1] ?? null;
    }
}

Bus::fake();
$playlist->updateQuietly(['processing' => []]);

$timings = [];
$counts = [];
$started = microtime(true);
app()->call([new ProcessM3uImport($playlist, force: true), 'handle']);
$timings['parse + stage (ProcessM3uImport)'] = microtime(true) - $started;

$chain = null;
foreach ([ProcessM3uImportChunk::class, ProcessM3uVodImportChunk::class, ProcessM3uImportSeriesChunk::class, ProcessM3uImportComplete::class] as $class) {
    $chain ??= Bus::dispatched($class)->first(fn ($job) => ! empty($job->chained)) ?? Bus::dispatched($class)->first();
}
$jobs = $chain ? [$chain, ...array_map('unserialize', $chain->chained)] : [];

foreach ($jobs as $job) {
    if ($job instanceof ProcessM3uImportComplete && $stopBeforeComplete) {
        if ($dump !== null) {
            file_put_contents($dump, serialize($job));
        }

        continue;
    }
    if ($stopBeforeSeries && ($job instanceof ProcessM3uImportSeriesChunk || $job instanceof ProcessM3uImportComplete)) {
        continue;
    }
    $name = class_basename($job);
    $jobStarted = microtime(true);
    app()->call([$job, 'handle']);
    $timings[$name] = ($timings[$name] ?? 0) + (microtime(true) - $jobStarted);
    $counts[$name] = ($counts[$name] ?? 0) + 1;
}

foreach ($timings as $phase => $seconds) {
    printf("  %-40s %6.2fs%s\n", $phase, $seconds, isset($counts[$phase]) ? " ({$counts[$phase]} jobs)" : '');
}
printf("  %-40s %6.2fs, channels now %d\n", 'PHP TOTAL', microtime(true) - $started, $playlist->channels()->count());
