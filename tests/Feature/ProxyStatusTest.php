<?php

use App\Models\CustomPlaylist;
use App\Models\MergedPlaylist;
use App\Models\Playlist;
use App\Models\User;
use Illuminate\Support\Facades\Http;

beforeEach(function () {
    config([
        'proxy.m3u_proxy_host' => 'http://proxy.test',
        'proxy.m3u_proxy_port' => null,
        'proxy.m3u_proxy_token' => null,
    ]);
    $this->user = User::factory()->create();
    $this->actingAs($this->user, 'sanctum');
});

it('names the custom and merged playlists streams are on', function () {
    $playlist = Playlist::factory()->for($this->user)->createQuietly(['name' => 'Standard']);
    $custom = CustomPlaylist::factory()->for($this->user)->create(['name' => 'Custom']);
    $merged = MergedPlaylist::factory()->for($this->user)->create(['name' => 'Merged']);
    $foreign = Playlist::factory()->for(User::factory())->createQuietly(['name' => 'Foreign']);

    $stream = fn (string $id, string $uuid) => ['stream_id' => $id, 'metadata' => ['playlist_uuid' => $uuid]];
    Http::fake([
        'proxy.test/streams' => Http::response(['streams' => [
            $stream('a', $custom->uuid),
            $stream('b', $playlist->uuid),
            $stream('c', $custom->uuid),
            $stream('d', $merged->uuid),
            $stream('e', $foreign->uuid),
        ]]),
        'proxy.test/info' => Http::response(['version' => 'test']),
    ]);

    $this->getJson('/proxy/status')
        ->assertOk()
        ->assertJsonPath('active_streams', 4)
        ->assertJsonPath('streams_by_playlist', [
            ['playlist_uuid' => $custom->uuid, 'playlist_name' => 'Custom', 'active_count' => 2],
            ['playlist_uuid' => $playlist->uuid, 'playlist_name' => 'Standard', 'active_count' => 1],
            ['playlist_uuid' => $merged->uuid, 'playlist_name' => 'Merged', 'active_count' => 1],
        ]);
});
