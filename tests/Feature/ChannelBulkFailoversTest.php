<?php

use App\Models\Channel;
use App\Models\ChannelFailover;
use App\Models\Playlist;
use App\Models\User;

beforeEach(function () {
    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->createQuietly();
    $this->actingAs($this->user, 'sanctum');
    $this->channels = Channel::factory()->count(4)->for($this->playlist)->create([
        'user_id' => $this->user->id,
    ]);
});

it('lets two primary channels share a failover channel', function () {
    [$first, $second, $shared, $other] = $this->channels->all();

    $this->postJson('/channel/bulk-set-failovers', [
        'mappings' => [
            ['primary_channel_id' => $first->id, 'failover_channel_ids' => [$shared->id, $other->id]],
            ['primary_channel_id' => $second->id, 'failover_channel_ids' => [$shared->id]],
        ],
    ])
        ->assertOk()
        ->assertJsonPath('data.mappings_applied', 2)
        ->assertJsonPath('data.total_failovers_created', 3);

    expect(ChannelFailover::where('channel_failover_id', $shared->id)->pluck('channel_id')->sort()->values()->all())
        ->toBe([$first->id, $second->id]);
});

it('refuses a failover channel repeated within one mapping', function () {
    [$first, $second, $shared] = $this->channels->all();

    $this->postJson('/channel/bulk-set-failovers', [
        'mappings' => [
            ['primary_channel_id' => $first->id, 'failover_channel_ids' => [$shared->id, $shared->id]],
            ['primary_channel_id' => $second->id, 'failover_channel_ids' => [$shared->id]],
        ],
    ])
        ->assertUnprocessable()
        ->assertJsonValidationErrors(['mappings.0.failover_channel_ids'])
        ->assertJsonMissingValidationErrors(['mappings.1.failover_channel_ids']);

    expect(ChannelFailover::count())->toBe(0);
});

it('still refuses a primary channel repeated across mappings', function () {
    [$first, , $shared, $other] = $this->channels->all();

    $this->postJson('/channel/bulk-set-failovers', [
        'mappings' => [
            ['primary_channel_id' => $first->id, 'failover_channel_ids' => [$shared->id]],
            ['primary_channel_id' => $first->id, 'failover_channel_ids' => [$other->id]],
        ],
    ])
        ->assertUnprocessable()
        ->assertJsonValidationErrors(['mappings.0.primary_channel_id', 'mappings.1.primary_channel_id']);
});
