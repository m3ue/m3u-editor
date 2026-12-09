<?php

/**
 * The editor's side of the m3u-proxy callbacks the Rust app serves: the AIOStreams
 * re-resolution after the failover chain runs out, and a network broadcast's transition or
 * recovery.
 */

declare(strict_types=1);

use App\Jobs\ResolveAioStreamsChannel;
use App\Jobs\ResolveAioStreamsEpisode;
use App\Jobs\RustWorker\AioStreamsResolutionNeeded;
use App\Jobs\RustWorker\NetworkBroadcastCallbackReceived;
use App\Models\Network;
use App\Models\NetworkProgramme;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;

uses(RefreshDatabase::class);

beforeEach(function (): void {
    Bus::fake();
    Http::preventStrayRequests();
});

function rustWorkerProxyQueueJob(): Job
{
    $queueJob = Mockery::mock(Job::class);
    $queueJob->shouldReceive('delete')->once();

    return $queueJob;
}

it('re-resolves an AIOStreams channel or episode', function (): void {
    (new AioStreamsResolutionNeeded)->handle(rustWorkerProxyQueueJob(), ['type' => 'channel', 'id' => 41]);
    (new AioStreamsResolutionNeeded)->handle(rustWorkerProxyQueueJob(), ['type' => 'episode', 'id' => 42]);

    Bus::assertDispatched(ResolveAioStreamsChannel::class, fn (ResolveAioStreamsChannel $job): bool => $job->channelId === 41);
    Bus::assertDispatched(ResolveAioStreamsEpisode::class, fn (ResolveAioStreamsEpisode $job): bool => $job->episodeId === 42);
});

it('stops retrying a broadcast that failed with a fatal exit code', function (): void {
    Http::fake(['*' => Http::response([], 200)]);
    $network = Network::factory()->create([
        'enabled' => true,
        'broadcast_enabled' => true,
        'broadcast_requested' => true,
        'broadcast_pid' => 5678,
        'broadcast_started_at' => now(),
        'broadcast_fail_count' => 0,
    ]);

    (new NetworkBroadcastCallbackReceived)->handle(rustWorkerProxyQueueJob(), [
        'network_id' => $network->id,
        'event' => 'broadcast_failed',
        'data' => ['exit_code' => 127, 'error' => 'ffmpeg: command not found', 'final_segment_number' => 10],
    ]);

    $network->refresh();
    expect($network->broadcast_requested)->toBeFalse()
        ->and($network->broadcast_last_exit_code)->toBe(127)
        ->and($network->broadcast_segment_sequence)->toBe(10);
});

it('moves a broadcast the proxy already transitioned onto the next programme', function (): void {
    Http::fake(['*' => Http::response([], 200)]);
    $network = Network::factory()->create([
        'enabled' => true,
        'broadcast_enabled' => true,
        'broadcast_requested' => true,
        'broadcast_pid' => 5678,
        'broadcast_started_at' => now(),
    ]);
    $next = NetworkProgramme::factory()->create([
        'network_id' => $network->id,
        'start_time' => now()->subMinute(),
        'end_time' => now()->addHour(),
        'duration_seconds' => 3660,
    ]);

    (new NetworkBroadcastCallbackReceived)->handle(rustWorkerProxyQueueJob(), [
        'network_id' => $network->id,
        'event' => 'programme_ended',
        'data' => ['final_segment_number' => 20, 'auto_transitioned' => true, 'new_pid' => 999],
    ]);

    $network->refresh();
    expect($network->broadcast_pid)->toBe(999)
        ->and($network->broadcast_programme_id)->toBe($next->id)
        ->and($network->broadcast_segment_sequence)->toBe(21)
        ->and($network->broadcast_restart_locked)->toBeFalse();
});
