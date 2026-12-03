<?php

use App\Jobs\RegenerateNetworkSchedule;
use App\Models\Channel;
use App\Models\Network;
use App\Services\NetworkBroadcastService;
use Illuminate\Support\Carbon;
use Illuminate\Support\Facades\Bus;

it('enables the network and queues the schedule generation, which restarts the broadcast', function () {
    Bus::fake();
    $network = Network::factory()->create(['broadcast_enabled' => false, 'schedule_type' => 'sequential']);

    // Ensure there are no programmes
    $network->programmes()->delete();

    $this->mock(NetworkBroadcastService::class, fn ($mock) => $mock->shouldNotReceive('restart'));

    $this->artisan('network:broadcast:ensure', ['network' => $network->id])->assertExitCode(0);

    expect($network->refresh()->broadcast_enabled)->toBeTrue();
    Bus::assertDispatched(RegenerateNetworkSchedule::class, fn (RegenerateNetworkSchedule $job): bool => $job->networkId === $network->id
        && $job->requested && $job->restartBroadcast && ! $job->forceReset);
});

it('restarts the broadcast straight away when the network already has a schedule', function () {
    Bus::fake();
    $network = Network::factory()->create(['broadcast_enabled' => false]);
    $network->programmes()->create([
        'title' => 'Test Programme',
        'contentable_type' => Channel::class,
        'contentable_id' => 1,
        'start_time' => Carbon::now()->subMinutes(1),
        'end_time' => Carbon::now()->addMinutes(30),
        'duration_seconds' => 31 * 60,
    ]);

    $this->mock(NetworkBroadcastService::class, function ($mock) {
        $mock->shouldReceive('restart')->once()->andReturnUsing(function ($nw) {
            $nw->update(['broadcast_pid' => 22222, 'broadcast_started_at' => Carbon::now()]);

            return true;
        });
    });

    $this->artisan('network:broadcast:ensure', ['network' => $network->id])->assertExitCode(0);

    expect($network->refresh()->broadcast_pid)->toBe(22222);
    Bus::assertNotDispatched(RegenerateNetworkSchedule::class);
});

it('reports failure instead of false success when schedule generation and broadcast start both fail (issue #1730)', function () {
    $network = Network::factory()->create([
        'broadcast_enabled' => false,
        'schedule_type' => 'manual',
    ]);

    $network->programmes()->delete();

    // A manual schedule has nothing to generate, and restart's startRequested()
    // fails ordinarily (no programme to broadcast) without throwing.
    $this->artisan('network:broadcast:ensure', ['network' => $network->id])
        ->assertExitCode(1);

    $network->refresh();

    expect($network->programmes()->count())->toBe(0);
    expect($network->broadcast_pid)->toBeNull();
    expect($network->broadcast_started_at)->toBeNull();
});
