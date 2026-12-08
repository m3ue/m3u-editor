<?php

/**
 * Jobs queued outside the sync pipeline hand their work to the Rust worker from handle(), taking
 * the rest of their chain with them; the worker's callbacks resume the chain, or run its catch
 * callbacks when the run failed.
 */

use App\Jobs\MergeChannels;
use App\Jobs\MergeEpisodes;
use App\Jobs\RunPlaylistChannelEnableDisableRules;
use App\Jobs\RunPlaylistFindReplaceRules;
use App\Jobs\RunPlaylistSortAlpha;
use App\Jobs\RustWorker\PanelJobRequested;
use App\Jobs\RustWorker\PlaylistRulesFailed;
use App\Jobs\RustWorker\PlaylistRulesRun;
use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Cache;
use Laravel\SerializableClosure\SerializableClosure;

beforeEach(function () {
    Bus::fake();
    config(['cache.default' => 'array']);

    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create([
        'find_replace_rules' => [['enabled' => true, 'target' => 'channels', 'column' => 'title', 'find_replace' => 'HD', 'replace_with' => '']],
        'sort_alpha_config' => [['enabled' => true, 'target' => 'live_groups', 'column' => 'title', 'sort' => 'ASC']],
        'channel_enable_rules' => [['enabled' => true, 'pattern' => 'NO EVENT', 'action' => 'disable']],
    ]));
    $this->queued = function (object $job): object {
        $job->setJob(Mockery::mock(QueueJob::class));

        return $job;
    };
    $this->enabledWorker = fn () => tap(Mockery::mock(RustWorker::class)->makePartial(), function ($mock) {
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        app()->instance(RustWorker::class, $mock);
    });
});

it('takes the rest of a chain and resumes it as the queue worker would', function () {
    $worker = new RustWorker;
    $job = new RunPlaylistFindReplaceRules($this->playlist);
    $job->chain([new RunPlaylistSortAlpha($this->playlist), new RunPlaylistChannelEnableDisableRules($this->playlist)]);
    $job->onQueue('import');
    $job->chainQueue = 'import';

    $chain = $worker->takeChain($job);

    expect($chain)->toBeString()
        ->and($job->chained)->toBe([])
        ->and($worker->takeChain(new RunPlaylistSortAlpha($this->playlist)))->toBeNull();

    $worker->resumeChain($chain);

    Bus::assertDispatched(RunPlaylistSortAlpha::class, fn (RunPlaylistSortAlpha $next): bool => $next->queue === 'import'
        && count($next->chained) === 1
        && unserialize($next->chained[0]) instanceof RunPlaylistChannelEnableDisableRules);
});

it('runs a taken chain\'s catch callbacks when the Rust run failed', function () {
    $worker = new RustWorker;
    $job = new RunPlaylistSortAlpha($this->playlist);
    $job->chainCatchCallbacks = [new SerializableClosure(function (Throwable $e): void {
        Cache::put('chain-failed', $e->getMessage());
    })];

    $worker->failChain($worker->takeChain($job), new Exception('preg_match(): Compilation failed'));

    expect(Cache::get('chain-failed'))->toBe('preg_match(): Compilation failed');
});

it('hands a queued rules job to the Rust worker with its chain', function (string $class, string $method, array $flags) {
    $worker = ($this->enabledWorker)();
    $worker->shouldReceive($method)->once()->withArgs(function (Playlist $playlist, array $context, ...$rest) use ($flags): bool {
        return $playlist->is($this->playlist)
            && $context['sync_run_id'] === null
            && is_string($context['chain'])
            && $rest === $flags;
    });

    $job = ($this->queued)(new $class($this->playlist));
    $job->chain([new RunPlaylistChannelEnableDisableRules($this->playlist)]);
    $job->handle();

    expect($job->chained)->toBe([]);
})->with([
    'find & replace' => [RunPlaylistFindReplaceRules::class, 'runFindReplaceRules', [true, false]],
    'sort' => [RunPlaylistSortAlpha::class, 'runFindReplaceRules', [false, true]],
    'enable rules' => [RunPlaylistChannelEnableDisableRules::class, 'runChannelEnableRules', []],
]);

it('hands queued channel and series merges to the Rust worker', function () {
    $worker = ($this->enabledWorker)();
    $worker->shouldReceive('mergeChannels')->once()->withArgs(fn (Playlist $playlist, array $merges, array $context): bool => $playlist->is($this->playlist)
        && count($merges) === 1
        && $context === ['sync_run_id' => null, 'user_id' => $this->user->id, 'chain' => null]);
    $worker->shouldReceive('mergeSeries')->once()->withArgs(fn (Playlist $playlist, MergeEpisodes $merge, array $context): bool => $playlist->is($this->playlist)
        && $context === ['sync_run_id' => null, 'user_id' => $this->user->id, 'chain' => null]);

    ($this->queued)(new MergeChannels(user: $this->user, playlists: collect(), playlistId: $this->playlist->id))->handle();
    ($this->queued)(new MergeEpisodes(user: $this->user, playlists: collect(), playlistId: $this->playlist->id))->handle();
});

it('resumes the chain when a run queued outside the pipeline finished', function () {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('resumeChain')->once()->with('chain-state');
    app()->instance(RustWorker::class, $worker);
    $queueJob = Mockery::mock(QueueJob::class);
    $queueJob->shouldReceive('delete')->once();

    (new PlaylistRulesRun)->handle($queueJob, [
        'playlist_id' => $this->playlist->id,
        'kind' => 'channel_merge',
        'result' => ['merges' => [['processed' => 0, 'deactivated' => 0, 'enabled_changed' => false]]],
        'context' => ['sync_run_id' => null, 'user_id' => $this->user->id, 'chain' => 'chain-state'],
    ]);
});

it('runs the chain\'s catch callbacks when a run queued outside the pipeline failed', function () {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('failChain')->once()->withArgs(fn (?string $chain, Throwable $e): bool => $chain === 'chain-state' && $e->getMessage() === 'boom');
    app()->instance(RustWorker::class, $worker);
    $queueJob = Mockery::mock(QueueJob::class);
    $queueJob->shouldReceive('delete')->once();

    (new PlaylistRulesFailed)->handle($queueJob, [
        'playlist_id' => $this->playlist->id,
        'kind' => 'find_replace',
        'result' => ['message' => 'boom'],
        'context' => ['sync_run_id' => null, 'chain' => 'chain-state'],
    ]);
});

it('resumes the chain the worker hands back once its run finished', function () {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('resumeChain')->once()->with('chain-state');
    app()->instance(RustWorker::class, $worker);
    $queueJob = Mockery::mock(QueueJob::class);
    $queueJob->shouldReceive('delete')->once();

    (new PanelJobRequested)->handle($queueJob, ['job' => 'resume_chain', 'data' => ['chain' => 'chain-state']]);
});

it('chains a TMDB lookup\'s post-completion jobs the worker hands back', function () {
    $queueJob = Mockery::mock(QueueJob::class);
    $queueJob->shouldReceive('delete')->once();

    (new PanelJobRequested)->handle($queueJob, ['job' => 'dispatch_chain', 'data' => [
        'jobs' => base64_encode(serialize([new RunPlaylistSortAlpha($this->playlist), new RunPlaylistChannelEnableDisableRules($this->playlist)])),
    ]]);

    Bus::assertChained([RunPlaylistSortAlpha::class, RunPlaylistChannelEnableDisableRules::class]);
});
