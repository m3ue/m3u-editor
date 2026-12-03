<?php

/**
 * The opt-in hand-off of the sync pipeline's VOD STRM phases to the Rust worker, and the
 * callback it queues back. The Rust side's files and mappings are checked against the PHP
 * jobs by the recorded parity runs.
 */

use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Jobs\FireStreamFilesSyncedEvent;
use App\Jobs\RustWorker\StrmFilesSynced;
use App\Jobs\SyncSeriesStrmFiles;
use App\Jobs\SyncVodStrmFiles;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use App\Settings\GeneralSettings;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Notification;

beforeEach(function () {
    Bus::fake();
    Notification::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create());
    $this->run = SyncRun::factory()->create([
        'playlist_id' => $this->playlist->id,
        'status' => SyncRunStatus::Running->value,
        'phases' => [SyncRunPhase::VodStrm->value, SyncRunPhase::VodStrmPostProbe->value, SyncRunPhase::SeriesStrm->value, SyncRunPhase::SyncCompleted->value],
        'phase_statuses' => [],
        'context' => ['playlist_id' => $this->playlist->id],
        'finished_at' => null,
    ]);
    $this->callback = function (string $stage, array $result, SyncRunPhase $phase, bool $notify = true, string $kind = 'vod'): void {
        $job = Mockery::mock(QueueJob::class);
        $job->shouldReceive('delete')->once();

        (new StrmFilesSynced)->handle($job, [
            'playlist_id' => $this->playlist->id,
            'kind' => $kind,
            'stage' => $stage,
            'result' => $result,
            'context' => ['sync_run_id' => $this->run->id, 'completion_phase' => $phase->value, 'notify' => $notify],
        ]);
    };
});

it('hands the VOD STRM phase to the Rust worker', function () {
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('syncVodStrmFiles')->once()->withArgs(fn (SyncVodStrmFiles $sync, array $context): bool => $context === [
            'sync_run_id' => $this->run->id,
            'completion_phase' => SyncRunPhase::VodStrmPostProbe->value,
            'notify' => false,
        ]);
    });

    app(SyncPipelineService::class)->dispatchPhase($this->run, SyncRunPhase::VodStrmPostProbe);

    Bus::assertNotDispatched(SyncVodStrmFiles::class);
});

it('sends the settings and proxy URL prefix the Rust worker needs', function () {
    $options = (new SyncVodStrmFiles(playlist: $this->playlist))->rustOptions(app(GeneralSettings::class));

    expect($options['playlist_id'])->toBe($this->playlist->id)
        ->and($options['user_id'])->toBe($this->user->id)
        ->and($options['proxy_url_prefix'])->toEndWith("/movie/{$this->user->name}/{$this->playlist->getInternalAuthPassword()}/")
        ->and($options['legacy_settings'])->toHaveKeys(['enabled', 'path_structure', 'generate_nfo'])
        ->and($options['legacy_settings'])->not->toHaveKey('sync_location');
});

it('keeps the PHP STRM sync when the worker is disabled', function () {
    app(SyncPipelineService::class)->dispatchPhase($this->run, SyncRunPhase::VodStrm);

    Bus::assertDispatched(SyncVodStrmFiles::class);
});

it('finishes the sync with a notification, the post-process event and the phase', function () {
    $pipeline = Mockery::mock(SyncPipelineService::class);
    $pipeline->shouldReceive('completePhase')->once()->with($this->run->id, SyncRunPhase::VodStrm);
    app()->instance(SyncPipelineService::class, $pipeline);

    ($this->callback)('completed', ['total' => 3, 'sync_locations' => 1, 'orphans_removed' => 0], SyncRunPhase::VodStrm);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), 'All VOD STRM files have been synced.'));
    Bus::assertDispatched(FireStreamFilesSyncedEvent::class);
});

it('completes the phase when the Rust sync failed', function () {
    $pipeline = Mockery::mock(SyncPipelineService::class);
    $pipeline->shouldReceive('completePhase')->once()->with($this->run->id, SyncRunPhase::VodStrmPostProbe);
    app()->instance(SyncPipelineService::class, $pipeline);

    ($this->callback)('failed', ['message' => 'permission denied'], SyncRunPhase::VodStrmPostProbe, false);

    Notification::assertNothingSent();
});

it('hands the Series STRM phase to the Rust worker with the series proxy URL prefix', function () {
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('syncSeriesStrmFiles')->once()->withArgs(function (SyncSeriesStrmFiles $sync, array $context): bool {
            $options = $sync->rustOptions(app(GeneralSettings::class));

            return $context === ['sync_run_id' => $this->run->id, 'completion_phase' => SyncRunPhase::SeriesStrm->value, 'notify' => true]
                && str_ends_with((string) $options['proxy_url_prefix'], "/series/{$this->user->name}/{$this->playlist->getInternalAuthPassword()}/")
                && $options['legacy_settings']['tmdb_id_apply_to'] === 'episodes';
        });
    });

    app(SyncPipelineService::class)->dispatchPhase($this->run, SyncRunPhase::SeriesStrm);

    Bus::assertNotDispatched(SyncSeriesStrmFiles::class);
});

it('notifies each series that failed to sync and finishes the series sync', function () {
    $pipeline = Mockery::mock(SyncPipelineService::class);
    $pipeline->shouldReceive('completePhase')->once()->with($this->run->id, SyncRunPhase::SeriesStrm);
    app()->instance(SyncPipelineService::class, $pipeline);

    ($this->callback)('completed', ['total' => 2, 'sync_locations' => 1, 'orphans_removed' => 0, 'errors' => [
        ['series_name' => 'The 100', 'message' => 'STRM Sync: Failed to write file: /x.strm'],
    ]], SyncRunPhase::SeriesStrm, true, 'series');

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), 'Error sync .strm files for series \\"The 100\\"'));
    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), 'All series STRM files have been synced.'));
});
