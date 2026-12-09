<?php

/**
 * Runs the editor's side of a Rust import completion on the Rust copy, as
 * App\Jobs\RustWorker\PlaylistImportCompleted does (queue faked): the playlist's status and
 * notifications, the provider EPG, auto-sync pruning and the pipeline hand-off, or the
 * invalidated sync's cancellation.
 *
 * Usage: DB_DATABASE=<copy> php completed.php <job.ser> <worker_output>
 */

use App\Jobs\ProcessM3uImportComplete;
use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use App\Settings\GeneralSettings;
use Illuminate\Support\Facades\Bus;

require __DIR__.'/bootstrap.php';

Bus::fake();
// The hand-off's sync run is the worker's sync.start-run job, which the pipeline suites cover:
// stubbed so it isn't pushed onto the parity Redis queue
app(RustWorker::class)->shouldReceive('startSyncRun')->andReturn('parity');
/** @var ProcessM3uImportComplete $completion */
$completion = unserialize(file_get_contents($argv[1]));
$result = null;
foreach (file($argv[2]) as $line) {
    $decoded = json_decode($line, true);
    if (is_array($decoded) && isset($decoded['outcome'])) {
        $result = $decoded;
    }
}
if ($result === null) {
    fwrite(STDERR, "No completion outcome in the worker output\n");
    exit(1);
}

$playlist = Playlist::findOrFail($completion->playlistId);
$user = User::findOrFail($playlist->user_id);
if ($result['outcome'] === 'canceled') {
    $completion->markCanceled($user, $playlist, $result['message'], $result['reason']);

    return;
}
$completion->createProviderEpg($user, $playlist);
$completion->markCompleted($playlist, (float) $result['completed_in']);
if (($result['removed_category_ids'] ?? []) !== []) {
    $playlist->fresh()?->pruneAutoSyncGroupIds($result['removed_category_ids'], 'series_categories');
}
$completion->handOffToPipeline($playlist, app(GeneralSettings::class));
