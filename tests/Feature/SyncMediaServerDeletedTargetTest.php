<?php

use App\Jobs\SyncMediaServer;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Queue;

uses(RefreshDatabase::class);

beforeEach(function () {
    Queue::fake();
    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->create(['user_id' => $this->user->id]);
    $this->integration = MediaServerIntegration::create([
        'name' => 'Emby',
        'type' => 'emby',
        'host' => '10.0.0.2',
        'port' => 8096,
        'api_key' => 'k',
        'enabled' => true,
        'ssl' => false,
        'genre_handling' => 'primary',
        'import_movies' => true,
        'import_series' => true,
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
    ]);
});

function deletedTargetOutcome(bool $targetDeleted): array
{
    return [
        'stats' => ['movies_synced' => 0, 'series_synced' => 0, 'episodes_synced' => 0, 'groups_created' => 0, 'categories_created' => 0, 'movies_removed' => 0, 'series_removed' => 0, 'episodes_removed' => 0, 'seasons_removed' => 0, 'groups_removed' => 0, 'categories_removed' => 0, 'errors' => ['Connection failed: down']],
        'target_deleted' => $targetDeleted,
        'error' => 'Connection failed: down',
        'enabled_changed' => false,
    ];
}

it('fails the sync when the integration and playlist still exist', function () {
    SyncMediaServer::finishFromRust($this->integration->id, $this->playlist->id, deletedTargetOutcome(false));

    expect($this->integration->fresh()->status)->toBe('failed');
});

it('stops quietly when the worker found the integration or playlist deleted', function () {
    SyncMediaServer::finishFromRust($this->integration->id, $this->playlist->id, deletedTargetOutcome(true));

    expect($this->integration->fresh()->status)->not->toBe('failed');
});
