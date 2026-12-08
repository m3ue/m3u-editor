<?php

use App\Filament\Resources\Networks\Pages\EditNetwork;
use App\Filament\Resources\Networks\Pages\ListNetworks;
use App\Jobs\RegenerateNetworkSchedule;
use App\Models\Network;
use App\Models\Playlist;
use App\Models\User;
use Filament\Actions\Testing\TestAction;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Queue;

beforeEach(function () {
    Queue::fake();
    // Runs inline, handing the schedule straight to the Rust worker
    Bus::fake([RegenerateNetworkSchedule::class]);

    $this->user = User::factory()->create([
        'permissions' => ['use_integrations'],
    ]);

    $this->actingAs($this->user);
});

function makeGeneratableNetwork(User $user, array $overrides = []): Network
{
    $playlist = Playlist::factory()->create([
        'user_id' => $user->id,
        'is_network_playlist' => true,
    ]);

    return Network::factory()->create(array_merge([
        'user_id' => $user->id,
        'network_playlist_id' => $playlist->id,
        'schedule_type' => 'sequential',
        'loop_content' => true,
        'auto_regenerate_schedule' => false,
    ], $overrides));
}

it('queues a fresh schedule that restarts the broadcast when the network is broadcasting', function () {
    $network = makeGeneratableNetwork($this->user, [
        'broadcast_enabled' => true,
        'broadcast_started_at' => now(),
        'broadcast_pid' => 12345,
    ]);

    Livewire::test(ListNetworks::class)
        ->callAction(TestAction::make('generateSchedule')->table($network), data: [
            'mode' => 'reset',
        ])
        ->assertNotified('Generating Schedule');

    Bus::assertDispatched(RegenerateNetworkSchedule::class, fn (RegenerateNetworkSchedule $job): bool => $job->networkId === $network->id
        && $job->forceReset && $job->requested && $job->notify && $job->restartBroadcast);
});

it('queues a continued schedule without a broadcast restart even if the network is broadcasting', function () {
    $network = makeGeneratableNetwork($this->user, [
        'broadcast_enabled' => true,
        'broadcast_started_at' => now(),
        'broadcast_pid' => 12345,
    ]);

    Livewire::test(ListNetworks::class)
        ->callAction(TestAction::make('generateSchedule')->table($network), data: [
            'mode' => 'continue',
        ])
        ->assertNotified('Generating Schedule');

    Bus::assertDispatched(RegenerateNetworkSchedule::class, fn (RegenerateNetworkSchedule $job): bool => $job->networkId === $network->id
        && ! $job->forceReset && $job->requested && ! $job->restartBroadcast);
});

it('queues a fresh schedule without a broadcast restart when the network is not broadcasting', function () {
    $network = makeGeneratableNetwork($this->user, [
        'broadcast_enabled' => true,
        'broadcast_started_at' => null,
        'broadcast_pid' => null,
    ]);

    Livewire::test(ListNetworks::class)
        ->callAction(TestAction::make('generateSchedule')->table($network), data: [
            'mode' => 'reset',
        ])
        ->assertNotified('Generating Schedule');

    Bus::assertDispatched(RegenerateNetworkSchedule::class, fn (RegenerateNetworkSchedule $job): bool => $job->forceReset && ! $job->restartBroadcast);
});

it('queues one generation per network from the bulk action', function () {
    $networks = collect([makeGeneratableNetwork($this->user), makeGeneratableNetwork($this->user)]);

    Livewire::test(ListNetworks::class)
        ->callTableBulkAction('generateAllSchedules', $networks)
        ->assertNotified('Generating Schedules');

    Bus::assertDispatchedTimes(RegenerateNetworkSchedule::class, 2);
    Bus::assertDispatched(RegenerateNetworkSchedule::class, fn (RegenerateNetworkSchedule $job): bool => $job->requested && $job->notify && ! $job->forceReset);
});

it('queues the generation from the edit page', function () {
    $network = makeGeneratableNetwork($this->user);

    Livewire::test(EditNetwork::class, ['record' => $network->getRouteKey()])
        ->callAction('generateSchedule')
        ->assertNotified('Generating Schedule');

    Bus::assertDispatched(RegenerateNetworkSchedule::class, fn (RegenerateNetworkSchedule $job): bool => $job->networkId === $network->id && $job->requested && $job->notify);
});
