<?php

/**
 * Find & Replace jobs (and their resets) queued from the editor's tables hand their work to the
 * Rust worker when it's enabled; its FindReplaceRun callback sends the PHP job's notification and
 * resumes the job's chain.
 */

use App\Jobs\ChannelFindAndReplace;
use App\Jobs\EpgChannelFindAndReplaceReset;
use App\Jobs\GroupFindAndReplace;
use App\Jobs\GroupFindAndReplaceReset;
use App\Jobs\RustWorker\FindReplaceRun;
use App\Jobs\SeriesFindAndReplace;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Notification;

beforeEach(function () {
    Bus::fake();
    Notification::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create());
    $this->queued = function (object $job): object {
        $job->setJob(Mockery::mock(QueueJob::class));

        return $job;
    };
    $this->worker = function () {
        $mock = Mockery::mock(RustWorker::class)->makePartial();
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        app()->instance(RustWorker::class, $mock);

        return $mock;
    };
    $this->callbackJob = function (): QueueJob {
        $job = Mockery::mock(QueueJob::class);
        $job->shouldReceive('delete')->once();

        return $job;
    };
});

it('hands a queued channel find & replace to the Rust worker with its resolved filters', function () {
    ($this->worker)()->shouldReceive('findReplace')->once()->withArgs(fn (string $job, array $options, int $userId, bool $notify, ?string $chain): bool => $job === ChannelFindAndReplace::class
        && $options['target'] === 'channels'
        && $options['column'] === 'title'
        && $options['scope'] === ['ids' => null, 'user_id' => $this->user->id, 'playlist_id' => $this->playlist->id, 'is_vod' => true]
        && $userId === $this->user->id
        && $notify
        && $chain === null);

    ($this->queued)(new ChannelFindAndReplace(
        user_id: $this->user->id,
        use_regex: false,
        column: 'title',
        find_replace: 'HD',
        replace_with: '',
        playlist_id: $this->playlist->id,
        is_vod: true,
    ))->handle();
});

it('sends no playlist filter for all playlists, and the selection for a bulk action', function () {
    $worker = ($this->worker)();
    $worker->shouldReceive('findReplace')->once()->withArgs(fn (string $job, array $options): bool => $options['scope']['playlist_id'] === null && $options['scope']['ids'] === null);
    $worker->shouldReceive('findReplace')->once()->withArgs(fn (string $job, array $options): bool => $job === SeriesFindAndReplace::class
        && $options['scope']['ids'] === [4, 5]);

    ($this->queued)(new ChannelFindAndReplace(user_id: $this->user->id, use_regex: true, column: 'name', find_replace: 'x', replace_with: '', all_playlists: true, playlist_id: $this->playlist->id))->handle();
    ($this->queued)(new SeriesFindAndReplace(user_id: $this->user->id, use_regex: true, column: 'name', find_replace: 'x', replace_with: '', series_ids: [4, 5]))->handle();
});

it('sends a group collection as its keys, and resets with the job\'s filters', function () {
    $groups = Group::factory()->count(2)->create(['user_id' => $this->user->id, 'playlist_id' => $this->playlist->id]);
    $worker = ($this->worker)();
    $worker->shouldReceive('findReplace')->once()->withArgs(fn (string $job, array $options, int $userId, bool $notify): bool => $job === GroupFindAndReplace::class
        && $options['scope']['ids'] === $groups->modelKeys()
        && ! $notify);
    $worker->shouldReceive('findReplace')->once()->withArgs(fn (string $job, array $options): bool => $job === GroupFindAndReplaceReset::class
        && $options['reset'] === true
        && $options['scope'] === ['ids' => null, 'user_id' => $this->user->id, 'playlist_id' => $this->playlist->id, 'group_type' => 'vod']);

    ($this->queued)(new GroupFindAndReplace(user_id: $this->user->id, use_regex: true, find_replace: 'x', replace_with: '', groups: $groups, silent: true))->handle();
    ($this->queued)(new GroupFindAndReplaceReset(user_id: $this->user->id, playlist_id: $this->playlist->id, group_type: 'vod'))->handle();
});

it('hands an inline run to the Rust worker too', function () {
    ($this->worker)()->shouldReceive('findReplace')->once()->withArgs(fn (string $job): bool => $job === EpgChannelFindAndReplaceReset::class)->andReturn('id');

    (new EpgChannelFindAndReplaceReset(user_id: $this->user->id, column: 'name'))->handle();
});

it('sends the job\'s notification and resumes its chain when the Rust run finished', function () {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('resumeChain')->once()->with('chain-state');
    app()->instance(RustWorker::class, $worker);

    (new FindReplaceRun)->handle(($this->callbackJob)(), [
        'result' => ['updated' => 12, 'completed_in' => 0.5],
        'context' => ['job' => GroupFindAndReplace::class, 'user_id' => $this->user->id, 'notify' => true, 'chain' => 'chain-state'],
    ]);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => $notification->data['body']
        === 'Group find & replace has completed successfully. Operation completed in 0.5 seconds and updated 12 groups.');
});

it('sends nothing for a silent run, and runs the chain\'s catch callbacks when it failed', function () {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('resumeChain')->once()->with(null);
    $worker->shouldReceive('failChain')->once()->withArgs(fn (?string $chain, Throwable $e): bool => $chain === 'chain-state' && str_contains($e->getMessage(), 'Compilation failed'));
    app()->instance(RustWorker::class, $worker);

    (new FindReplaceRun)->handle(($this->callbackJob)(), [
        'result' => ['updated' => 3, 'completed_in' => 0.1],
        'context' => ['job' => ChannelFindAndReplace::class, 'user_id' => $this->user->id, 'notify' => false, 'chain' => null],
    ]);
    (new FindReplaceRun)->failed(($this->callbackJob)(), [
        'result' => ['message' => 'preg_match(): Compilation failed'],
        'context' => ['job' => ChannelFindAndReplace::class, 'user_id' => $this->user->id, 'notify' => true, 'chain' => 'chain-state'],
    ]);

    Notification::assertNothingSent();
});
