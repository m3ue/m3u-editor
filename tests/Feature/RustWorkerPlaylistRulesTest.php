<?php

/**
 * The opt-in hand-off of the sync pipeline's Find & Replace and Channel Enable/Disable Rules
 * phases to the Rust worker, and the handlers the worker queues back. The Rust side's rules
 * are checked against the PHP jobs by the recorded-sync parity runs.
 */

use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Jobs\RustWorker\PlaylistRulesFailed;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;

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
        'phases' => [SyncRunPhase::FindReplace->value, SyncRunPhase::ChannelEnableRules->value, SyncRunPhase::ChannelMerge->value, SyncRunPhase::SyncCompleted->value],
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

it('fails the run when the rules fail', function () {
    (new PlaylistRulesFailed)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'kind' => 'find_replace',
        'result' => ['message' => 'preg_match(): Compilation failed'],
        'context' => ['sync_run_id' => $this->run->id],
    ]);

    expect($this->run->fresh()->status)->toBe(SyncRunStatus::Failed->value);
});
