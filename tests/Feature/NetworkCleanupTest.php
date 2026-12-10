<?php

use App\Models\Channel;
use App\Models\Network;
use App\Models\NetworkContent;
use App\Models\NetworkProgramme;
use App\Services\NetworkEpgService;
use App\Services\RustWorker;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Queue;
use Tests\Support\RecordingRustWorker;

use function Pest\Laravel\mock;

beforeEach(function () {
    Queue::fake();

    // Mock proxy HTTP calls - proxy handles HLS file management now
    Http::fake([
        '*/broadcast/*/status' => Http::response(['status' => 'stopped'], 404),
        '*/broadcast/*/stop' => Http::response(['status' => 'stopped', 'final_segment_number' => 0], 200),
        '*/broadcast/*' => Http::response([], 200), // DELETE cleanup
    ]);
});

/**
 * The broadcast controls handed to the Rust worker so far.
 *
 * @return list<array<string, mixed>>
 */
function networkCleanupBroadcastControls(): array
{
    $worker = app(RustWorker::class);
    assert($worker instanceof RecordingRustWorker);

    return $worker->pushedData('network.broadcast');
}

it('asks the worker to stop the broadcast by uuid when a network is deleted', function () {
    $network = Network::factory()->activeBroadcast()->create();

    $network->delete();

    $this->assertDatabaseMissing('networks', ['id' => $network->id]);
    expect(networkCleanupBroadcastControls())->toBe([[
        'network_id' => $network->id,
        'action' => 'stop_deleted',
        'uuid' => $network->uuid,
        'notify' => false,
    ]]);
});

it('deleted network endpoints return 404', function () {
    Http::fake([
        '*/broadcast/*/live.m3u8' => Http::response('Not found', 404),
        '*/broadcast/*/status' => Http::response(['status' => 'stopped'], 404),
        '*/broadcast/*/stop' => Http::response(['status' => 'stopped'], 200),
        '*/broadcast/*' => Http::response([], 200),
    ]);

    $network = Network::factory()->activeBroadcast()->create();
    $uuid = $network->uuid;

    $network->delete();

    // Playlist and stream endpoints should now return 404
    $playlistResponse = $this->get(route('network.hls.playlist', ['network' => $uuid]));
    $streamResponse = $this->get(url("/network/{$uuid}/stream.ts"));

    $playlistResponse->assertNotFound();
    $streamResponse->assertNotFound();
});

it('stops broadcast and clears schedule when last content is removed', function () {
    $network = Network::factory()->activeBroadcast()->create();
    $network->update(['auto_regenerate_schedule' => false]);
    $channel = Channel::factory()->create();

    // Add content to the network
    $networkContent = NetworkContent::create([
        'network_id' => $network->id,
        'contentable_type' => get_class($channel),
        'contentable_id' => $channel->id,
        'sort_order' => 1,
    ]);

    // Create some programmes
    NetworkProgramme::create([
        'network_id' => $network->id,
        'title' => 'Test Programme',
        'start_time' => now(),
        'end_time' => now()->addHour(),
        'duration_seconds' => 3600,
        'contentable_type' => get_class($channel),
        'contentable_id' => $channel->id,
    ]);

    expect($network->programmes()->count())->toBe(1);

    mock(NetworkEpgService::class)
        ->shouldReceive('generateEpg')
        ->once()
        ->withArgs(fn ($arg) => $arg->id === $network->id);

    // Delete the content
    $networkContent->delete();

    // Verify cleanup happened
    $network->refresh();
    expect($network->programmes()->count())->toBe(0);
    expect($network->schedule_generated_at)->toBeNull();
    expect(networkCleanupBroadcastControls())->toHaveCount(1)
        ->and(networkCleanupBroadcastControls()[0]['action'])->toBe('stop');
});
