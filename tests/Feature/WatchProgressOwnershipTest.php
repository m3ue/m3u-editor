<?php

use App\Models\Channel;
use App\Models\Playlist;
use App\Models\PlaylistViewer;
use App\Models\User;
use App\Models\ViewerWatchProgress;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Str;

uses(RefreshDatabase::class);

/**
 * GHSA-qw49-wmr6-h59h: any logged-in user was handed the admin viewer of any
 * playlist, so they could read and overwrite another user's watch progress.
 */
beforeEach(function () {
    Bus::fake();
    $this->owner = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->owner)->createQuietly();
    $this->vod = Channel::factory()->for($this->playlist)->create([
        'user_id' => $this->owner->id,
        'is_vod' => true,
    ]);

    $this->ownerViewer = PlaylistViewer::create([
        'ulid' => (string) Str::ulid(),
        'name' => $this->owner->name,
        'is_admin' => true,
        'viewerable_type' => $this->playlist->getMorphClass(),
        'viewerable_id' => $this->playlist->id,
    ]);

    $this->progress = ViewerWatchProgress::create([
        'playlist_viewer_id' => $this->ownerViewer->id,
        'content_type' => 'vod',
        'stream_id' => $this->vod->id,
        'position_seconds' => 1810,
        'duration_seconds' => 6000,
        'completed' => false,
        'watch_count' => 1,
        'last_watched_at' => now(),
    ]);

    $this->otherUser = User::factory()->create();
});

it('does not let another user read the owner\'s watch progress', function () {
    $this->actingAs($this->otherUser)
        ->getJson(route('watch-progress.fetch', ['content_type' => 'vod', 'stream_id' => $this->vod->id]))
        ->assertUnauthorized();
});

it('does not let another user overwrite the owner\'s watch progress', function () {
    $this->actingAs($this->otherUser)
        ->postJson(route('watch-progress.update'), [
            'content_type' => 'vod',
            'stream_id' => $this->vod->id,
            'position_seconds' => 5999,
            'duration_seconds' => 6000,
            'completed' => true,
        ])
        ->assertUnauthorized();

    expect($this->progress->fresh())
        ->position_seconds->toBe(1810)
        ->completed->toBeFalse();
});

it('does not create a viewer on another user\'s playlist', function () {
    $this->actingAs($this->otherUser)
        ->postJson(route('watch-progress.update'), [
            'content_type' => 'live',
            'stream_id' => $this->vod->id,
            'playlist_id' => $this->playlist->id,
        ])
        ->assertUnauthorized();

    expect(PlaylistViewer::where('viewerable_id', $this->playlist->id)->count())->toBe(1);
});

it('still lets the owner read and update their own watch progress', function () {
    $this->actingAs($this->owner)
        ->getJson(route('watch-progress.fetch', ['content_type' => 'vod', 'stream_id' => $this->vod->id]))
        ->assertOk()
        ->assertJsonPath('position_seconds', 1810);

    $this->actingAs($this->owner)
        ->postJson(route('watch-progress.update'), [
            'content_type' => 'vod',
            'stream_id' => $this->vod->id,
            'position_seconds' => 2000,
            'duration_seconds' => 6000,
        ])
        ->assertOk();

    expect($this->progress->fresh()->position_seconds)->toBe(2000);
});
