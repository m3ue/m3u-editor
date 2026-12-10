<?php

use App\Models\Channel;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Cache;

beforeEach(function () {
    Bus::fake();

    // Release the sync's unique lock from any prior test: the lock lives
    // in Redis (hardcoded cache driver) and survives between tests.
    Cache::lock('laravel_unique_job:App\Jobs\SyncPlexDvrJob:sync-plex-dvr-all')->forceRelease();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->createQuietly(['user_id' => $this->user->id]);
    $this->group = Group::factory()->createQuietly([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
    ]);

    createEligiblePlexDvrIntegration($this->user->id);
});

it('dispatches a Plex DVR sync when channel enabled status changes', function () {
    $channel = Channel::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'group_id' => $this->group->id,
        'enabled' => false,
    ]);

    $channel->update(['enabled' => true]);

    expect(channelObserverPlexSyncTriggers())->toBe(['channel_observer']);
});

it('dispatches a Plex DVR sync when channel is disabled', function () {
    $channel = Channel::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'group_id' => $this->group->id,
        'enabled' => true,
    ]);

    $channel->update(['enabled' => false]);

    expect(channelObserverPlexSyncTriggers())->toBe(['channel_observer']);
});

it('does not dispatch a Plex DVR sync when other fields change', function () {
    $channel = Channel::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'group_id' => $this->group->id,
        'enabled' => true,
    ]);

    $channel->update(['name' => 'Updated Name']);

    expect(channelObserverPlexSyncTriggers())->toBe([]);
});

it('does not dispatch a Plex DVR sync on mass update (query builder)', function () {
    $channel = Channel::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'group_id' => $this->group->id,
        'enabled' => false,
    ]);

    Channel::where('id', $channel->id)->update(['enabled' => true]);

    expect(channelObserverPlexSyncTriggers())->toBe([]);
});

/**
 * The triggers of the Plex DVR syncs pushed to the Rust app.
 *
 * @return list<string>
 */
function channelObserverPlexSyncTriggers(): array
{
    return collect(app(RustWorker::class)->pushed)->where('job', 'media-server.plex-dvr-sync')->pluck('data.trigger')->values()->all();
}
