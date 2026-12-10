<?php

/**
 * AIOStreams failover candidates are hidden clone rows (the Rust resolve creates them): kept
 * out of normal queries, reachable through the failover relationship playback uses, and
 * deleted with their primary.
 */

use App\Models\Channel;
use App\Models\ChannelFailover;
use App\Models\Episode;
use App\Models\EpisodeFailover;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;

uses(RefreshDatabase::class);

beforeEach(function () {
    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->create(['user_id' => $this->user->id]);
});

it('hides channel clones from queries and deletes them with their primary', function () {
    $attributes = [
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'is_custom' => true,
        'is_vod' => true,
        'aio_integration_id' => MediaServerIntegration::create([
            'user_id' => $this->user->id,
            'name' => 'Test AIOStreams',
            'type' => 'aiostreams',
            'enabled' => true,
            'manifest_url' => 'https://aiostreams.test/abc/manifest.json',
            'playlist_id' => $this->playlist->id,
        ])->id,
        'aio_item_id' => 'tt1',
        'aio_type' => 'movie',
    ];
    $primary = Channel::factory()->create($attributes);
    $clone = Channel::factory()->create([...$attributes, 'is_aio_failover_clone' => true]);
    ChannelFailover::create(['user_id' => $this->user->id, 'channel_id' => $primary->id, 'channel_failover_id' => $clone->id, 'sort' => 1]);

    expect(Channel::find($clone->id))->toBeNull()
        ->and(Channel::where('is_vod', true)->count())->toBe(1)
        ->and($primary->failoverChannels()->pluck('channels.id')->all())->toBe([$clone->id]);

    $primary->delete();

    expect(Channel::withoutGlobalScopes()->find($clone->id))->toBeNull();
});

it('hides episode clones from queries and deletes them with their primary', function () {
    $series = Series::factory()->create(['user_id' => $this->user->id, 'playlist_id' => $this->playlist->id, 'is_custom' => true]);
    $attributes = [
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'series_id' => $series->id,
        'is_custom' => true,
        'aio_item_id' => 'tt1:1:1',
    ];
    $primary = Episode::factory()->create($attributes);
    $clone = Episode::factory()->create([...$attributes, 'is_aio_failover_clone' => true]);
    EpisodeFailover::create(['user_id' => $this->user->id, 'episode_id' => $primary->id, 'episode_failover_id' => $clone->id, 'sort' => 1]);

    expect(Episode::find($clone->id))->toBeNull()
        ->and($series->episodes()->count())->toBe(1)
        ->and($primary->failoverEpisodes()->count())->toBe(1);

    $primary->delete();

    expect(Episode::withoutGlobalScopes()->find($clone->id))->toBeNull();
});
