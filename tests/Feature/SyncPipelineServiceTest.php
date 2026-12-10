<?php

/**
 * The sync runs the editor still creates (startImport) and hands to the Rust worker. Planning
 * a run's phases is the worker's (rust-worker/tests/playlist_import.rs).
 */

use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Event;

uses(RefreshDatabase::class);

beforeEach(function () {
    Bus::fake();
    Event::fake();

    $this->user = User::factory()->create();
    $this->service = app(SyncPipelineService::class);
});

// ── completePhase: chaining ──────────────────────────────────────────────────

it('completePhase hands the completed phase to the Rust worker', function () {
    $playlist = Playlist::factory()->for($this->user)->create();
    $run = $this->service->startImport($playlist);

    $this->service->completePhase($run->id, SyncRunPhase::Import);

    expect(pipelineHandOff('sync.complete-phase'))->toBe(['sync_run_id' => $run->id, 'phase' => 'import']);
    Bus::assertNothingDispatched();
    // The worker marks the phase (see the sync-pipeline parity suite)
    expect($run->fresh()->isPhaseComplete(SyncRunPhase::Import))->toBeFalse();
});

// ── SyncRun model helpers ────────────────────────────────────────────────────

it('getPhaseTimeline returns label and status for each phase', function () {
    $playlist = Playlist::factory()->for($this->user)->create();

    $run = SyncRun::create([
        'playlist_id' => $playlist->id,
        'user_id' => $this->user->id,
        'trigger' => 'test',
        'status' => SyncRunStatus::Running->value,
        'phases' => [SyncRunPhase::VodMetadata->value, SyncRunPhase::SyncCompleted->value],
        'phase_statuses' => [SyncRunPhase::VodMetadata->value => 'completed'],
        'context' => [],
        'started_at' => now(),
    ]);

    $timeline = $run->phase_timeline;

    expect($timeline)->toHaveCount(2)
        ->and($timeline[0]['label'])->toBe('VOD Metadata')
        ->and($timeline[0]['status'])->toBe('completed')
        ->and($timeline[1]['status'])->toBe('pending');
});

// ── Upfront Import phase (modern kickoff flow) ───────────────────────────────

it('startImport creates a SyncRun immediately with only the Import phase', function () {
    $playlist = Playlist::factory()->for($this->user)->create();

    $run = $this->service->startImport($playlist, trigger: 'unit_test');

    expect($run->status)->toBe(SyncRunStatus::Running->value)
        ->and($run->trigger)->toBe('unit_test')
        ->and($run->phases)->toBe([SyncRunPhase::Import->value])
        ->and($run->current_phase)->toBe(SyncRunPhase::Import->value)
        ->and($run->started_at)->not->toBeNull()
        ->and($run->context['playlist_id'])->toBe($playlist->id);
});

// ── startImport: concurrency guard ──────────────────────────────────────────

it('returns a new SyncRun when no run is currently active for the playlist', function () {
    $playlist = Playlist::factory()->for($this->user)->create();

    $run = $this->service->startImport($playlist, 'test');

    expect($run)->toBeInstanceOf(SyncRun::class)
        ->and($run->playlist_id)->toBe($playlist->id)
        ->and($run->status)->toBe(SyncRunStatus::Running->value)
        ->and($run->trigger)->toBe('test');

    $this->assertDatabaseCount('sync_runs', 1);
});

it('returns the existing run and creates no new run when one is already active', function () {
    $playlist = Playlist::factory()->for($this->user)->create();

    $existing = SyncRun::create([
        'playlist_id' => $playlist->id,
        'user_id' => $this->user->id,
        'trigger' => 'scheduled_refresh',
        'status' => SyncRunStatus::Running->value,
        'current_phase' => SyncRunPhase::Import->value,
        'phases' => [SyncRunPhase::Import->value],
        'phase_statuses' => (object) [],
        'context' => ['playlist_id' => $playlist->id],
        'started_at' => now(),
    ]);

    $returned = $this->service->startImport($playlist, 'filament_refresh');

    expect($returned->id)->toBe($existing->id);
    $this->assertDatabaseCount('sync_runs', 1);
});

it('creates a new run when a previous run is completed (not running)', function () {
    $playlist = Playlist::factory()->for($this->user)->create();

    SyncRun::create([
        'playlist_id' => $playlist->id,
        'user_id' => $this->user->id,
        'trigger' => 'scheduled_refresh',
        'status' => SyncRunStatus::Completed->value,
        'phases' => [SyncRunPhase::SyncCompleted->value],
        'phase_statuses' => (object) [],
        'context' => ['playlist_id' => $playlist->id],
        'started_at' => now()->subMinutes(10),
        'finished_at' => now()->subMinutes(5),
    ]);

    $run = $this->service->startImport($playlist, 'scheduled_refresh');

    expect($run->status)->toBe(SyncRunStatus::Running->value);
    $this->assertDatabaseCount('sync_runs', 2);
});

it('creates a new run when a previous run is failed (not running)', function () {
    $playlist = Playlist::factory()->for($this->user)->create();

    SyncRun::create([
        'playlist_id' => $playlist->id,
        'user_id' => $this->user->id,
        'trigger' => 'scheduled_refresh',
        'status' => SyncRunStatus::Failed->value,
        'phases' => [SyncRunPhase::Import->value],
        'phase_statuses' => (object) [],
        'context' => ['playlist_id' => $playlist->id],
        'started_at' => now()->subMinutes(10),
        'finished_at' => now()->subMinutes(5),
    ]);

    $run = $this->service->startImport($playlist, 'scheduled_refresh');

    expect($run->status)->toBe(SyncRunStatus::Running->value);
    $this->assertDatabaseCount('sync_runs', 2);
});

it('does not create a concurrent run for the same playlist when called simultaneously', function () {
    $playlist = Playlist::factory()->for($this->user)->create();

    // Simulate two callers at the same time by calling startImport twice in sequence
    // (the cache lock serialises them and the second should return the existing run).
    $run1 = $this->service->startImport($playlist, 'scheduler');
    $run2 = $this->service->startImport($playlist, 'filament_refresh');

    expect($run2->id)->toBe($run1->id);
    $this->assertDatabaseCount('sync_runs', 1);
});

it('fails a stale Running run (import complete, no heartbeat) and creates a fresh run', function () {
    $playlist = Playlist::factory()->for($this->user)->create();

    $stale = SyncRun::create([
        'playlist_id' => $playlist->id,
        'user_id' => $this->user->id,
        'trigger' => 'scheduled_refresh',
        'status' => SyncRunStatus::Running->value,
        'current_phase' => 'vod_tmdb',
        'phases' => [SyncRunPhase::Import->value, 'vod_tmdb', SyncRunPhase::SyncCompleted->value],
        'phase_statuses' => ['import' => ['status' => 'completed']], // Import marked complete
        'context' => ['playlist_id' => $playlist->id],
        'started_at' => now()->subMinutes(30),
    ]);

    // Neither the run nor the playlist has been touched in 30 minutes — no phase
    // transition, no progress heartbeat. Genuinely dead pipeline.
    $stale->timestamps = false;
    $stale->update(['updated_at' => now()->subMinutes(30)]);
    $playlist->timestamps = false;
    $playlist->update(['updated_at' => now()->subMinutes(30)]);

    $fresh = $this->service->startImport($playlist, 'scheduled_refresh');

    // Stale run must be failed, a new run created
    expect($stale->fresh()->status)->toBe(SyncRunStatus::Failed->value)
        ->and($fresh->id)->not->toBe($stale->id)
        ->and($fresh->status)->toBe(SyncRunStatus::Running->value);

    $this->assertDatabaseCount('sync_runs', 2);
});

it('does not fail an actively running post-Import run when the playlist is still receiving progress heartbeats', function () {
    // Regression for the force-reimport loop: a long VOD/series sync can sit past
    // Import for a long time without the SyncRun row itself changing (no phase
    // transition), but chunked jobs keep touching playlist->updated_at as they go.
    // That must count as "alive", not stale.
    $playlist = Playlist::factory()->for($this->user)->create();

    $active = SyncRun::create([
        'playlist_id' => $playlist->id,
        'user_id' => $this->user->id,
        'trigger' => 'scheduled_refresh',
        'status' => SyncRunStatus::Running->value,
        'current_phase' => 'vod_metadata',
        'phases' => [SyncRunPhase::Import->value, 'vod_metadata', SyncRunPhase::SyncCompleted->value],
        'phase_statuses' => ['import' => ['status' => 'completed']], // Import marked complete
        'context' => ['playlist_id' => $playlist->id],
        'started_at' => now()->subMinutes(30),
    ]);
    $active->timestamps = false;
    $active->update(['updated_at' => now()->subMinutes(30)]);

    // Playlist row was just touched (e.g. a vod_progress write from a chunk job).
    $playlist->timestamps = false;
    $playlist->update(['updated_at' => now()]);

    $returned = $this->service->startImport($playlist, 'scheduled_refresh');

    expect($returned->id)->toBe($active->id)
        ->and($returned->status)->toBe(SyncRunStatus::Running->value);

    $this->assertDatabaseCount('sync_runs', 1);
});

// ── VOD auto-merge backfill ──────────────────────────────────────────────────

it('backfills VOD auto-merge for playlists that auto-merge with the TMDB ID key', function () {
    $tmdbKey = Playlist::factory()->for($this->user)->create([
        'auto_merge_channels_enabled' => true,
        'auto_merge_config' => ['merge_key' => 'tmdb_id', 'force_complete_remerge' => true],
    ]);
    $streamIdKey = Playlist::factory()->for($this->user)->create([
        'auto_merge_channels_enabled' => true,
        'auto_merge_config' => ['merge_key' => 'stream_id'],
    ]);
    $autoMergeOff = Playlist::factory()->for($this->user)->create([
        'auto_merge_channels_enabled' => false,
        'auto_merge_config' => ['merge_key' => 'tmdb_id'],
    ]);
    $alreadyChosen = Playlist::factory()->for($this->user)->create([
        'auto_merge_channels_enabled' => true,
        'auto_merge_config' => ['merge_key' => 'tmdb_id', 'merge_vod' => false],
    ]);

    $migration = require database_path('migrations/2026_11_18_120547_create_series_failovers_table.php');
    (fn () => $this->enableVodAutoMergeForTmdbKeyPlaylists())->call($migration);

    // toEqual, not toBe: Postgres jsonb doesn't keep key order.
    expect($tmdbKey->refresh()->auto_merge_config)->toEqual(['merge_key' => 'tmdb_id', 'force_complete_remerge' => true, 'merge_vod' => true])
        ->and($tmdbKey->auto_merge_channels_enabled)->toBeTrue()
        ->and($streamIdKey->refresh()->auto_merge_config)->not->toHaveKey('merge_vod')
        ->and($autoMergeOff->refresh()->auto_merge_config)->not->toHaveKey('merge_vod')
        ->and($alreadyChosen->refresh()->auto_merge_config['merge_vod'])->toBeFalse();
});

/**
 * The last job the pipeline handed the Rust worker as $job.
 *
 * @return array{options: array<string, mixed>, context: array<string, mixed>}|null
 */
function pipelineHandOff(string $job): ?array
{
    $pushed = array_filter(app(RustWorker::class)->pushed, fn (array $entry): bool => $entry['job'] === $job);

    return $pushed === [] ? null : end($pushed)['data'];
}
