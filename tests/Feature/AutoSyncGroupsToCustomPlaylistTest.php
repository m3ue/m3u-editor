<?php

/**
 * Tests for the AutoSyncGroupsToCustomPlaylist job. The Rust worker decides which rules run after a sync.
 *
 * Verifies:
 *  - Tags are applied according to the configured mode (original, create).
 *  - No SyncCompleted event fires when the custom playlist's processing rules are disabled.
 */

use App\Enums\Status;
use App\Events\SyncCompleted;
use App\Jobs\AutoSyncGroupsToCustomPlaylist;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Event;

uses(RefreshDatabase::class);

beforeEach(function () {
    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->createQuietly([
        'status' => Status::Completed,
        'auto_sync_to_custom_config' => null,
    ]);
    $this->customPlaylist = CustomPlaylist::factory()->create(['user_id' => $this->user->id]);
    $this->group = Group::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'type' => 'live',
        'name' => 'Sports',
    ]);
});

it('applies the group name as a tag in original mode', function () {
    Channel::factory()->count(2)->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'group_id' => $this->group->id,
    ]);

    (new AutoSyncGroupsToCustomPlaylist(
        userId: $this->user->id,
        playlistId: $this->playlist->id,
        groupIds: [$this->group->id],
        customPlaylistId: $this->customPlaylist->id,
        data: ['mode' => 'original'],
        type: 'channel',
        syncMode: 'add_only',
    ))->handle();

    $tagNames = $this->customPlaylist->groupTags()->get()->pluck('name')->all();
    expect($tagNames)->toContain($this->group->name);
});

it('applies a custom tag in create mode', function () {
    Channel::factory()->count(2)->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'group_id' => $this->group->id,
    ]);

    (new AutoSyncGroupsToCustomPlaylist(
        userId: $this->user->id,
        playlistId: $this->playlist->id,
        groupIds: [$this->group->id],
        customPlaylistId: $this->customPlaylist->id,
        data: ['mode' => 'create', 'new_category' => 'My Custom Group'],
        type: 'channel',
        syncMode: 'add_only',
    ))->handle();

    $tagNames = $this->customPlaylist->groupTags()->get()->pluck('name')->all();
    expect($tagNames)->toContain('My Custom Group');
});

it('does not dispatch SyncCompleted when processing rules are disabled on the custom playlist', function () {
    Event::fake([SyncCompleted::class]);

    $this->customPlaylist->update([
        'processing_config' => [[
            'enabled' => false,
            'action' => 'sort_alpha',
            'type' => 'all',
            'column' => 'title',
            'sort' => 'ASC',
        ]],
    ]);

    Channel::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'group_id' => $this->group->id,
    ]);

    (new AutoSyncGroupsToCustomPlaylist(
        userId: $this->user->id,
        playlistId: $this->playlist->id,
        groupIds: [$this->group->id],
        customPlaylistId: $this->customPlaylist->id,
        data: ['mode' => 'original'],
        type: 'channel',
        syncMode: 'add_only',
    ))->handle();

    Event::assertNotDispatched(SyncCompleted::class);
});
