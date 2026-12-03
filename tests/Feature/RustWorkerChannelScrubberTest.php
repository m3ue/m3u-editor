<?php

/**
 * A queued Channel Scrubber run hands its chunk checks to the Rust worker when it's enabled; the
 * worker's ChannelsScrubbed callback finishes the run as the chunk batch would.
 */

use App\Enums\Status;
use App\Jobs\ProcessChannelScrubber;
use App\Jobs\ProcessChannelScrubberChunk;
use App\Jobs\ProcessChannelScrubberComplete;
use App\Jobs\RustWorker\ChannelsScrubbed;
use App\Models\Channel;
use App\Models\ChannelScrubber;
use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Notification;

beforeEach(function () {
    Bus::fake();
    Notification::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->createQuietly());
    $this->scrubber = ChannelScrubber::withoutEvents(fn () => ChannelScrubber::create([
        'name' => 'Scrubber',
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'check_method' => 'http',
        'probe_timeout' => 4,
        'enable_live' => true,
    ]));
    $this->callbackJob = function (): QueueJob {
        $job = Mockery::mock(QueueJob::class);
        $job->shouldReceive('delete')->once();

        return $job;
    };
});

it('hands a queued scrubber run\'s checks to the Rust worker', function () {
    $channels = Channel::factory()->count(2)->for($this->user)->for($this->playlist)->create(['enabled' => true, 'is_vod' => false]);
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $worker->shouldReceive('push')->once()->withArgs(fn (string $job, array $data): bool => $job === 'channel-scrubber.scan'
        && $data['options']['scrubber_id'] === $this->scrubber->id
        && $data['options']['batch_no'] === $this->scrubber->fresh()->uuid
        && $data['options']['channel_ids'] === $channels->modelKeys()
        && $data['options']['total_channels'] === 2
        && $data['options']['probe_timeout'] === 4
        && $data['options']['enable_live'] === true
        && $data['context']['log_id'] === $data['options']['log_id'])
        ->andReturn('id');
    app()->instance(RustWorker::class, $worker);

    $job = new ProcessChannelScrubber($this->scrubber->id);
    $job->setJob(Mockery::mock(QueueJob::class));
    $job->handle();

    Bus::assertNotDispatched(ProcessChannelScrubberChunk::class);
    Bus::assertNotDispatched(ProcessChannelScrubberComplete::class);
});

it('queues the completion once the Rust run finished', function () {
    (new ChannelsScrubbed)->handle(($this->callbackJob)(), [
        'result' => ['dead' => 1, 'disabled' => 1, 'live' => 3, 'enabled_changed' => false],
        'context' => ['scrubber_id' => $this->scrubber->id, 'log_id' => 7, 'batch_no' => 'batch', 'start' => '2026-12-03T08:00:00.250000+00:00'],
    ]);

    Bus::assertDispatched(ProcessChannelScrubberComplete::class, fn (ProcessChannelScrubberComplete $complete): bool => $complete->scrubberId === $this->scrubber->id
        && $complete->logId === 7
        && $complete->batchNo === 'batch'
        && $complete->start->getTimestampMs() === 1796284800250);
});

it('fails the scrubber when the Rust run failed', function () {
    (new ChannelsScrubbed)->failed(($this->callbackJob)(), [
        'result' => ['message' => 'connection refused'],
        'context' => ['scrubber_id' => $this->scrubber->id, 'log_id' => 7, 'batch_no' => 'batch', 'start' => '2026-12-03T08:00:00+00:00'],
    ]);

    expect($this->scrubber->fresh())
        ->status->toBe(Status::Failed)
        ->errors->toBe('Error running scrubber "Scrubber": connection refused')
        ->processing->toBeFalse();
});
