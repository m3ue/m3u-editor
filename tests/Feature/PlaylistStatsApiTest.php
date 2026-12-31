<?php

use App\Models\Channel;
use App\Models\Playlist;
use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;

uses(RefreshDatabase::class);

beforeEach(function () {
    $this->owner = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->owner)->createQuietly();
    Channel::factory()->for($this->playlist)->for($this->owner)->create(['enabled' => true, 'is_vod' => false]);
});

it('returns the statistics of the token owner\'s playlist', function () {
    $this->withToken($this->owner->createToken('test')->plainTextToken)
        ->getJson(route('api.playlist.stats', $this->playlist->uuid))
        ->assertOk()
        ->assertJsonPath('success', true);
});

it('refuses the statistics of another user\'s playlist', function () {
    $this->withToken(User::factory()->create()->createToken('test')->plainTextToken)
        ->getJson(route('api.playlist.stats', $this->playlist->uuid))
        ->assertForbidden()
        ->assertExactJson([
            'success' => false,
            'message' => 'You do not have permission to access this playlist',
        ]);
});
