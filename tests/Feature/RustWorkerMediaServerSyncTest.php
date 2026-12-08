<?php

/**
 * Media server syncs hand the connection test, the selected-library check and the library
 * sync to the Rust worker; the worker's MediaServerSynced callback finishes the sync as the
 * PHP job did. An AIOStreams sync only reads the manifest, which the worker finishes itself.
 */

use App\Jobs\RustWorker\MediaServerSynced;
use App\Jobs\SyncMediaServer;
use App\Jobs\SyncPlexDvrJob;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Notification;

beforeEach(function () {
    Bus::fake();
    Notification::fake();
    Http::preventStrayRequests();
    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->create(['user_id' => $this->user->id]);
});

function rustMediaServerIntegration(User $user, Playlist $playlist, string $type): MediaServerIntegration
{
    return MediaServerIntegration::create([
        'name' => 'Parity Server', 'type' => $type, 'host' => '10.0.0.2', 'port' => 8096, 'api_key' => 'secret-key',
        'enabled' => true, 'ssl' => false, 'genre_handling' => 'primary', 'import_movies' => true, 'import_series' => false,
        'user_id' => $user->id, 'playlist_id' => $playlist->id,
    ]);
}

function rustMediaServerWorker(): RustWorker
{
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    app()->instance(RustWorker::class, $worker);

    return $worker;
}

function rustMediaServerOutcome(array $overrides = []): array
{
    return array_merge([
        'stats' => ['movies_synced' => 12, 'series_synced' => 3, 'episodes_synced' => 30, 'groups_created' => 1, 'categories_created' => 0, 'movies_removed' => 0, 'series_removed' => 0, 'episodes_removed' => 0, 'seasons_removed' => 0, 'groups_removed' => 0, 'categories_removed' => 0, 'errors' => []],
        'target_deleted' => false,
        'error' => null,
        'enabled_changed' => false,
    ], $overrides);
}

it('hands an Emby sync to the Rust worker, which tests the connection', function () {
    config(['dev.media_server_sync_timeout' => 3600]);
    $integration = rustMediaServerIntegration($this->user, $this->playlist, 'emby');

    rustMediaServerWorker()->shouldReceive('push')->once()->withArgs(fn (string $name, array $data): bool => $name === 'media-server.sync'
        && $data['options']['integration_id'] === $integration->id
        && $data['options']['playlist_id'] === $this->playlist->id
        && $data['options']['user_id'] === $this->user->id
        && $data['options']['name'] === 'Parity Server'
        && $data['options']['uses_user_login'] === false
        && $data['options']['selected_library_ids'] === []
        && $data['options']['aiostreams'] === null
        && $data['options']['base_url'] === 'http://10.0.0.2:8096'
        && $data['options']['headers'] === [['X-Emby-Token', 'secret-key']]
        && $data['options']['genre_handling'] === 'primary'
        && $data['options']['import_series'] === false
        && $data['options']['movie_library_ids'] === null
        && $data['timeout'] === 3600
        && $data['context'] === ['integration_id' => $integration->id, 'playlist_id' => $this->playlist->id])
        ->andReturn('id');

    (new SyncMediaServer($integration->id))->handle();

    expect($integration->fresh())->status->toBe('processing')->progress->toBe(0);
});

it('hands a Plex sync to the Rust worker with its token and library selection', function () {
    Http::fake(['10.0.0.2:8096/*' => Http::response(['MediaContainer' => ['friendlyName' => 'Plex']])]);
    $integration = rustMediaServerIntegration($this->user, $this->playlist, 'plex');
    $integration->updateQuietly([
        'selected_library_ids' => ['1'],
        'available_libraries' => [['id' => '1', 'name' => 'Movies', 'type' => 'movies'], ['id' => '2', 'name' => 'TV', 'type' => 'tvshows']],
    ]);

    rustMediaServerWorker()->shouldReceive('push')->once()->withArgs(fn (string $name, array $data): bool => $name === 'media-server.sync'
        && $data['options']['kind'] === 'plex'
        && $data['options']['base_url'] === 'http://10.0.0.2:8096'
        && $data['options']['headers'] === [['X-Plex-Token', 'secret-key']]
        && $data['options']['plex_libraries'] === ['movies' => ['1'], 'tvshows' => []]
        && $data['options']['selected_library_ids'] === ['1']
        && $data['options']['available_libraries'] === [['id' => '1', 'name' => 'Movies', 'type' => 'movies'], ['id' => '2', 'name' => 'TV', 'type' => 'tvshows']])
        ->andReturn('id');

    (new SyncMediaServer($integration->id))->handle();

    expect($integration->fresh()->status)->toBe('processing');
});

it('hands an AIOStreams sync to the Rust worker with its manifest settings', function () {
    $integration = rustMediaServerIntegration($this->user, $this->playlist, 'aiostreams');
    $integration->updateQuietly([
        'manifest_url' => 'https://aio.example/stremio/token/manifest.json',
        'aiostreams_enable_all_catalogs' => false,
        'aiostreams_selected_catalog_ids' => ['top_movie'],
    ]);

    rustMediaServerWorker()->shouldReceive('push')->once()->withArgs(fn (string $name, array $data): bool => $name === 'media-server.sync'
        && $data['options']['kind'] === 'aiostreams'
        && $data['options']['aiostreams'] === [
            'manifest_url' => 'https://aio.example/stremio/token/manifest.json',
            'enable_all_catalogs' => false,
            'selected_catalog_ids' => ['top_movie'],
            'rate_limit' => 20,
        ])
        ->andReturn('id');

    (new SyncMediaServer($integration->id))->handle();

    expect($integration->fresh()->status)->toBe('processing');
});

it('leaves an AIOStreams sync the worker connected as it finished it', function () {
    $integration = rustMediaServerIntegration($this->user, $this->playlist, 'aiostreams');
    $integration->updateQuietly(['status' => 'completed', 'progress' => 100]);

    SyncMediaServer::finishFromRust($integration->id, $this->playlist->id, rustMediaServerOutcome([
        'stats' => ['errors' => []],
        'connected' => true,
    ]));

    expect($integration->fresh())->status->toBe('completed')->sync_stats->toBeNull();
    Notification::assertNothingSent();
});

it('hands a local media sync to the Rust worker with its paths', function () {
    $integration = rustMediaServerIntegration($this->user, $this->playlist, 'local');
    $integration->updateQuietly([
        'local_media_paths' => [['path' => sys_get_temp_dir(), 'name' => 'Films', 'type' => 'movies']],
        'video_extensions' => ['mkv'],
        'scan_recursive' => false,
    ]);

    rustMediaServerWorker()->shouldReceive('push')->once()->withArgs(fn (string $name, array $data): bool => $data['options']['kind'] === 'local'
        && $data['options']['uses_local_path_config'] === true
        && $data['options']['library'] === [
            'paths' => [['path' => sys_get_temp_dir(), 'name' => 'Films', 'type' => 'movies']],
            'video_extensions' => ['mkv'],
            'scan_recursive' => false,
            'use_torrent_parser' => false,
        ])
        ->andReturn('id');

    (new SyncMediaServer($integration->id))->handle();

    expect($integration->fresh()->status)->toBe('processing');
});

it('finishes the worker\'s sync as the PHP job does', function () {
    $integration = rustMediaServerIntegration($this->user, $this->playlist, 'emby');
    $queueJob = Mockery::mock(QueueJob::class);
    $queueJob->shouldReceive('delete')->once();

    (new MediaServerSynced)->handle($queueJob, [
        'result' => rustMediaServerOutcome(['enabled_changed' => true]),
        'context' => ['integration_id' => $integration->id, 'playlist_id' => $this->playlist->id],
    ]);

    expect($integration->fresh())
        ->status->toBe('completed')
        ->progress->toBe(100)
        ->sync_stats->movies_synced->toBe(12);
    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => $notification->data['body'] === 'Synced 12 movies and 3 series from Parity Server');
});

it('re-queues the Plex DVR sync when the worker re-enabled channels', function () {
    $integration = rustMediaServerIntegration($this->user, $this->playlist, 'emby');
    MediaServerIntegration::create([
        'name' => 'Plex DVR', 'type' => 'plex', 'host' => '10.0.0.3', 'port' => 32400, 'api_key' => 'k', 'enabled' => true,
        'ssl' => false, 'user_id' => $this->user->id, 'plex_management_enabled' => true, 'plex_dvr_id' => 'dvr-1', 'plex_dvr_tuners' => ['tuner-1'],
    ]);
    $queueJob = Mockery::mock(QueueJob::class);
    $queueJob->shouldReceive('delete');

    (new MediaServerSynced)->handle($queueJob, [
        'result' => rustMediaServerOutcome(['enabled_changed' => true]),
        'context' => ['integration_id' => $integration->id, 'playlist_id' => $this->playlist->id],
    ]);

    Bus::assertDispatched(SyncPlexDvrJob::class);
});

it('fails the sync with the worker\'s error and its stats', function () {
    $integration = rustMediaServerIntegration($this->user, $this->playlist, 'emby');
    $queueJob = Mockery::mock(QueueJob::class);
    $queueJob->shouldReceive('delete')->once();
    $message = 'Failed to fetch movies from the media server: HTTP request returned status code 500';

    (new MediaServerSynced)->handle($queueJob, [
        'result' => rustMediaServerOutcome(['error' => $message, 'stats' => [...rustMediaServerOutcome()['stats'], 'errors' => [$message]]]),
        'context' => ['integration_id' => $integration->id, 'playlist_id' => $this->playlist->id],
    ]);

    expect($integration->fresh())->status->toBe('failed')->sync_stats->errors->toBe([$message])
        ->and($this->playlist->fresh()->errors)->toBe($message);
    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => $notification->data['body'] === "Failed to sync Parity Server: {$message}");
});

it('stops quietly when the integration was deleted mid-sync', function () {
    $integration = rustMediaServerIntegration($this->user, $this->playlist, 'emby');
    $queueJob = Mockery::mock(QueueJob::class);
    $queueJob->shouldReceive('delete')->once();

    (new MediaServerSynced)->handle($queueJob, [
        'result' => rustMediaServerOutcome(['target_deleted' => true]),
        'context' => ['integration_id' => $integration->id, 'playlist_id' => $this->playlist->id],
    ]);

    expect($integration->fresh()->status)->not->toBe('completed');
    Notification::assertNothingSent();
});
