<?php

/**
 * Counts the token API reports that once read the wrong value: the playlist stats'
 * enabled channel count (cast to a boolean) and failover priority (never loaded).
 */

use App\Models\Channel;
use App\Models\ChannelFailover;
use App\Models\Playlist;
use App\Models\User;
use Illuminate\Support\Facades\Bus;

beforeEach(function () {
    Bus::fake();

    $this->user = User::factory()->create();
    $this->token = $this->user->createToken('test')->plainTextToken;
    $this->playlist = Playlist::factory()->for($this->user)->createQuietly(['enable_proxy' => false]);
});

it('reports the real enabled channel count in playlist stats', function () {
    Channel::factory()->count(3)->for($this->user)->for($this->playlist)->create(['enabled' => true, 'is_vod' => false]);
    Channel::factory()->for($this->user)->for($this->playlist)->create(['enabled' => false, 'is_vod' => false]);

    $this->withToken($this->token)
        ->getJson("/playlist/{$this->playlist->uuid}/stats")
        ->assertOk()
        ->assertJsonPath('data.channels.total', 4)
        ->assertJsonPath('data.channels.enabled', 3)
        ->assertJsonPath('data.channels.live_enabled', 3);
});

it('reports each failover\'s priority from its sort order', function () {
    $channel = Channel::factory()->for($this->user)->for($this->playlist)->create();
    $first = Channel::factory()->for($this->user)->for($this->playlist)->create();
    $second = Channel::factory()->for($this->user)->for($this->playlist)->create();
    foreach ([[$second, 2], [$first, 1]] as [$failover, $sort]) {
        ChannelFailover::create([
            'user_id' => $this->user->id,
            'channel_id' => $channel->id,
            'channel_failover_id' => $failover->id,
            'sort' => $sort,
        ]);
    }

    $failovers = $this->withToken($this->token)
        ->getJson("/channel/{$channel->id}")
        ->assertOk()
        ->json('data.failovers');

    expect(array_map(fn (array $failover) => [$failover['id'], $failover['priority']], $failovers))
        ->toBe([[$first->id, 1], [$second->id, 2]]);
});
