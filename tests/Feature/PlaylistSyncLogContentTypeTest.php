<?php

/**
 * Issue #1529: sync logs split live, VOD and series content, and log added/removed series.
 * The Rust worker's import completion writes the logs (the complete parity suite); these cover
 * the log tabs and the migration that backfilled the content type.
 */

use App\Filament\Resources\Playlists\Resources\PlaylistSyncStatuses\RelationManagers\LogsRelationManager;
use App\Models\Channel;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\PlaylistSyncStatus;
use App\Models\PlaylistSyncStatusLog;
use App\Models\User;

beforeEach(function () {
    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn (): Playlist => Playlist::factory()->for($this->user)->create());
});

it('counts the log entries of a content type in its tabs', function () {
    $sync = PlaylistSyncStatus::create([
        'name' => $this->playlist->name,
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'sync_stats' => ['status' => 'success'],
    ]);
    $now = now();
    PlaylistSyncStatusLog::insert(collect([
        ['New vod channel', 'channel', 'vod'],
        ['New live channel', 'channel', 'live'],
        ['Added series', 'series', 'series'],
    ])->map(fn (array $row) => [
        'playlist_sync_status_id' => $sync->id,
        'name' => $row[0],
        'type' => $row[1],
        'content_type' => $row[2],
        'status' => 'added',
        'meta' => json_encode([]),
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'created_at' => $now,
        'updated_at' => $now,
    ])->all());

    $tabs = LogsRelationManager::setupTabs($sync->id, 'vod');
    expect($tabs['added_channels']->getBadge())->toEqual(1)
        ->and($tabs['added_series']->getBadge())->toEqual(0);
});

it('backfills the content type of existing log entries from their meta', function () {
    $migration = require database_path('migrations/2026_10_08_120000_add_content_type_to_playlist_sync_status_logs.php');
    $migration->down();

    $sync = PlaylistSyncStatus::create([
        'name' => $this->playlist->name,
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'sync_stats' => ['status' => 'success'],
    ]);
    $vodChannel = Channel::factory()->for($this->playlist)->for($this->user)->create(['title' => 'Movie', 'is_vod' => true]);
    $liveChannel = Channel::factory()->for($this->playlist)->for($this->user)->create(['title' => 'News', 'is_vod' => false]);
    $vodGroup = Group::factory()->for($this->playlist)->for($this->user)->create(['type' => 'vod']);
    $liveGroup = Group::factory()->for($this->playlist)->for($this->user)->create(['type' => 'live']);

    $now = now();
    PlaylistSyncStatusLog::insert(collect([
        ['vod channel', 'channel', $vodChannel],
        ['live channel', 'channel', $liveChannel],
        ['vod group', 'group', $vodGroup],
        ['live group', 'group', $liveGroup],
    ])->map(fn (array $row) => [
        'playlist_sync_status_id' => $sync->id,
        'name' => $row[0],
        'type' => $row[1],
        'status' => 'added',
        'meta' => $row[2],
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'created_at' => $now,
        'updated_at' => $now,
    ])->all());

    $migration->up();

    expect(PlaylistSyncStatusLog::pluck('content_type', 'name')->all())->toEqual([
        'vod channel' => 'vod',
        'live channel' => 'live',
        'vod group' => 'vod',
        'live group' => 'live',
    ]);
});
