<?php

use App\Models\Channel;
use App\Models\Episode;
use App\Models\Group;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\PlaylistAuth;
use App\Models\Season;
use App\Models\Series;
use App\Models\User;
use App\Services\MediaServerService;
use App\Support\ReleaseDate;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Http\Client\Request;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Queue;

uses(RefreshDatabase::class);

beforeEach(function () {
    Queue::fake();
    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->create();
    $auth = PlaylistAuth::create([
        'name' => 'Formats',
        'username' => 'formats_user',
        'password' => 'formats_pass',
        'enabled' => true,
        'user_id' => $this->user->id,
    ]);
    $this->playlist->playlistAuths()->attach($auth);

    $this->integration = MediaServerIntegration::create([
        'name' => 'Jellyfin',
        'type' => 'jellyfin',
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

    $this->series = Series::factory()->for($this->playlist)->create([
        'user_id' => $this->user->id,
        'enabled' => true,
        'release_date' => '1999-09-22T00:00:00.0000000Z',
        'metadata' => [],
        'last_modified' => now(),
    ]);
    $this->season = Season::factory()->create([
        'series_id' => $this->series->id,
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'season_number' => 1,
        'cover_big' => null,
    ]);
});

function formatsApi(string $action, array $params = []): string
{
    return route('xtream.api.player').'?'.http_build_query([
        'username' => 'formats_user', 'password' => 'formats_pass', 'action' => $action, ...$params,
    ]);
}

function formatsEpisode(object $test, array $attributes): Episode
{
    return Episode::factory()->create([
        'user_id' => $test->user->id,
        'playlist_id' => $test->playlist->id,
        'series_id' => $test->series->id,
        'season_id' => $test->season->id,
        'season' => 1,
        'enabled' => true,
        ...$attributes,
    ]);
}

it('normalizes only ISO timestamps', function (mixed $value, mixed $expected) {
    expect(ReleaseDate::normalize($value))->toBe($expected);
})->with([
    ['2018-12-06T00:00:00.0000000Z', '2018-12-06'],
    ['2018-12-06T23:30:00-05:00', '2018-12-06'],
    ['0001-01-01T00:00:00.0000000Z', null],
    ['2018-12-06', '2018-12-06'],
    ['2018', '2018'],
    [2018, 2018],
    ['', ''],
    [null, null],
]);

it('requests DateCreated and ProviderIds for Jellyfin episodes', function () {
    Http::preventStrayRequests();
    Http::fake(['http://10.0.0.2:8096/*' => Http::response(['Items' => []])]);

    MediaServerService::make($this->integration)->fetchEpisodes('s1', 'season1');

    Http::assertSent(fn (Request $request): bool => str_contains($request->url(), '/Shows/s1/Episodes')
        && str_contains($request['Fields'] ?? '', 'DateCreated')
        && str_contains($request['Fields'] ?? '', 'ProviderIds'));
});

it('returns string timestamps and plain dates for already synced episodes', function () {
    $undated = formatsEpisode($this, [
        'episode_num' => 1,
        'added' => null,
        'info' => ['release_date' => '1999-09-22T00:00:00.0000000Z', 'movie_image' => 'http://server/one.jpg'],
    ]);
    formatsEpisode($this, ['episode_num' => 2, 'added' => '1640995200', 'info' => []]);

    $this->getJson(formatsApi('get_series_info', ['series_id' => $this->series->id]))
        ->assertOk()
        ->assertJsonPath('info.releaseDate', '1999-09-22')
        ->assertJsonPath('episodes.1.0.added', (string) $undated->created_at->timestamp)
        ->assertJsonPath('episodes.1.0.info.release_date', '1999-09-22')
        ->assertJsonPath('episodes.1.0.info.cover_big', 'http://server/one.jpg')
        ->assertJsonPath('episodes.1.1.added', '1640995200')
        // Art must not carry over from the previous episode.
        ->assertJsonPath('episodes.1.1.info.movie_image', null)
        ->assertJsonPath('episodes.1.1.info.cover_big', null);

    $this->getJson(formatsApi('get_series'))->assertOk()->assertJsonPath('0.releaseDate', '1999-09-22');
});

it('returns the TMDB id and plain dates for already synced movies', function () {
    $channel = Channel::factory()->for($this->playlist)->for(Group::factory()->for($this->user))->create([
        'user_id' => $this->user->id,
        'enabled' => true,
        'is_vod' => true,
        'year' => 2018,
        'tmdb_id' => 546630,
        'last_metadata_fetch' => now(),
        'info' => ['release_date' => '2018-12-06T00:00:00.0000000Z'],
    ]);

    $streams = json_decode($this->get(formatsApi('get_vod_streams'))->streamedContent(), true);
    expect($streams[0]['tmdb'])->toBe('546630')->and($streams[0]['tmdb_id'])->toBe(546630);

    $this->getJson(formatsApi('get_vod_info', ['vod_id' => $channel->id]))
        ->assertOk()
        ->assertJsonPath('info.tmdb_id', 546630)
        ->assertJsonPath('info.release_date', '2018-12-06')
        ->assertJsonPath('info.releasedate', '2018-12-06');
});
