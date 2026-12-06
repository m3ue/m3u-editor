<?php

use App\Models\Playlist;
use App\Models\PlaylistAlias;
use App\Models\User;
use App\Services\PlaylistService;

it('gives an alias with short urls its short urls', function () {
    $user = User::factory()->create();
    $playlist = Playlist::factory()->for($user)->createQuietly();
    $alias = PlaylistAlias::create([
        'name' => 'Short Alias',
        'uuid' => fake()->uuid(),
        'user_id' => $user->id,
        'playlist_id' => $playlist->id,
        'xtream_config' => null,
    ]);

    $alias->update(['short_urls_enabled' => true]);
    $keys = collect($alias->fresh()->short_urls)->pluck('key', 'type');

    expect(PlaylistService::getUrls($alias->fresh()))
        ->m3u->toBe(url('/s/'.$keys['m3u']))
        ->hdhr->toBe(url('/s/'.$keys['hdhr']))
        ->epg->toBe(url('/s/'.$keys['epg']))
        ->epg_zip->toBe(url('/s/'.$keys['epg_zip']));
});
