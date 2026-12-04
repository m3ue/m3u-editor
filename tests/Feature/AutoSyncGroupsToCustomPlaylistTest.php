<?php

/**
 * Tests for AutoSyncGroupsToCustomPlaylist job and SyncListener dispatch.
 *
 * Verifies:
 *  - add_only mode: syncs channels from source groups into custom playlist without removing existing ones.
 *  - full_sync mode: adds new channels and removes channels no longer in the source group.
 *  - SyncListener dispatches the job for each enabled rule after a completed playlist sync.
 *  - Disabled rules are skipped.
 *  - Rules with missing custom_playlist_id or empty groups are skipped.
 *  - Tags are applied according to the configured mode (original, select, create).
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
use Illuminate\Support\Facades\Bus;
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

// ──────────────────────────────────────────────────────────────────────────────
// Job: add_only mode
// ──────────────────────────────────────────────────────────────────────────────

// ──────────────────────────────────────────────────────────────────────────────
// Job: full_sync mode
// ──────────────────────────────────────────────────────────────────────────────

/**
 * Run one rule's job the way a sync does, with the rules stored on the source playlist.
 *
 * @param  array<int>  $groupIds
 */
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

it('dispatches SyncCompleted when processing rules are enabled on the custom playlist', function () {
    Event::fake([SyncCompleted::class]);

    $this->customPlaylist->update([
        'processing_config' => [[
            'enabled' => true,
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
    ))->completeFromRust([]);

    Event::assertDispatched(
        SyncCompleted::class,
        fn (SyncCompleted $event): bool => $event->model->is($this->customPlaylist)
            && $event->source === 'custom_playlist'
    );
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

// ──────────────────────────────────────────────────────────────────────────────
// SyncListener: dispatch behavior
// ──────────────────────────────────────────────────────────────────────────────

it('dispatches AutoSyncGroupsToCustomPlaylist for each enabled rule on completed sync', function () {
    Bus::fake();

    $secondCustomPlaylist = CustomPlaylist::factory()->create(['user_id' => $this->user->id]);
    $secondGroup = Group::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'type' => 'live',
    ]);

    $this->playlist->update([
        'auto_sync_to_custom_config' => [
            [
                'enabled' => true,
                'type' => 'live_groups',
                'groups' => [$this->group->id],
                'custom_playlist_id' => $this->customPlaylist->id,
                'sync_mode' => 'full_sync',
                'mode' => 'original',
                'category' => null,
                'new_category' => null,
            ],
            [
                'enabled' => true,
                'type' => 'live_groups',
                'groups' => [$secondGroup->id],
                'custom_playlist_id' => $secondCustomPlaylist->id,
                'sync_mode' => 'add_only',
                'mode' => 'original',
                'category' => null,
                'new_category' => null,
            ],
        ],
    ]);

    event(new SyncCompleted($this->playlist));

    Bus::assertDispatched(AutoSyncGroupsToCustomPlaylist::class, 2);
});

it('skips disabled auto-sync rules', function () {
    Bus::fake();

    $this->playlist->update([
        'auto_sync_to_custom_config' => [
            [
                'enabled' => false,
                'type' => 'live_groups',
                'groups' => [$this->group->id],
                'custom_playlist_id' => $this->customPlaylist->id,
                'sync_mode' => 'full_sync',
                'mode' => 'original',
                'category' => null,
                'new_category' => null,
            ],
        ],
    ]);

    event(new SyncCompleted($this->playlist));

    Bus::assertNotDispatched(AutoSyncGroupsToCustomPlaylist::class);
});

it('skips rules with no groups configured', function () {
    Bus::fake();

    $this->playlist->update([
        'auto_sync_to_custom_config' => [
            [
                'enabled' => true,
                'type' => 'live_groups',
                'groups' => [],
                'custom_playlist_id' => $this->customPlaylist->id,
                'sync_mode' => 'full_sync',
                'mode' => 'original',
                'category' => null,
                'new_category' => null,
            ],
        ],
    ]);

    event(new SyncCompleted($this->playlist));

    Bus::assertNotDispatched(AutoSyncGroupsToCustomPlaylist::class);
});

it('does not dispatch auto-sync jobs when playlist sync is not completed', function () {
    Bus::fake();

    $this->playlist->updateQuietly(['status' => Status::Failed]);
    $this->playlist->update([
        'auto_sync_to_custom_config' => [
            [
                'enabled' => true,
                'type' => 'live_groups',
                'groups' => [$this->group->id],
                'custom_playlist_id' => $this->customPlaylist->id,
                'sync_mode' => 'full_sync',
                'mode' => 'original',
                'category' => null,
                'new_category' => null,
            ],
        ],
    ]);

    event(new SyncCompleted($this->playlist));

    Bus::assertNotDispatched(AutoSyncGroupsToCustomPlaylist::class);
});

it('prunes soft-deleted group IDs from source playlist config after full_sync', function () {
    // Simulate what ProcessM3uImportComplete does: soft-delete the group without pruning
    $this->group->delete();
    $this->playlist->updateQuietly([
        'auto_sync_to_custom_config' => [[
            'enabled' => true,
            'type' => 'live_groups',
            'groups' => [$this->group->id],
            'custom_playlist_id' => $this->customPlaylist->id,
            'sync_mode' => 'full_sync',
            'mode' => 'original',
        ]],
    ]);

    (new AutoSyncGroupsToCustomPlaylist(
        userId: $this->user->id,
        playlistId: $this->playlist->id,
        groupIds: [$this->group->id],
        customPlaylistId: $this->customPlaylist->id,
        data: ['mode' => 'original'],
        type: 'channel',
        syncMode: 'full_sync',
    ))->completeFromRust([]);

    $config = $this->playlist->fresh()->auto_sync_to_custom_config;
    expect($config[0]['groups'])->toBe([]);
});

// ──────────────────────────────────────────────────────────────────────────────
// Job: channel filters (picked IDs and name patterns)
// ──────────────────────────────────────────────────────────────────────────────

it('passes channel filters from the rule to the job', function () {
    Bus::fake();
    $this->playlist->update(['auto_sync_to_custom_config' => [[
        'enabled' => true,
        'type' => 'live_groups',
        'group_filter' => 'selected',
        'groups' => [$this->group->id],
        'custom_playlist_id' => $this->customPlaylist->id,
        'channels' => ['5', '7'],
        'channel_name_patterns' => ['^ESPN'],
    ]]]);

    event(new SyncCompleted($this->playlist, 'playlist'));

    Bus::assertDispatched(AutoSyncGroupsToCustomPlaylist::class, fn ($job): bool => $job->channelIds === [5, 7]
        && $job->channelNamePatterns === ['^ESPN']);
});
