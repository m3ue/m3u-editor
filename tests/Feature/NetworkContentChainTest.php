<?php

use App\Models\Channel;
use App\Models\Network;
use App\Models\NetworkContent;
use App\Models\NetworkProgramme;
use Illuminate\Support\Facades\Queue;

beforeEach(function () {
    Queue::fake();
});

/**
 * Helper: create a Channel with a known duration.
 */
function makeChainChannel(int $durationSeconds = 1800): Channel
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
function addChainContent(Network $network, Channel $channel, array $attrs = []): NetworkContent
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

/**
 * Helper: the ordered sequence of contentable_id from a network's generated programmes.
 *
 * @return array<int, int>
 */
function programmeContentableIds(Network $network): array
{
    return NetworkProgramme::where('network_id', $network->id)
        ->orderBy('start_time')
        ->pluck('contentable_id')
        ->all();
}

it('isChained returns false when chain_id is null, true when set', function () {
    $nc = new NetworkContent(['chain_id' => null]);
    expect($nc->isChained())->toBeFalse();

    $nc->chain_id = 5;
    expect($nc->isChained())->toBeTrue();
});

it('chainMembers returns all rows sharing chain_id ordered by sort_order', function () {
    $network = Network::factory()->create(['schedule_type' => 'shuffle', 'auto_regenerate_schedule' => false]);

    $a = addChainContent($network, makeChainChannel(), ['sort_order' => 3]);
    $b = addChainContent($network, makeChainChannel(), ['sort_order' => 1, 'chain_id' => $a->id]);
    $c = addChainContent($network, makeChainChannel(), ['sort_order' => 2, 'chain_id' => $a->id]);
    $a->update(['chain_id' => $a->id]);

    $members = $a->chainMembers();

    expect($members->pluck('id')->all())->toBe([$b->id, $c->id, $a->id]);
});

it('chainLead resolves the lowest-sort_order member, not the row whose id equals chain_id', function () {
    $network = Network::factory()->create(['schedule_type' => 'shuffle', 'auto_regenerate_schedule' => false]);

    $a = addChainContent($network, makeChainChannel(), ['sort_order' => 5]);
    $b = addChainContent($network, makeChainChannel(), ['sort_order' => 1, 'chain_id' => $a->id]);
    $a->update(['chain_id' => $a->id]);

    // chain_id equals $a->id, but $b has the lower sort_order — $b is the lead.
    expect($a->chainLead()->id)->toBe($b->id)
        ->and($b->chainLead()->id)->toBe($b->id);
});

it('chainMembers and chainLead on an unchained item return itself', function () {
    $network = Network::factory()->create(['schedule_type' => 'shuffle', 'auto_regenerate_schedule' => false]);
    $nc = addChainContent($network, makeChainChannel());

    expect($nc->chainMembers()->pluck('id')->all())->toBe([$nc->id])
        ->and($nc->chainLead()->id)->toBe($nc->id);
});

it('deleting a chain member down to one survivor auto-clears its chain_id', function () {
    $network = Network::factory()->create(['schedule_type' => 'shuffle', 'auto_regenerate_schedule' => false]);

    $a = addChainContent($network, makeChainChannel(), ['sort_order' => 1]);
    $b = addChainContent($network, makeChainChannel(), ['sort_order' => 2]);
    $a->update(['chain_id' => $a->id]);
    $b->update(['chain_id' => $a->id]);

    $a->delete();

    expect($b->fresh()->chain_id)->toBeNull();
});
