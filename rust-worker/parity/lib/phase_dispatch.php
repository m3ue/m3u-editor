<?php

/**
 * The phase-dispatch suite: SyncPipelineService::dispatchPhase() for the phases the worker
 * dispatches itself (Find & Replace with and without enabled rules, Channel Enable Rules, the
 * VOD and Series probes over customized and default probe settings, Media Source Match), in
 * PHP with its pushes recorded or as the worker's `sync:dispatch-phase`. Each side prints one
 * JSON line per job it would queue.
 *
 * Usage: DB_DATABASE=<copy> php phase_dispatch.php setup <playlist_id>
 *        DB_DATABASE=<copy> php phase_dispatch.php php <playlist_id>
 *        DB_DATABASE=<copy> php phase_dispatch.php options <playlist_id> <out.json>
 */

use App\Enums\SyncRunPhase;
use App\Jobs\CompleteSyncPhase;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;

require __DIR__.'/bootstrap.php';

$mode = $argv[1];
$playlist = Playlist::findOrFail((int) $argv[2]);

/** Each case's phase, and whether it runs on the plain playlist (no rules, default probe settings). */
$cases = [
    'find-replace' => ['find_replace', false],
    'find-replace-none-enabled' => ['find_replace', true],
    'enable-rules' => ['channel_enable_rules', false],
    'vod-probe' => ['vod_probe', false],
    'series-probe' => ['series_probe', false],
    'vod-probe-defaults' => ['vod_probe', true],
    'series-probe-defaults' => ['series_probe', true],
    'media-source-match' => ['media_source_match', false],
];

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
    ])->saveQuietly();
    foreach (['enable_provider_request_delay' => 'true', 'provider_request_delay_ms' => '250', 'provider_max_concurrent_requests' => '4'] as $name => $payload) {
        DB::table('settings')->updateOrInsert(['group' => 'general', 'name' => $name], ['payload' => $payload, 'locked' => false]);
    }

    foreach ($cases as $name => [$phase, $onPlain]) {
        $target = $onPlain ? $plain : $playlist;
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

if ($mode === 'php') {
    Bus::fake();
    $pushed = [];
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('push')->andReturnUsing(function (string $job, array $data) use (&$pushed): string {
        $pushed[] = [$job, $data];

        return 'parity';
    });
    app()->instance(RustWorker::class, $worker);

    foreach ($runs as $run) {
        $pushed = [];
        app(SyncPipelineService::class)->dispatchPhase($run, SyncRunPhase::from($cases[$run->trigger][0]));
        foreach ($pushed as [$job, $data]) {
            // The same summary the worker's sync:dispatch-phase prints
            echo json_encode(match ($job) {
                'playlist.find-replace-rules' => ['job' => $job, 'playlist_id' => $data['playlist_id'], 'user_id' => $data['user_id'], 'rules' => count($data['rules']), 'sort_rules' => count($data['sort_rules']), 'timezone' => $data['timezone'], 'context' => $data['context']],
                'playlist.channel-enable-rules' => ['job' => $job, 'playlist_id' => $data['playlist_id'], 'rules' => count($data['rules']), 'timezone' => $data['timezone'], 'context' => $data['context']],
                'playlist.probe-vod-streams' => ['job' => $job, 'options' => $data['options'], 'timezone' => $data['timezone'], 'context' => $data['context']],
                'playlist.media-source-match' => ['job' => $job, 'playlist_id' => $data['playlist_id'], 'timezone' => $data['timezone'], 'context' => $data['context']],
                default => ['job' => $job],
            }), "\n";
        }
        foreach (Bus::dispatched(CompleteSyncPhase::class, fn (CompleteSyncPhase $job): bool => $job->syncRunId === $run->id) as $job) {
            echo json_encode(['job' => 'complete', 'sync_run_id' => $job->syncRunId, 'phase' => $job->phase->value]), "\n";
        }
    }

    return;
}

if ($mode === 'options') {
    file_put_contents($argv[3], json_encode($runs->map(fn (SyncRun $run): array => [
        'sync_run_id' => $run->id,
        'phase' => $cases[$run->trigger][0],
    ])->all(), JSON_PRETTY_PRINT));
}
