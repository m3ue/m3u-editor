<?php

use App\Jobs\RegenerateNetworkSchedule;
use App\Models\Channel;
use App\Models\Episode;
use App\Models\Network;
use App\Models\NetworkContent;
use App\Models\NetworkProgramme;
use App\Services\RustWorker;
use Carbon\Carbon;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;

uses(RefreshDatabase::class);

beforeEach(function () {
    Bus::fake();
});

/**
 * The Rust worker schedule generations queued for $network, each after the content-change delay.
 *
 * @return array<int, array<string, mixed>>
 */
function networkContentSchedulePushes(Network $network): array
{
    return array_values(array_filter(
        app(RustWorker::class)->pushed,
        fn (array $pushed): bool => $pushed['job'] === 'network.schedule'
            && $pushed['data']['options']['network_id'] === $network->id
            && $pushed['delay_seconds'] === RegenerateNetworkSchedule::CONTENT_CHANGE_DELAY_SECONDS,
    ));
}

it('dispatches schedule regeneration job when content is added to sequential network', function () {
    $network = Network::factory()->create([
        'schedule_type' => 'sequential',
        'loop_content' => true,
        'auto_regenerate_schedule' => true,
    ]);

    $channel = Channel::factory()->create();

    NetworkContent::create([
        'network_id' => $network->id,
        'contentable_type' => Channel::class,
        'contentable_id' => $channel->id,
        'sort_order' => 1,
        'weight' => 1,
    ]);

    expect(networkContentSchedulePushes($network))->toHaveCount(1);
});

it('dispatches schedule regeneration job when content is added to shuffle network', function () {
    $network = Network::factory()->create([
        'schedule_type' => 'shuffle',
        'loop_content' => true,
        'auto_regenerate_schedule' => true,
    ]);

    $channel = Channel::factory()->create();

    NetworkContent::create([
        'network_id' => $network->id,
        'contentable_type' => Channel::class,
        'contentable_id' => $channel->id,
        'sort_order' => 1,
        'weight' => 1,
    ]);

    expect(networkContentSchedulePushes($network))->toHaveCount(1);
});

it('does not dispatch regeneration job for manual schedule networks', function () {
    Carbon::setTestNow('2026-03-15 10:00:00');

    $network = Network::factory()->create([
        'schedule_type' => 'manual',
        'loop_content' => true,
        'auto_regenerate_schedule' => true,
    ]);

    $channel = Channel::factory()->create();

    NetworkProgramme::create([
        'network_id' => $network->id,
        'title' => 'Manual Programme',
        'start_time' => Carbon::now(),
        'end_time' => Carbon::now()->addHour(),
        'duration_seconds' => 3600,
        'contentable_type' => Channel::class,
        'contentable_id' => $channel->id,
    ]);

    NetworkContent::create([
        'network_id' => $network->id,
        'contentable_type' => Channel::class,
        'contentable_id' => $channel->id,
        'sort_order' => 1,
        'weight' => 1,
    ]);

    expect(networkContentSchedulePushes($network))->toBeEmpty();
    expect($network->fresh()->programmes()->count())->toBe(1);
});

it('does not dispatch regeneration job when auto_regenerate_schedule is disabled', function () {
    $network = Network::factory()->create([
        'schedule_type' => 'sequential',
        'loop_content' => true,
        'auto_regenerate_schedule' => false,
    ]);

    $channel = Channel::factory()->create();

    NetworkContent::create([
        'network_id' => $network->id,
        'contentable_type' => Channel::class,
        'contentable_id' => $channel->id,
        'sort_order' => 1,
        'weight' => 1,
    ]);

    expect(networkContentSchedulePushes($network))->toBeEmpty();
});

it('queues one regeneration per network when multiple items are added in bulk', function () {
    $network = Network::factory()->create([
        'schedule_type' => 'sequential',
        'loop_content' => true,
        'auto_regenerate_schedule' => true,
    ]);

    $channels = Channel::factory()->count(5)->create();

    foreach ($channels as $index => $channel) {
        NetworkContent::create([
            'network_id' => $network->id,
            'contentable_type' => Channel::class,
            'contentable_id' => $channel->id,
            'sort_order' => $index + 1,
            'weight' => 1,
        ]);
    }

    // Five inserts collapse into one delayed regeneration.
    expect(networkContentSchedulePushes($network))->toHaveCount(1);
});

it('dispatches regeneration job when episodes are added', function () {
    $network = Network::factory()->create([
        'schedule_type' => 'sequential',
        'loop_content' => true,
        'auto_regenerate_schedule' => true,
    ]);

    $episode = Episode::factory()->create();

    NetworkContent::create([
        'network_id' => $network->id,
        'contentable_type' => Episode::class,
        'contentable_id' => $episode->id,
        'sort_order' => 1,
        'weight' => 1,
    ]);

    expect(networkContentSchedulePushes($network))->toHaveCount(1);
});

it('dispatches regeneration job when chain_id is updated', function () {
    $network = Network::factory()->create([
        'schedule_type' => 'shuffle',
        'loop_content' => true,
        'auto_regenerate_schedule' => true,
    ]);

    $channelA = Channel::factory()->create();
    $channelB = Channel::factory()->create();

    $ncA = NetworkContent::withoutEvents(fn () => NetworkContent::create([
        'network_id' => $network->id,
        'contentable_type' => Channel::class,
        'contentable_id' => $channelA->id,
        'sort_order' => 1,
        'weight' => 1,
    ]));

    $ncB = NetworkContent::withoutEvents(fn () => NetworkContent::create([
        'network_id' => $network->id,
        'contentable_type' => Channel::class,
        'contentable_id' => $channelB->id,
        'sort_order' => 2,
        'weight' => 1,
    ]));

    Bus::fake();

    $ncB->update(['chain_id' => $ncA->id]);

    expect(networkContentSchedulePushes($network))->toHaveCount(1);
});

it('does not dispatch regeneration job when sort_order alone is updated', function () {
    $network = Network::factory()->create([
        'schedule_type' => 'sequential',
        'loop_content' => true,
        'auto_regenerate_schedule' => true,
    ]);

    $channel = Channel::factory()->create();

    $nc = NetworkContent::withoutEvents(fn () => NetworkContent::create([
        'network_id' => $network->id,
        'contentable_type' => Channel::class,
        'contentable_id' => $channel->id,
        'sort_order' => 1,
        'weight' => 1,
    ]));

    Bus::fake();

    $nc->update(['sort_order' => 5]);

    expect(networkContentSchedulePushes($network))->toBeEmpty();
});

it('dispatches regeneration job for mixed content types', function () {
    $network = Network::factory()->create([
        'schedule_type' => 'sequential',
        'loop_content' => true,
        'auto_regenerate_schedule' => true,
    ]);

    $channel = Channel::factory()->create();
    $episode = Episode::factory()->create();

    NetworkContent::create([
        'network_id' => $network->id,
        'contentable_type' => Channel::class,
        'contentable_id' => $channel->id,
        'sort_order' => 1,
        'weight' => 1,
    ]);

    NetworkContent::create([
        'network_id' => $network->id,
        'contentable_type' => Episode::class,
        'contentable_id' => $episode->id,
        'sort_order' => 2,
        'weight' => 1,
    ]);

    expect(networkContentSchedulePushes($network))->toHaveCount(1);
});
