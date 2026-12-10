<?php

use App\Filament\Resources\Networks\Pages\ListNetworks;
use App\Models\Network;
use App\Models\User;
use App\Services\RustWorker;
use Livewire\Livewire;
use Tests\Support\RecordingRustWorker;

beforeEach(function () {
    $this->user = User::factory()->create([
        'permissions' => ['use_integrations'],
    ]);

    $this->actingAs($this->user);
});

/**
 * Each broadcast control handed to the Rust worker so far, as [network id, action].
 *
 * @return list<array{0: int, 1: string}>
 */
function networkBulkBroadcastControls(): array
{
    $worker = app(RustWorker::class);
    assert($worker instanceof RecordingRustWorker);

    return array_map(fn (array $data): array => [$data['network_id'], $data['action']], $worker->pushedData('network.broadcast'));
}

it('shows start and stop broadcast bulk actions on networks list', function () {
    Livewire::test(ListNetworks::class)
        ->assertTableBulkActionExists('startBroadcastSelected')
        ->assertTableBulkActionExists('stopBroadcastSelected');
});

it('starts broadcast for selected networks via bulk action', function () {
    $networks = Network::factory()
        ->count(2)
        ->create([
            'user_id' => $this->user->id,
            'broadcast_enabled' => true,
            'broadcast_requested' => false,
        ]);

    Livewire::test(ListNetworks::class)
        ->callTableBulkAction('startBroadcastSelected', $networks);

    expect($networks[0]->fresh()->broadcast_requested)->toBeTrue();
    expect($networks[1]->fresh()->broadcast_requested)->toBeTrue();
    expect(networkBulkBroadcastControls())->toBe([
        [$networks[0]->id, 'start_now'],
        [$networks[1]->id, 'start_now'],
    ]);
});

it('stops broadcast for selected networks via bulk action', function () {
    $networks = Network::factory()
        ->count(2)
        ->activeBroadcast()
        ->create([
            'user_id' => $this->user->id,
            'broadcast_enabled' => true,
        ]);

    Livewire::test(ListNetworks::class)
        ->callTableBulkAction('stopBroadcastSelected', $networks);

    expect(networkBulkBroadcastControls())->toBe([
        [$networks[0]->id, 'stop'],
        [$networks[1]->id, 'stop'],
    ]);
});
