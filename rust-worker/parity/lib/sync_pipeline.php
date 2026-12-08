<?php

/**
 * The sync-pipeline suite: SyncPipelineService::completePhase() over seeded sync runs (its
 * guards, the next phase it moves to, the runs it finishes and fails), in PHP or as the
 * worker's `sync:complete-phase`. Neither side dispatches here: PHP's jobs are faked, and the
 * worker only checks each next phase's playlist. The phases dispatched next are ones whose
 * PHP dispatch is a queued job.
 *
 * Usage: DB_DATABASE=<copy> php sync_pipeline.php setup <playlist_id>
 *        DB_DATABASE=<copy> php sync_pipeline.php php <playlist_id>
 *        DB_DATABASE=<copy> php sync_pipeline.php options <playlist_id> <out.json>
 */

use App\Enums\SyncRunPhase;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Event;

require __DIR__.'/bootstrap.php';

$mode = $argv[1];
$playlist = Playlist::findOrFail((int) $argv[2]);

/** The runs by case name, with the phases each case completes in order. */
$cases = [
    'import-then-metadata' => [['import', 'vod_metadata', 'series_metadata', 'sync_completed'], [], 'running', null, ['import', 'vod_metadata']],
    'last-phase-finishes' => [['import', 'find_replace', 'sync_completed'], ['import' => 'completed'], 'running', null, ['find_replace']],
    'no-closing-phase' => [['import', 'vod_metadata'], ['import' => ['status' => 'completed', 'at' => '2026-01-01T00:00:00+00:00']], 'running', null, ['vod_metadata']],
    'skipped-counts-as-done' => [['import', 'vod_metadata', 'series_metadata', 'sync_completed'], ['vod_metadata' => 'skipped'], 'running', null, ['import']],
    'duplicate' => [['import', 'vod_metadata', 'sync_completed'], ['import' => 'completed'], 'running', null, ['import']],
    'not-in-plan' => [['import', 'vod_metadata', 'sync_completed'], [], 'running', null, ['live_probe']],
    'not-running' => [['import', 'vod_metadata', 'sync_completed'], [], 'completed', null, ['import']],
    'cancelled' => [['import', 'vod_metadata', 'sync_completed'], [], 'cancelled', null, ['import']],
    'list-statuses' => [['import', 'series_metadata', 'sync_completed'], 'list', 'running', null, ['import']],
    'playlist-gone' => [['import', 'vod_metadata', 'sync_completed'], [], 'running', 999999, ['import']],
    'playlist-gone-at-finish' => [['import', 'sync_completed'], [], 'running', 999999, ['import']],
];

if ($mode === 'setup') {
    foreach ($cases as $name => [$phases, $statuses, $status, $contextPlaylist]) {
        $run = SyncRun::create([
            'playlist_id' => $playlist->id,
            'user_id' => $playlist->user_id,
            'trigger' => $name,
            'status' => $status,
            'current_phase' => $phases[0],
            'phases' => $phases,
            'phase_statuses' => $statuses === 'list' ? [] : (object) $statuses,
            'context' => ['playlist_id' => $contextPlaylist ?? $playlist->id, 'user_id' => $playlist->user_id],
            'started_at' => now()->subMinutes(5),
        ]);
        // A JSON list, as an empty PHP array encodes
        if ($statuses === 'list') {
            DB::table('sync_runs')->where('id', $run->id)->update(['phase_statuses' => '[]']);
        }
    }
    echo count($cases)." sync runs\n";

    return;
}

$completions = [];
foreach ($cases as $name => [, , , , $completed]) {
    $runId = SyncRun::where('trigger', $name)->value('id');
    foreach ($completed as $phase) {
        $completions[] = ['sync_run_id' => $runId, 'phase' => $phase];
    }
}

if ($mode === 'php') {
    Bus::fake();
    Event::fake();
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('push')->andReturn('parity');
    app()->instance(RustWorker::class, $worker);

    foreach ($completions as ['sync_run_id' => $runId, 'phase' => $phase]) {
        app(SyncPipelineService::class)->completePhase($runId, SyncRunPhase::from($phase));
    }
    echo 'completed '.count($completions)." phases\n";

    return;
}

if ($mode === 'options') {
    file_put_contents($argv[3], json_encode($completions, JSON_PRETTY_PRINT));
}
