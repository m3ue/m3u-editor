<?php

use App\Models\Channel;
use App\Models\MediaServerIntegration;
use App\Models\MediaSourceMatch;
use App\Models\Playlist;
use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Tests\Support\MediaSourceMatches;

/*
 * The match rows themselves: MatchMediaServerSources' rebuild runs on the Rust worker and is
 * checked against the PHP rebuild by the media-match parity suite.
 */

uses(RefreshDatabase::class);

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();

    $this->user = User::factory()->create();
    $this->provider = Playlist::factory()
        ->for($this->user)
        ->create(['prefer_media_server_sources' => true]);
});

function makeMediaIntegration(User $user, string $type, Playlist $mediaPlaylist): MediaServerIntegration
{
    return MediaServerIntegration::factory()->for($user)->create([
        'type' => $type,
        'enabled' => true,
        'playlist_id' => $mediaPlaylist->id,
    ]);
}

it('cascades match rows when the media channel is deleted', function () {
    $media = Playlist::factory()->for($this->user)->create();
    $integration = makeMediaIntegration($this->user, 'emby', $media);

    $mediaChannel = Channel::factory()->for($media)->for($this->user)->create([
        'enabled' => true, 'is_vod' => true, 'tmdb_id' => 603,
    ]);
    $providerChannel = Channel::factory()->for($this->provider)->for($this->user)->create([
        'enabled' => true, 'is_vod' => true, 'tmdb_id' => 603,
    ]);

    MediaSourceMatches::link($this->provider, $providerChannel, $mediaChannel, $integration);
    expect(MediaSourceMatch::count())->toBe(1);

    $mediaChannel->delete();

    expect(MediaSourceMatch::count())->toBe(0);
});
