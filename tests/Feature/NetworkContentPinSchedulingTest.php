<?php

use App\Jobs\RegenerateNetworkSchedule;
use App\Models\Channel;
use App\Models\Network;
use App\Models\NetworkContent;
use App\Services\RustWorker;
use Illuminate\Support\Facades\Queue;

beforeEach(function () {
    Queue::fake();
});

/**
 * Helper: create a Channel with a known duration.
 */
function makePinChannel(int $durationSeconds = 3600): Channel
{
    return Channel::factory()->create([
        'is_vod' => true,
        'info' => ['duration_secs' => $durationSeconds],
    ]);
}

/**
 * Helper: add a channel to a network as NetworkContent.
 *
 * @param  array<string, mixed>  $attrs
 */
function addPinContent(Network $network, Channel $channel, array $attrs = []): NetworkContent
{
    return NetworkContent::withoutEvents(function () use ($network, $channel, $attrs) {
        return NetworkContent::create(array_merge([
            'network_id' => $network->id,
            'contentable_type' => Channel::class,
            'contentable_id' => $channel->id,
            'sort_order' => 1,
            'weight' => 1,
        ], $attrs));
    });
}

it('regenerates schedule when pin fields are updated', function () {
    Queue::fake();

    $network = Network::factory()->create([
        'schedule_type' => 'sequential',
        'loop_content' => true,
        'auto_regenerate_schedule' => true,
    ]);

    $channel = makePinChannel(3600);
    $nc = NetworkContent::create([
        'network_id' => $network->id,
        'contentable_type' => Channel::class,
        'contentable_id' => $channel->id,
        'sort_order' => 1,
        'weight' => 1,
    ]);

    $schedulePushes = fn (): int => collect(app(RustWorker::class)->pushed)->where('job', 'network.schedule')->count();
    expect($schedulePushes())->toBe(1);
    // Let the content change's regeneration lock lapse
    $this->travel(RegenerateNetworkSchedule::CONTENT_CHANGE_DELAY_SECONDS + 1)->seconds();

    // Updating sort_order should NOT trigger regen (pin fields not changed)
    $nc->update(['sort_order' => 2]);
    expect($schedulePushes())->toBe(1);

    // Updating a pin field SHOULD trigger regen
    $nc->update(['pin_day_of_week' => 'friday', 'pin_time_of_day' => '20:00']);
    expect($schedulePushes())->toBe(2);
});

it('isPinned returns true only when both fields are set', function () {
    $nc = new NetworkContent([
        'pin_day_of_week' => null,
        'pin_time_of_day' => null,
    ]);
    expect($nc->isPinned())->toBeFalse();

    $nc->pin_day_of_week = 'friday';
    expect($nc->isPinned())->toBeFalse();

    $nc->pin_time_of_day = '20:00';
    expect($nc->isPinned())->toBeTrue();
});
