<?php

/**
 * The network and channel scrubber panel actions (App\Panel\Networks\..., App\Panel\ChannelScrubbers\...),
 * run in-process as the SQLite tests do: the Rust app serves the same contract
 * (rust-worker/src/http/panel/{networks,channel_scrubbers}.rs), held to it by the http parity suite.
 */

use App\Enums\Status;
use App\Jobs\RegenerateNetworkSchedule;
use App\Models\ChannelScrubber;
use App\Models\Network;
use App\Models\Playlist;
use App\Models\User;
use App\Panel\ChannelScrubbers\CancelChannelScrubbers;
use App\Panel\ChannelScrubbers\RunChannelScrubbers;
use App\Panel\Networks\GenerateNetworkSchedules;
use App\Services\RustWorker;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Illuminate\Validation\ValidationException;
use Symfony\Component\HttpKernel\Exception\HttpException;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();
    $this->user = User::factory()->create();
});

it('queues schedule regenerations, restarting a running broadcast only for a fresh schedule', function () {
    $network = Network::factory()->for($this->user)->createQuietly(['broadcast_started_at' => now(), 'broadcast_pid' => 42]);

    expect(GenerateNetworkSchedules::run(['ids' => [$network->id]], $this->user))->toBe(['generating' => [$network->id]]);
    Bus::assertDispatched(RegenerateNetworkSchedule::class, fn (RegenerateNetworkSchedule $job) => $job->networkId === $network->id
        && ! $job->forceReset && $job->requested && $job->notify && ! $job->restartBroadcast);

    GenerateNetworkSchedules::run(['ids' => [$network->id], 'reset' => true], $this->user);
    Bus::assertDispatched(RegenerateNetworkSchedule::class, fn (RegenerateNetworkSchedule $job) => $job->forceReset && $job->restartBroadcast);

    expect(fn () => GenerateNetworkSchedules::run(['ids' => [Network::factory()->createQuietly()->id]], $this->user))
        ->toThrow(HttpException::class, 'This action is unauthorized.')
        ->and(fn () => GenerateNetworkSchedules::run(['ids' => [$network->id], 'reset' => 'x'], $this->user))->toThrow(ValidationException::class);
});

it('runs scrubbers, skipping busy ones unless restarting, and cancels them', function () {
    $playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->createQuietly());
    $scrubber = fn (Status $status) => ChannelScrubber::withoutEvents(fn () => ChannelScrubber::create([
        'name' => 'Scrubber', 'user_id' => $this->user->id, 'playlist_id' => $playlist->id, 'check_method' => 'http',
        'status' => $status, 'progress' => 40, 'processing' => true,
    ]));
    $idle = $scrubber(Status::Completed);
    $busy = $scrubber(Status::Processing);

    expect(RunChannelScrubbers::run(['ids' => [$idle->id, $busy->id]], $this->user))->toBe(['started' => [$idle->id]])
        ->and($idle->refresh()->only(['status', 'progress']))->toEqual(['status' => Status::Processing, 'progress' => 0.0])
        ->and($busy->refresh()->progress)->toEqual(40.0)
        ->and(RunChannelScrubbers::run(['ids' => [$busy->id], 'restart' => true], $this->user))->toBe(['started' => [$busy->id]]);
    expect(collect(app(RustWorker::class)->pushed)->where('job', 'channel-scrubber.run')->pluck('data')->all())
        ->toBe([['channel_scrubber_id' => $idle->id], ['channel_scrubber_id' => $busy->id]]);

    expect(CancelChannelScrubbers::run(['ids' => [$busy->id]], $this->user))->toBe(['cancelled' => [$busy->id]])
        ->and($busy->refresh()->only(['status', 'progress', 'processing']))->toEqual(['status' => Status::Cancelled, 'progress' => 0.0, 'processing' => false]);
});
