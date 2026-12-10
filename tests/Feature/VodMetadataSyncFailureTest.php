<?php

/**
 * Channel::fetchMetadata() previously treated an empty/failed provider response as success
 * (persisting last_metadata_fetch and returning true) because XtreamService::call() swallows
 * transport/HTTP failures into an empty array rather than throwing. The run's outcome
 * (every fetch failed, some failed) is reported by the Rust worker's VOD metadata finish.
 */

use App\Models\Channel;
use App\Models\Playlist;
use App\Models\User;

beforeEach(function () {
    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->create();
});

function vodProviderFixture(array $payload): object
{
    return new class($payload)
    {
        public function __construct(private readonly array $payload) {}

        public function getVodInfo(string $vodId, int $timeout = 60): array
        {
            return $this->payload;
        }
    };
}

it('treats an empty provider response as a failed metadata fetch', function () {
    $channel = Channel::factory()->for($this->playlist)->for($this->user)->create([
        'is_vod' => true,
        'source_id' => 'vod-1',
        'last_metadata_fetch' => null,
    ]);

    // Mirrors what XtreamService::getVodInfo() returns after every retry to a
    // failing provider: an empty array, not an exception.
    $result = $channel->fetchMetadata(vodProviderFixture([]), skipTmdb: true);

    expect($result)->toBeFalse()
        ->and($channel->refresh()->last_metadata_fetch)->toBeNull();
});

it('still succeeds when the provider returns real info', function () {
    $channel = Channel::factory()->for($this->playlist)->for($this->user)->create([
        'is_vod' => true,
        'source_id' => 'vod-1',
        'last_metadata_fetch' => null,
    ]);

    $result = $channel->fetchMetadata(vodProviderFixture(['info' => ['plot' => 'A movie']]), skipTmdb: true);

    expect($result)->toBeTrue()
        ->and($channel->refresh()->last_metadata_fetch)->not->toBeNull();
});

it('keeps movie_data when the provider answers without extended info', function () {
    $channel = Channel::factory()->for($this->playlist)->for($this->user)->create([
        'is_vod' => true,
        'source_id' => 'vod-1',
        'last_metadata_fetch' => null,
    ]);

    $result = $channel->fetchMetadata(vodProviderFixture([
        'info' => [],
        'movie_data' => ['stream_id' => 1, 'name' => 'A movie', 'container_extension' => 'mkv'],
    ]), skipTmdb: true);

    $channel->refresh();
    expect($result)->toBeTrue()
        ->and($channel->last_metadata_fetch)->not->toBeNull()
        ->and($channel->movie_data['container_extension'] ?? null)->toBe('mkv');
});
