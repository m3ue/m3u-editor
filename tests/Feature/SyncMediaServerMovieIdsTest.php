<?php

use App\Jobs\SyncMediaServer;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\User;
use App\Services\MediaServerService;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Http\Client\Request;
use Illuminate\Support\Facades\Http;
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

    $this->job = new SyncMediaServer($this->integration->id);
    (new ReflectionProperty($this->job, 'batchNo'))->setValue($this->job, 'batch-1');
});

it('requests ProviderIds in the movie list Fields', function () {
    Http::preventStrayRequests();
    Http::fake([
        'http://10.0.0.2:8096/*' => Http::response(['Items' => [], 'TotalRecordCount' => 0]),
    ]);

    $service = MediaServerService::make($this->integration);
    $service->fetchMovies();

    Http::assertSent(function (Request $request): bool {
        return str_contains($request->url(), '/Items')
            && str_contains($request['Fields'] ?? '', 'ProviderIds');
    });
});

it('requests Plex movie GUIDs so ProviderIds carry tmdb/tvdb/imdb ids', function () {
    $this->integration->update(['type' => 'plex', 'port' => 32400]);

    Http::preventStrayRequests();
    Http::fake([
        'http://10.0.0.2:32400/library/sections' => Http::response(['MediaContainer' => ['Directory' => [
            ['key' => '1', 'type' => 'movie', 'title' => 'Movies'],
        ]]]),
        'http://10.0.0.2:32400/library/sections/1/all*' => Http::response(['MediaContainer' => ['Metadata' => [[
            'ratingKey' => '42',
            'title' => 'The Matrix',
            'type' => 'movie',
            'Guid' => [['id' => 'tmdb://603'], ['id' => 'imdb://tt0133093']],
        ]]]]),
    ]);

    $movies = MediaServerService::make($this->integration->refresh())->fetchMovies();

    Http::assertSent(fn (Request $request): bool => str_contains($request->url(), '/library/sections/1/all')
        && ($request['includeGuids'] ?? null) == 1);

    expect($movies->first()['ProviderIds'])->toMatchArray(['Tmdb' => '603', 'Imdb' => 'tt0133093']);
});
