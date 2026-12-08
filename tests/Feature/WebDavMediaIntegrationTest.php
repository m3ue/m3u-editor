<?php

use App\Jobs\SyncMediaServer;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\User;
use App\Services\MediaServerService;
use App\Services\RustWorker;
use App\Services\WebDavMediaService;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Database\QueryException;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Queue;

uses(RefreshDatabase::class);

beforeEach(function () {
    Queue::fake();
    $this->user = User::factory()->create();
});

it('can create a webdav media server integration', function () {
    $integration = MediaServerIntegration::create([
        'name' => 'My NAS WebDAV',
        'type' => 'webdav',
        'host' => 'nas.local',
        'port' => 5005,
        'ssl' => false,
        'webdav_username' => 'admin',
        'webdav_password' => 'secret123',
        'enabled' => true,
        'genre_handling' => 'primary',
        'import_movies' => true,
        'import_series' => true,
        'auto_sync' => true,
        'user_id' => $this->user->id,
        'local_media_paths' => [
            ['name' => 'Movies', 'path' => '/movies', 'type' => 'movies'],
            ['name' => 'TV Shows', 'path' => '/tvshows', 'type' => 'tvshows'],
        ],
    ]);

    expect($integration)->toBeInstanceOf(MediaServerIntegration::class);
    expect($integration->name)->toBe('My NAS WebDAV');
    expect($integration->type)->toBe('webdav');
    expect($integration->host)->toBe('nas.local');
    expect($integration->port)->toBe(5005);
    expect($integration->webdav_username)->toBe('admin');
});

it('can check if integration is webdav type', function () {
    $webdav = MediaServerIntegration::create([
        'name' => 'WebDAV Server',
        'type' => 'webdav',
        'host' => 'webdav.local',
        'port' => 80,
        'user_id' => $this->user->id,
    ]);

    $jellyfin = MediaServerIntegration::create([
        'name' => 'Jellyfin Server',
        'type' => 'jellyfin',
        'host' => 'jellyfin.local',
        'port' => 8096,
        'api_key' => 'test-key',
        'user_id' => $this->user->id,
    ]);

    expect($webdav->isWebDav())->toBeTrue();
    expect($webdav->isLocal())->toBeFalse();
    expect($webdav->isJellyfin())->toBeFalse();

    expect($jellyfin->isWebDav())->toBeFalse();
    expect($jellyfin->isJellyfin())->toBeTrue();
});

it('uses local path config for both local and webdav types', function () {
    $webdav = MediaServerIntegration::create([
        'name' => 'WebDAV Server',
        'type' => 'webdav',
        'host' => 'webdav.local',
        'port' => 80,
        'user_id' => $this->user->id,
    ]);

    $local = MediaServerIntegration::create([
        'name' => 'Local Media',
        'type' => 'local',
        'user_id' => $this->user->id,
    ]);

    $jellyfin = MediaServerIntegration::create([
        'name' => 'Jellyfin Server',
        'type' => 'jellyfin',
        'host' => 'jellyfin.local',
        'port' => 8096,
        'api_key' => 'test-key',
        'user_id' => $this->user->id,
    ]);

    expect($webdav->usesLocalPathConfig())->toBeTrue();
    expect($local->usesLocalPathConfig())->toBeTrue();
    expect($jellyfin->usesLocalPathConfig())->toBeFalse();
});

it('webdav requires network connectivity', function () {
    $webdav = MediaServerIntegration::create([
        'name' => 'WebDAV Server',
        'type' => 'webdav',
        'host' => 'webdav.local',
        'port' => 80,
        'user_id' => $this->user->id,
    ]);

    $local = MediaServerIntegration::create([
        'name' => 'Local Media',
        'type' => 'local',
        'user_id' => $this->user->id,
    ]);

    expect($webdav->requiresNetwork())->toBeTrue();
    expect($local->requiresNetwork())->toBeFalse();
});

it('can create webdav service from integration', function () {
    $integration = MediaServerIntegration::create([
        'name' => 'WebDAV Server',
        'type' => 'webdav',
        'host' => 'webdav.local',
        'port' => 80,
        'user_id' => $this->user->id,
    ]);

    $service = MediaServerService::make($integration);

    expect($service)->toBeInstanceOf(WebDavMediaService::class);
});

it('hides webdav credentials in serialization', function () {
    $integration = MediaServerIntegration::create([
        'name' => 'WebDAV Server',
        'type' => 'webdav',
        'host' => 'webdav.local',
        'port' => 80,
        'webdav_username' => 'admin',
        'webdav_password' => 'secret123',
        'user_id' => $this->user->id,
    ]);

    $array = $integration->toArray();

    expect($array)->not->toHaveKey('webdav_username');
    expect($array)->not->toHaveKey('webdav_password');
    expect($array)->not->toHaveKey('api_key');
});

it('can get local media paths for movies', function () {
    $integration = MediaServerIntegration::create([
        'name' => 'WebDAV Server',
        'type' => 'webdav',
        'host' => 'webdav.local',
        'port' => 80,
        'user_id' => $this->user->id,
        'local_media_paths' => [
            ['name' => 'Movies', 'path' => '/movies', 'type' => 'movies'],
            ['name' => 'TV Shows', 'path' => '/tvshows', 'type' => 'tvshows'],
            ['name' => 'More Movies', 'path' => '/movies2', 'type' => 'movies'],
        ],
    ]);

    $moviePaths = $integration->getLocalMediaPathsForType('movies');

    expect($moviePaths)->toHaveCount(2);
    expect(array_values($moviePaths)[0]['path'])->toBe('/movies');
    expect(array_values($moviePaths)[1]['path'])->toBe('/movies2');
});

it('generates correct stream URLs for webdav media', function () {
    $integration = MediaServerIntegration::create([
        'name' => 'WebDAV Server',
        'type' => 'webdav',
        'host' => 'webdav.local',
        'port' => 80,
        'user_id' => $this->user->id,
    ]);

    $service = WebDavMediaService::make($integration);
    $itemId = base64_encode('/movies/Test Movie.mkv');

    $streamUrl = $service->getStreamUrl($itemId);

    expect($streamUrl)->toContain('/webdav-media/');
    expect($streamUrl)->toContain((string) $integration->id);
    expect($streamUrl)->toContain($itemId);
});

it('parses webdav propfind responses', function () {
    $integration = MediaServerIntegration::create([
        'name' => 'WebDAV Server',
        'type' => 'webdav',
        'host' => 'webdav.local',
        'port' => 80,
        'user_id' => $this->user->id,
    ]);

    $service = WebDavMediaService::make($integration);

    $xml = '<?xml version="1.0" encoding="utf-8"?>'
        .'<d:multistatus xmlns:d="DAV:">'
        .'<d:response>'
        .'<d:href>/media/movies/</d:href>'
        .'<d:propstat>'
        .'<d:prop>'
        .'<d:resourcetype><d:collection/></d:resourcetype>'
        .'<d:displayname>movies</d:displayname>'
        .'</d:prop>'
        .'</d:propstat>'
        .'</d:response>'
        .'<d:response>'
        .'<d:href>/media/movies/Test.Movie.2024.mkv</d:href>'
        .'<d:propstat>'
        .'<d:prop>'
        .'<d:getcontentlength>12345</d:getcontentlength>'
        .'<d:displayname>Test.Movie.2024.mkv</d:displayname>'
        .'</d:prop>'
        .'</d:propstat>'
        .'</d:response>'
        .'</d:multistatus>';

    $method = new ReflectionMethod(WebDavMediaService::class, 'parseWebDavResponse');
    $method->setAccessible(true);

    $items = $method->invoke($service, $xml, '/media');

    expect($items)->toHaveCount(2);
    expect($items[0]['name'])->toBe('movies');
    expect($items[0]['isDirectory'])->toBeTrue();
    expect($items[1]['name'])->toBe('Test.Movie.2024.mkv');
    expect($items[1]['size'])->toBe(12345);
});

it('keeps full nested paths from webdav hrefs', function () {
    $integration = MediaServerIntegration::create([
        'name' => 'WebDAV Server',
        'type' => 'webdav',
        'host' => 'webdav.local',
        'port' => 80,
        'user_id' => $this->user->id,
    ]);

    $service = WebDavMediaService::make($integration);

    $xml = '<?xml version="1.0" encoding="utf-8"?>'
        .'<d:multistatus xmlns:d="DAV:">'
        .'<d:response>'
        .'<d:href>/media/movies/In%20Your%20Dreams/In%20Your%20Dreams/</d:href>'
        .'<d:propstat>'
        .'<d:prop>'
        .'<d:resourcetype><d:collection/></d:resourcetype>'
        .'<d:displayname>In Your Dreams</d:displayname>'
        .'</d:prop>'
        .'</d:propstat>'
        .'</d:response>'
        .'</d:multistatus>';

    $method = new ReflectionMethod(WebDavMediaService::class, 'parseWebDavResponse');
    $method->setAccessible(true);

    $items = $method->invoke($service, $xml, '/media');

    expect($items)->toHaveCount(1);
    expect($items[0]['path'])->toBe('/media/movies/In Your Dreams/In Your Dreams');
    expect($items[0]['name'])->toBe('In Your Dreams');
});

it('uses library name as default genre for webdav movies and series', function () {
    $integration = MediaServerIntegration::create([
        'name' => 'WebDAV Server',
        'type' => 'webdav',
        'host' => 'webdav.local',
        'port' => 80,
        'user_id' => $this->user->id,
        'local_media_paths' => [
            ['name' => 'Action', 'path' => '/movies', 'type' => 'movies'],
            ['name' => 'Drama', 'path' => '/tvshows', 'type' => 'tvshows'],
        ],
    ]);

    $service = new class($integration) extends WebDavMediaService
    {
        protected function listWebDavDirectory(string $path): array
        {
            if ($path === '/movies') {
                return [
                    ['name' => 'Test.Movie.2024.mkv', 'path' => '/movies/Test.Movie.2024.mkv', 'isDirectory' => false, 'size' => 1234],
                ];
            }

            if ($path === '/tvshows') {
                return [
                    ['name' => 'Breaking Bad', 'path' => '/tvshows/Breaking Bad', 'isDirectory' => true, 'size' => null],
                ];
            }

            return [];
        }
    };

    $movies = $service->fetchMovies();
    expect($movies)->toHaveCount(1);
    expect($movies->first()['Genres'])->toBe(['Action']);

    $series = $service->fetchSeries();
    expect($series)->toHaveCount(1);
    expect($series->first()['Genres'])->toBe(['Drama']);
});

it('hands each sync to the worker, which locks it per integration for the sync timeout', function () {
    $integrations = collect(['NAS One', 'NAS Two'])->map(fn (string $name): MediaServerIntegration => MediaServerIntegration::create([
        'name' => $name,
        'type' => 'webdav',
        'host' => 'nas.local',
        'port' => 5005,
        'ssl' => false,
        'enabled' => true,
        'user_id' => $this->user->id,
        'local_media_paths' => [['name' => 'Movies', 'path' => '/movies', 'type' => 'movies']],
    ]));

    // Creating an integration runs its first sync
    $syncs = collect(app(RustWorker::class)->pushed)->where('job', 'media-server.sync')->values();

    expect(new SyncMediaServer(integrationId: 1))->not->toBeInstanceOf(ShouldQueue::class)
        ->and($syncs)->toHaveCount(2)
        ->and($syncs->pluck('data.options.integration_id')->all())->toBe($integrations->pluck('id')->all())
        ->and($syncs->pluck('data.timeout')->unique()->all())->toBe([7200]);
});

it('prevents duplicate series via unique database constraint', function () {
    $playlist = Playlist::factory()->create(['user_id' => $this->user->id]);

    $series = Series::create([
        'name' => 'Test Series',
        'playlist_id' => $playlist->id,
        'source_series_id' => 12345,
        'user_id' => $this->user->id,
        'import_batch_no' => 'batch-1',
    ]);

    expect($series->exists)->toBeTrue();

    // Attempting to create a second series with the same playlist_id + source_series_id should fail
    expect(fn () => Series::create([
        'name' => 'Test Series Duplicate',
        'playlist_id' => $playlist->id,
        'source_series_id' => 12345,
        'user_id' => $this->user->id,
        'import_batch_no' => 'batch-2',
    ]))->toThrow(QueryException::class);
});

it('allows different source_series_id values on the same playlist', function () {
    $playlist = Playlist::factory()->create(['user_id' => $this->user->id]);

    $series1 = Series::create([
        'name' => 'Series One',
        'playlist_id' => $playlist->id,
        'source_series_id' => 11111,
        'user_id' => $this->user->id,
        'import_batch_no' => 'batch-1',
    ]);

    $series2 = Series::create([
        'name' => 'Series Two',
        'playlist_id' => $playlist->id,
        'source_series_id' => 22222,
        'user_id' => $this->user->id,
        'import_batch_no' => 'batch-1',
    ]);

    expect($series1->exists)->toBeTrue();
    expect($series2->exists)->toBeTrue();
    expect(Series::where('playlist_id', $playlist->id)->count())->toBe(2);
});
