<?php

/**
 * The opt-in hand-off of the sync pipeline's Find & Replace and Channel Enable/Disable Rules
 * phases to the Rust worker, and the handlers the worker queues back. The Rust side's rules
 * are checked against the PHP jobs by the recorded-sync parity runs.
 */

use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Jobs\CompleteSyncPhase;
use App\Jobs\RunPlaylistChannelEnableDisableRules;
use App\Jobs\RunPlaylistFindReplaceRules;
use App\Jobs\RunPlaylistSortAlpha;
use App\Jobs\RustWorker\PlaylistRulesFailed;
use App\Jobs\RustWorker\PlaylistRulesRun;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Notification;

beforeEach(function () {
    Bus::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create([
        'find_replace_rules' => [['enabled' => true, 'target' => 'channels', 'column' => 'title', 'find_replace' => 'HD', 'replace_with' => '']],
        'sort_alpha_config' => [['enabled' => true, 'target' => 'live_groups', 'column' => 'title', 'sort' => 'ASC']],
        'channel_enable_rules' => [['enabled' => true, 'pattern' => 'NO EVENT', 'action' => 'disable']],
    ]));
    $this->run = SyncRun::factory()->create([
        'playlist_id' => $this->playlist->id,
        'status' => SyncRunStatus::Running->value,
        'phases' => [SyncRunPhase::FindReplace->value, SyncRunPhase::ChannelEnableRules->value, SyncRunPhase::SyncCompleted->value],
        'phase_statuses' => [],
        'context' => ['playlist_id' => $this->playlist->id],
        'finished_at' => null,
    ]);
    $this->queueJob = function (): QueueJob {
        $job = Mockery::mock(QueueJob::class);
        $job->shouldReceive('delete')->once();

        return $job;
    };
});

it('hands the Find & Replace phase to the Rust worker', function () {
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('runFindReplaceRules')->once()->withArgs(
            fn (Playlist $playlist, array $context): bool => $playlist->is($this->playlist)
                && $context === ['sync_run_id' => $this->run->id, 'sort_alpha' => true]
        );
    });

    app(SyncPipelineService::class)->dispatchPhase($this->run, SyncRunPhase::FindReplace);

    Bus::assertNotDispatched(RunPlaylistFindReplaceRules::class);
    Bus::assertNotDispatched(CompleteSyncPhase::class);
});

it('hands the Channel Enable/Disable Rules phase to the Rust worker', function () {
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('runChannelEnableRules')->once()->withArgs(
            fn (Playlist $playlist, array $context): bool => $context === ['sync_run_id' => $this->run->id]
        );
    });

    app(SyncPipelineService::class)->dispatchPhase($this->run, SyncRunPhase::ChannelEnableRules);

    Bus::assertNotDispatched(RunPlaylistChannelEnableDisableRules::class);
});

it('keeps the PHP jobs when the worker is disabled', function () {
    app(SyncPipelineService::class)->dispatchPhase($this->run, SyncRunPhase::FindReplace);

    Bus::assertChained([RunPlaylistFindReplaceRules::class, RunPlaylistSortAlpha::class, CompleteSyncPhase::class]);
});

it('summarizes the find & replace rules and continues with sorting', function () {
    Notification::fake();

    (new PlaylistRulesRun)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'kind' => 'find_replace',
        'result' => ['live_channels' => 2, 'vod_channels' => 0, 'series' => 1, 'live_groups' => 0, 'vod_groups' => 0, 'categories' => 0, 'completed_in' => 0.4],
        'context' => ['sync_run_id' => $this->run->id, 'sort_alpha' => true],
    ]);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), '2 live channel rules and 1 series rule'));
    Bus::assertChained([RunPlaylistSortAlpha::class, CompleteSyncPhase::class]);
});

it('completes the Find & Replace phase straight away without sort rules', function () {
    Notification::fake();

    (new PlaylistRulesRun)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'kind' => 'find_replace',
        'result' => ['live_channels' => 1, 'vod_channels' => 0, 'series' => 0, 'live_groups' => 0, 'vod_groups' => 0, 'categories' => 0, 'completed_in' => 0.1],
        'context' => ['sync_run_id' => $this->run->id, 'sort_alpha' => false],
    ]);

    Bus::assertDispatched(CompleteSyncPhase::class, fn (CompleteSyncPhase $job): bool => $job->phase === SyncRunPhase::FindReplace);
});

it('reports the enable/disable rules and completes their phase', function () {
    Notification::fake();

    (new PlaylistRulesRun)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'kind' => 'channel_enable',
        'result' => ['ran' => true, 'enabled' => 3, 'disabled' => 2, 'invalid_rules' => ['Broken'], 'completed_in' => 0.2],
        'context' => ['sync_run_id' => $this->run->id],
    ]);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), 'Enabled 3 and disabled 2 channels')
        && str_contains(json_encode($notification->data), 'Skipped invalid rules: Broken.'));
    Bus::assertDispatched(CompleteSyncPhase::class, fn (CompleteSyncPhase $job): bool => $job->phase === SyncRunPhase::ChannelEnableRules);
});

it('fails the run when the rules fail', function () {
    (new PlaylistRulesFailed)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'kind' => 'find_replace',
        'result' => ['message' => 'preg_match(): Compilation failed'],
        'context' => ['sync_run_id' => $this->run->id],
    ]);

    expect($this->run->fresh()->status)->toBe(SyncRunStatus::Failed->value);
});
