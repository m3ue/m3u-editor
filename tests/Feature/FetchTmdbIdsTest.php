<?php

use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Jobs\FetchTmdbIds;
use App\Models\Category;
use App\Models\Channel;
use App\Models\Episode;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\Season;
use App\Models\Series;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use App\Services\TmdbService;
use App\Settings\GeneralSettings;
use App\Support\TmdbEnrichment;
use Illuminate\Cache\ArrayStore;
use Illuminate\Cache\Repository;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\Event;
use Illuminate\Support\Facades\Http;
use Tests\Support\InlineFetchTmdbIds;

uses(RefreshDatabase::class);

function mockTmdbSettings(bool $autoCreateGroups = false): void
{
    test()->mock(GeneralSettings::class, function ($mock) use ($autoCreateGroups) {
        $mock->shouldReceive('getAttribute')->with('tmdb_api_key')->andReturn('fake-api-key');
        $mock->shouldReceive('getAttribute')->with('tmdb_language')->andReturn('en-US');
        $mock->shouldReceive('getAttribute')->with('tmdb_rate_limit')->andReturn(40);
        $mock->shouldReceive('getAttribute')->with('tmdb_confidence_threshold')->andReturn(80);
        $mock->shouldReceive('getAttribute')->with('tmdb_auto_create_groups')->andReturn($autoCreateGroups);
        $mock->tmdb_api_key = 'fake-api-key';
        $mock->tmdb_language = 'en-US';
        $mock->tmdb_rate_limit = 40;
        $mock->tmdb_confidence_threshold = 80;
        $mock->tmdb_auto_create_groups = $autoCreateGroups;
    });
}

beforeEach(function () {
    Event::fake();
    Cache::swap(new Repository(new ArrayStore));

    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->create(['user_id' => $this->user->id]);

    // Mock TMDB settings without saving to avoid missing properties error
    mockTmdbSettings();
});

it('does not re-fetch an already enriched title for the new certification sentinels in the bulk job', function () {
    $tmdbCalls = 0;
    Http::fake(function () use (&$tmdbCalls) {
        $tmdbCalls++;

        return Http::response([], 500);
    });

    // Enriched before tmdb_certification / content_rating / networks existed.
    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'title' => 'The Matrix',
        'tmdb_id' => 603,
        'info' => [
            'tmdb_id' => 603,
            'plot' => 'TMDB plot.',
            'cover_big' => 'https://image.tmdb.org/t/p/w500/matrix.jpg',
            'genre' => 'Action, Science Fiction',
            'related_tmdb' => [],
        ],
    ]);
    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'Breaking Bad',
        'plot' => 'TMDB plot.',
        'cover' => 'https://image.tmdb.org/t/p/w500/bb.jpg',
        'genre' => 'Drama, Crime',
        'tmdb_id' => 1396,
        'metadata' => ['tmdb_id' => 1396, 'related_tmdb' => []],
    ]);

    (new TestableFetchTmdbIds(
        vodChannelIds: [$channel->id],
        seriesIds: [$series->id],
        overwriteExisting: false,
        user: $this->user,
    ))->handle(app(TmdbService::class));

    expect($tmdbCalls)->toBe(0)
        ->and($channel->refresh()->info)->not->toHaveKey('tmdb_certification')
        ->and($series->refresh()->metadata)->not->toHaveKey('networks');
});

it('can fetch TMDB ID for a VOD channel', function () {
    Http::fake([
        'https://api.themoviedb.org/3/search/movie*' => Http::response([
            'results' => [
                [
                    'id' => 603,
                    'title' => 'The Matrix',
                    'release_date' => '1999-03-30',
                    'popularity' => 85.5,
                ],
            ],
        ], 200),
        'https://api.themoviedb.org/3/movie/603/external_ids*' => Http::response([
            'imdb_id' => 'tt0133093',
        ], 200),
        'https://api.themoviedb.org/3/movie/603*' => Http::response([
            'id' => 603,
            'title' => 'The Matrix',
            'overview' => 'A computer hacker learns about the true nature of reality.',
            'poster_path' => '/matrix.jpg',
        ], 200),
    ]);

    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'title' => 'The Matrix',
        'year' => 1999,
        'info' => [],
    ]);

    $job = new TestableFetchTmdbIds(
        vodChannelIds: [$channel->id],
        seriesIds: null,
        overwriteExisting: false,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $channel->refresh();

    expect($channel->info['tmdb_id'])->toBe(603)
        ->and($channel->info['imdb_id'])->toBe('tt0133093');
});

it('can fetch TMDB and TVDB IDs for a series', function () {
    Http::fake([
        'https://api.themoviedb.org/3/search/tv*' => Http::response([
            'results' => [
                [
                    'id' => 4592,
                    'name' => 'ALF',
                    'first_air_date' => '1986-09-22',
                    'popularity' => 45.2,
                ],
            ],
        ], 200),
        'https://api.themoviedb.org/3/tv/4592/external_ids*' => Http::response([
            'tvdb_id' => 78020,
            'imdb_id' => 'tt0090390',
        ], 200),
        'https://api.themoviedb.org/3/tv/4592*' => Http::response([
            'id' => 4592,
            'name' => 'ALF',
            'overview' => 'An alien lifestyle.',
            'poster_path' => '/alf.jpg',
        ], 200),
    ]);

    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'ALF',
        'release_date' => '1986-09-22',
        'metadata' => [],
    ]);

    $job = new TestableFetchTmdbIds(
        vodChannelIds: null,
        seriesIds: [$series->id],
        overwriteExisting: false,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $series->refresh();

    expect($series->metadata['tmdb_id'])->toBe(4592)
        ->and($series->metadata['tvdb_id'])->toBe(78020)
        ->and($series->metadata['imdb_id'])->toBe('tt0090390');
});

it('refreshes series rating from TMDB when overwrite is true and metadata already populated', function () {
    Http::fake([
        'https://api.themoviedb.org/3/search/tv*' => Http::response([
            'results' => [
                [
                    'id' => 4592,
                    'name' => 'ALF',
                    'first_air_date' => '1986-09-22',
                    'popularity' => 45.2,
                ],
            ],
        ], 200),
        'https://api.themoviedb.org/3/tv/4592*' => Http::response([
            'id' => 4592,
            'name' => 'ALF',
            'overview' => 'An alien lifestyle.',
            'poster_path' => '/alf.jpg',
            'vote_average' => 7.1,
        ], 200),
    ]);

    // Fixture deliberately has hasMetadata=true (plot + cover both set) and a stale
    // rating of 10.0 - only overwriteExisting can refresh the rating in this state.
    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'ALF',
        'release_date' => '1986-09-22',
        'tmdb_id' => 4592,
        'plot' => 'Existing plot from prior fetch.',
        'cover' => 'https://image.tmdb.org/t/p/w500/alf.jpg',
        'genre' => null, // Avoid the skip-branch genre re-enrichment side path
        'rating' => 10.0, // Implausible provider/stale TMDB rating
        'metadata' => ['tmdb_id' => 4592],
    ]);

    $job = new TestableFetchTmdbIds(
        vodChannelIds: null,
        seriesIds: [$series->id],
        overwriteExisting: true,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $series->refresh();

    expect((float) $series->rating)->toBe(7.1);
});

it('preserves existing series rating when overwrite is false even if metadata is populated', function () {
    Http::fake([
        'https://api.themoviedb.org/3/search/tv*' => Http::response([
            'results' => [
                [
                    'id' => 4592,
                    'name' => 'ALF',
                    'first_air_date' => '1986-09-22',
                    'popularity' => 45.2,
                ],
            ],
        ], 200),
        'https://api.themoviedb.org/3/tv/4592*' => Http::response([
            'id' => 4592,
            'name' => 'ALF',
            'overview' => 'An alien lifestyle.',
            'vote_average' => 7.1,
        ], 200),
    ]);

    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'ALF',
        'release_date' => '1986-09-22',
        'tmdb_id' => 4592,
        'plot' => 'Existing plot from prior fetch.',
        'cover' => 'https://image.tmdb.org/t/p/w500/alf.jpg',
        'genre' => null,
        'rating' => 10.0,
        'metadata' => ['tmdb_id' => 4592],
    ]);

    $job = new TestableFetchTmdbIds(
        vodChannelIds: null,
        seriesIds: [$series->id],
        overwriteExisting: false,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $series->refresh();

    // Regression guard: skip branch runs because hasMetadata=true and !overwrite,
    // so the stale rating must be preserved.
    expect((float) $series->rating)->toBe(10.0);
});

it('persists Series vote_count alongside rating', function () {
    Http::fake([
        'https://api.themoviedb.org/3/search/tv*' => Http::response([
            'results' => [
                [
                    'id' => 4592,
                    'name' => 'ALF',
                    'first_air_date' => '1986-09-22',
                    'popularity' => 45.2,
                ],
            ],
        ], 200),
        'https://api.themoviedb.org/3/tv/4592*' => Http::response([
            'id' => 4592,
            'name' => 'ALF',
            'overview' => 'An alien lifestyle.',
            'poster_path' => '/alf.jpg',
            'vote_average' => 7.5,
            'vote_count' => 200,
        ], 200),
    ]);

    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'ALF',
        'release_date' => '1986-09-22',
        'tmdb_id' => 4592,
        'plot' => 'An alien lifestyle.',
        'cover' => 'https://image.tmdb.org/t/p/w500/alf.jpg',
        'genre' => null,
        'metadata' => ['tmdb_id' => 4592],
    ]);

    $job = new TestableFetchTmdbIds(
        vodChannelIds: null,
        seriesIds: [$series->id],
        overwriteExisting: true,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $series->refresh();

    expect($series->metadata['vote_count'])->toBe(200);
    expect((float) $series->rating)->toBe(7.5);
});

it('skips items that already have IDs and metadata when overwrite is false', function () {
    Http::fake([
        'https://api.themoviedb.org/3/search/movie*' => Http::response([
            'results' => [
                [
                    'id' => 999,
                    'title' => 'Different Movie',
                    'release_date' => '2020-01-01',
                    'popularity' => 50.0,
                ],
            ],
        ], 200),
    ]);

    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'title' => 'The Matrix',
        'tmdb_id' => 603, // Already has ID
        'info' => [
            'tmdb_id' => 603,
            'plot' => 'A computer hacker learns about the true nature of reality.',
            'cover_big' => 'https://image.tmdb.org/t/p/w500/matrix.jpg',
        ], // Already has ID and metadata
    ]);

    $job = new TestableFetchTmdbIds(
        vodChannelIds: [$channel->id],
        seriesIds: null,
        overwriteExisting: false,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $channel->refresh();

    // Should still have original ID, not updated (skipped because metadata exists)
    expect($channel->tmdb_id)->toBe(603);
});

it('processes items with IDs but missing metadata to populate them', function () {
    Http::fake([
        'https://api.themoviedb.org/3/movie/603/external_ids*' => Http::response([
            'imdb_id' => 'tt0133093',
        ], 200),
        'https://api.themoviedb.org/3/movie/603*' => Http::response([
            'id' => 603,
            'imdb_id' => 'tt0133093',
            'title' => 'The Matrix',
            'overview' => 'A computer hacker learns about the true nature of reality.',
            'poster_path' => '/matrix.jpg',
            'backdrop_path' => '/matrix_backdrop.jpg',
            'release_date' => '1999-03-30',
            'genres' => [
                ['name' => 'Action'],
                ['name' => 'Sci-Fi'],
            ],
            'credits' => [
                'cast' => [
                    ['name' => 'Keanu Reeves'],
                    ['name' => 'Laurence Fishburne'],
                ],
                'crew' => [
                    ['name' => 'Lana Wachowski', 'job' => 'Director'],
                ],
            ],
            'videos' => [
                'results' => [
                    ['site' => 'YouTube', 'type' => 'Trailer', 'key' => 'abc123'],
                ],
            ],
        ], 200),
    ]);

    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'title' => 'The Matrix',
        'tmdb_id' => 603, // Has ID but missing metadata
        'logo' => '', // Empty logo (local media)
        'logo_internal' => '', // Empty logo_internal (local media)
        'info' => [
            'tmdb_id' => 603,
            'genre' => 'Uncategorized',
            // plot and cover_big are empty - metadata should be fetched
        ],
    ]);

    $job = new TestableFetchTmdbIds(
        vodChannelIds: [$channel->id],
        seriesIds: null,
        overwriteExisting: false,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $channel->refresh();

    // Should have metadata populated now
    expect($channel->tmdb_id)->toBe(603)
        ->and($channel->imdb_id)->toBe('tt0133093')
        ->and($channel->info['plot'])->toBe('A computer hacker learns about the true nature of reality.')
        ->and($channel->info['cover_big'])->toBe('https://image.tmdb.org/t/p/w500/matrix.jpg')
        ->and($channel->info['genre'])->toBe('Action, Sci-Fi')
        ->and($channel->info['cast'])->toContain('Keanu Reeves')
        ->and($channel->logo)->toBe('https://image.tmdb.org/t/p/w500/matrix.jpg')
        ->and($channel->logo_internal)->toBe('https://image.tmdb.org/t/p/w500/matrix.jpg')
        ->and($channel->last_metadata_fetch)->not->toBeNull();
});

it('overwrites existing IDs when overwrite is true', function () {
    Http::fake([
        'https://api.themoviedb.org/3/search/movie*' => Http::response([
            'results' => [
                [
                    'id' => 603,
                    'title' => 'The Matrix',
                    'release_date' => '1999-03-30',
                    'popularity' => 85.5,
                ],
            ],
        ], 200),
        'https://api.themoviedb.org/3/movie/603/external_ids*' => Http::response([
            'imdb_id' => 'tt0133093',
        ], 200),
        'https://api.themoviedb.org/3/movie/603*' => Http::response([
            'id' => 603,
            'title' => 'The Matrix',
            'overview' => 'A computer hacker learns about the true nature of reality.',
        ], 200),
    ]);

    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'title' => 'The Matrix',
        'year' => 1999,
        'info' => ['tmdb_id' => 999], // Has wrong ID
    ]);

    $job = new TestableFetchTmdbIds(
        vodChannelIds: [$channel->id],
        seriesIds: null,
        overwriteExisting: true,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $channel->refresh();

    // Should be updated with correct ID
    expect($channel->info['tmdb_id'])->toBe(603);
});

it('keeps the existing correct tmdb_id when overwrite search finds no confident match (issue #1647)', function () {
    Http::fake([
        // Overwrite's re-search finds nothing confident for this title.
        'https://api.themoviedb.org/3/search/movie*' => Http::response(['results' => []], 200),
        'https://api.themoviedb.org/3/movie/424/external_ids*' => Http::response([
            'imdb_id' => 'tt0108052',
        ], 200),
        'https://api.themoviedb.org/3/movie/424*' => Http::response([
            'id' => 424,
            'title' => "Schindler's List",
            'overview' => 'In German-occupied Poland...',
            'release_date' => '1993-12-15',
        ], 200),
    ]);

    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'title' => "Schindler's List",
        'tmdb_id' => 424, // Already correct
        'year' => null, // Missing metadata the user wants refreshed
    ]);

    $job = new TestableFetchTmdbIds(
        vodChannelIds: [$channel->id],
        seriesIds: null,
        overwriteExisting: true,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $channel->refresh();

    // The known-good ID must survive a failed overwrite re-search, and metadata should
    // still get populated from it - not discarded in favor of reporting "not found".
    expect($channel->tmdb_id)->toBe(424)
        ->and($channel->info['tmdb_search_failed'] ?? false)->toBeFalse()
        ->and($channel->info['plot'])->toBe('In German-occupied Poland...');
});

it('refreshes VOD rating from TMDB when overwrite is true and metadata already populated', function () {
    Http::fake([
        'https://api.themoviedb.org/3/search/movie*' => Http::response([
            'results' => [
                [
                    'id' => 603,
                    'title' => 'The Matrix',
                    'release_date' => '1999-03-30',
                    'popularity' => 85.5,
                ],
            ],
        ], 200),
        'https://api.themoviedb.org/3/movie/603*' => Http::response([
            'id' => 603,
            'title' => 'The Matrix',
            'overview' => 'A computer hacker learns about the true nature of reality.',
            'poster_path' => '/matrix.jpg',
            'vote_average' => 6.5,
            'genres' => [
                ['name' => 'Action'],
                ['name' => 'Sci-Fi'],
            ],
        ], 200),
    ]);

    // Fixture deliberately has hasMetadata=true (plot + cover_big both set) and a stale
    // rating of 10.0 - this is the path where the top-level skip-bypass via
    // overwriteExisting is the only thing letting the rating get refreshed.
    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'title' => 'The Matrix',
        'year' => 1999,
        'group' => null, // Avoid the skip-branch genre re-enrichment side path
        'info' => [
            'tmdb_id' => 603,
            'plot' => 'Existing plot from prior fetch.',
            'cover_big' => 'https://image.tmdb.org/t/p/w500/matrix.jpg',
            'rating' => 10.0, // Implausible provider/stale TMDB rating
        ],
    ]);

    $job = new TestableFetchTmdbIds(
        vodChannelIds: [$channel->id],
        seriesIds: null,
        overwriteExisting: true,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $channel->refresh();

    expect($channel->info['rating'])->toBe(6.5);
});

it('preserves existing VOD rating when overwrite is false even if metadata is populated', function () {
    Http::fake([
        'https://api.themoviedb.org/3/search/movie*' => Http::response([
            'results' => [
                [
                    'id' => 603,
                    'title' => 'The Matrix',
                    'release_date' => '1999-03-30',
                    'popularity' => 85.5,
                ],
            ],
        ], 200),
        'https://api.themoviedb.org/3/movie/603*' => Http::response([
            'id' => 603,
            'title' => 'The Matrix',
            'overview' => 'A computer hacker learns about the true nature of reality.',
            'vote_average' => 6.5,
        ], 200),
    ]);

    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'title' => 'The Matrix',
        'year' => 1999,
        'group' => null,
        'info' => [
            'tmdb_id' => 603,
            'plot' => 'Existing plot from prior fetch.',
            'cover_big' => 'https://image.tmdb.org/t/p/w500/matrix.jpg',
            'rating' => 10.0,
        ],
    ]);

    $job = new TestableFetchTmdbIds(
        vodChannelIds: [$channel->id],
        seriesIds: null,
        overwriteExisting: false,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $channel->refresh();

    // Regression guard: skip branch runs because hasMetadata=true and !overwrite,
    // so the stale rating must be preserved. (10.0 round-trips through JSON as int 10.)
    expect($channel->info['rating'])->toEqual(10.0);
});

it('persists VOD vote_count alongside rating', function () {
    Http::fake([
        'https://api.themoviedb.org/3/search/movie*' => Http::response([
            'results' => [
                [
                    'id' => 603,
                    'title' => 'The Matrix',
                    'release_date' => '1999-03-30',
                    'popularity' => 85.5,
                ],
            ],
        ], 200),
        'https://api.themoviedb.org/3/movie/603*' => Http::response([
            'id' => 603,
            'title' => 'The Matrix',
            'overview' => 'A computer hacker learns about the true nature of reality.',
            'poster_path' => '/matrix.jpg',
            'vote_average' => 7.0,
            'vote_count' => 150,
        ], 200),
    ]);

    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'title' => 'The Matrix',
        'year' => 1999,
        'group' => null,
        'info' => [
            'tmdb_id' => 603,
            'plot' => 'A computer hacker learns about the true nature of reality.',
            'cover_big' => 'https://image.tmdb.org/t/p/w500/matrix.jpg',
        ],
    ]);

    $job = new TestableFetchTmdbIds(
        vodChannelIds: [$channel->id],
        seriesIds: null,
        overwriteExisting: true,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $channel->refresh();

    expect($channel->info['vote_count'])->toBe(150);
    expect($channel->info['rating'])->toEqual(7.0);
});

it('does not set vote_count when TMDB response omits it (0 is a valid vote count)', function () {
    Http::fake([
        'https://api.themoviedb.org/3/search/movie*' => Http::response([
            'results' => [
                [
                    'id' => 603,
                    'title' => 'The Matrix',
                    'release_date' => '1999-03-30',
                    'popularity' => 85.5,
                ],
            ],
        ], 200),
        'https://api.themoviedb.org/3/movie/603*' => Http::response([
            'id' => 603,
            'title' => 'The Matrix',
            'overview' => 'A computer hacker learns about the true nature of reality.',
            'poster_path' => '/matrix.jpg',
            'vote_average' => 6.0,
            // Deliberately no vote_count key
        ], 200),
    ]);

    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'title' => 'The Matrix',
        'year' => 1999,
        'group' => null,
        'info' => [
            'tmdb_id' => 603,
            'plot' => 'A computer hacker learns about the true nature of reality.',
            'cover_big' => 'https://image.tmdb.org/t/p/w500/matrix.jpg',
        ],
    ]);

    $job = new TestableFetchTmdbIds(
        vodChannelIds: [$channel->id],
        seriesIds: null,
        overwriteExisting: true,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $channel->refresh();

    // isset returns false for null but we want to verify the key is absent entirely
    expect(array_key_exists('vote_count', $channel->info))->toBeFalse();
});

it('handles items with no match gracefully', function () {
    Http::fake([
        'https://api.themoviedb.org/3/search/movie*' => Http::response([
            'results' => [],
        ], 200),
    ]);

    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'title' => 'Some Nonexistent Movie XYZ123',
        'info' => [],
    ]);

    $job = new TestableFetchTmdbIds(
        vodChannelIds: [$channel->id],
        seriesIds: null,
        overwriteExisting: false,
        user: $this->user,
    );

    // Should not throw an exception
    $job->handle(app(TmdbService::class));

    $channel->refresh();

    // Should not have any ID set
    expect($channel->info)->not->toHaveKey('tmdb_id');
});

it('hands a large lookup of every playlist to the Rust worker as one run of ids', function () {
    $channels = Channel::factory()
        ->count(5)
        ->create([
            'playlist_id' => $this->playlist->id,
            'user_id' => $this->user->id,
            'is_vod' => true,
            'enabled' => true,
            'info' => [],
        ]);

    Bus::fake();
    $worker = app(RustWorker::class);

    $job = new FetchTmdbIds(
        allVodPlaylists: true,
        overwriteExisting: false,
        user: $this->user,
    );

    $job->batchChunkSize = 2;

    $job->handle(app(TmdbService::class));

    expect($worker->pushed)->toHaveCount(1)
        ->and($worker->pushed[0]['job'])->toBe('playlist.fetch-tmdb-ids')
        ->and($worker->pushed[0]['data']['options']['channel_ids'])->toBe($channels->pluck('id')->sort()->values()->all())
        ->and($worker->pushed[0]['data']['options']['series_ids'])->toBe([])
        ->and($worker->pushed[0]['data']['context']['batched'])->toBeTrue()
        ->and($worker->pushed[0]['data']['context']['vod_playlist_ids'])->toBe([$this->playlist->id]);
});

it('does not overwrite VOD group when already set, but populates genre on first fetch', function () {
    Http::fake([
        'https://api.themoviedb.org/3/movie/603/external_ids*' => Http::response([
            'imdb_id' => 'tt0133093',
        ], 200),
        'https://api.themoviedb.org/3/movie/603*' => Http::response([
            'id' => 603,
            'title' => 'The Matrix',
            'overview' => 'A computer hacker learns about the true nature of reality.',
            'poster_path' => '/matrix.jpg',
            'genres' => [
                ['name' => 'Action'],
                ['name' => 'Sci-Fi'],
            ],
        ], 200),
    ]);

    $libraryGroup = Group::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'Movies',
        'name_internal' => 'Movies',
        'type' => 'vod',
    ]);

    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'title' => 'The Matrix',
        'tmdb_id' => 603,
        'group' => 'Movies',
        'group_internal' => 'Movies',
        'group_id' => $libraryGroup->id,
        'last_metadata_fetch' => null, // Never enriched by TMDB
        'info' => ['tmdb_id' => 603],
    ]);

    $job = new TestableFetchTmdbIds(
        vodChannelIds: [$channel->id],
        seriesIds: null,
        overwriteExisting: false,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $channel->refresh();

    // Group should remain unchanged (already a non-Uncategorized value)
    expect($channel->group)->toBe('Movies')
        ->and($channel->group_internal)->toBe('Movies')
        ->and($channel->info['genre'])->toContain('Action');
});

it('does not overwrite series category when already set, but populates genre on first fetch', function () {
    Http::fake([
        'https://api.themoviedb.org/3/search/tv*' => Http::response([
            'results' => [
                [
                    'id' => 1396,
                    'name' => 'Breaking Bad',
                    'first_air_date' => '2008-01-20',
                    'popularity' => 95.0,
                ],
            ],
        ], 200),
        'https://api.themoviedb.org/3/tv/1396/external_ids*' => Http::response([
            'tvdb_id' => 81189,
            'imdb_id' => 'tt0903747',
        ], 200),
        'https://api.themoviedb.org/3/tv/1396*' => Http::response([
            'id' => 1396,
            'name' => 'Breaking Bad',
            'overview' => 'A high school chemistry teacher turned drug lord.',
            'poster_path' => '/breakingbad.jpg',
            'genres' => [
                ['name' => 'Drama'],
                ['name' => 'Crime'],
            ],
            'first_air_date' => '2008-01-20',
        ], 200),
    ]);

    $libraryCategory = Category::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'TV Shows',
        'name_internal' => 'TV Shows',
    ]);

    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'Breaking Bad',
        'category_id' => $libraryCategory->id,
        'source_category_id' => $libraryCategory->id,
        'metadata' => [],
        'genre' => null, // No genre yet, should be populated from TMDB
        'last_metadata_fetch' => null, // Never enriched by TMDB
    ]);

    $job = new TestableFetchTmdbIds(
        vodChannelIds: null,
        seriesIds: [$series->id],
        overwriteExisting: false,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $series->refresh();

    // Category should remain unchanged (already a non-Uncategorized value)
    $updatedCategory = Category::find($series->category_id);
    expect($updatedCategory)->not->toBeNull()
        ->and($updatedCategory->name)->toBe('TV Shows')
        ->and($series->genre)->toContain('Drama');
});

it('enriches episodes when series has complete metadata but episodes lack tmdb_id', function () {
    Http::fake([
        // getAllSeasons call
        'https://api.themoviedb.org/3/tv/224372?*' => Http::response([
            'seasons' => [
                ['season_number' => 1, 'episode_count' => 2],
            ],
        ], 200),
        // getSeasonDetails call
        'https://api.themoviedb.org/3/tv/224372/season/1*' => Http::response([
            'id' => 22437201,
            'season_number' => 1,
            'poster_path' => '/season1.jpg',
            'episodes' => [
                [
                    'id' => 4360857,
                    'episode_number' => 1,
                    'name' => 'The Hedge Knight',
                    'overview' => 'Dunk and Egg arrive at the tourney.',
                    'air_date' => '2025-04-06',
                    'still_path' => '/hedge_knight.jpg',
                    'vote_average' => 8.5,
                    'runtime' => 62,
                ],
                [
                    'id' => 5329379,
                    'episode_number' => 2,
                    'name' => 'Hard Salt Beef',
                    'overview' => 'Dunk faces the consequences.',
                    'air_date' => '2025-04-13',
                    'still_path' => '/hard_salt_beef.jpg',
                    'vote_average' => 8.2,
                    'runtime' => 58,
                ],
            ],
        ], 200),
    ]);

    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'A Knight of the Seven Kingdoms',
        'tmdb_id' => 224372,
        'plot' => 'A century before the events of Game of Thrones...',
        'cover' => 'https://image.tmdb.org/t/p/w500/poster.jpg',
        'last_metadata_fetch' => now()->subDay(),
        'metadata' => ['tmdb_id' => 224372],
    ]);

    $season = Season::factory()->create([
        'series_id' => $series->id,
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'season_number' => 1,
    ]);

    // Episodes with filename-based titles and no TMDB data
    $ep1 = Episode::factory()->create([
        'series_id' => $series->id,
        'season_id' => $season->id,
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'title' => 'The Hedge Knight WEBDL-1080p Proper',
        'season' => 1,
        'episode_num' => 1,
        'tmdb_id' => null,
        'cover' => null,
        'plot' => null,
        'info' => [],
    ]);

    $ep2 = Episode::factory()->create([
        'series_id' => $series->id,
        'season_id' => $season->id,
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'title' => 'Hard Salt Beef WEBDL-1080p',
        'season' => 1,
        'episode_num' => 2,
        'tmdb_id' => null,
        'cover' => null,
        'plot' => null,
        'info' => [],
    ]);

    $job = new TestableFetchTmdbIds(
        seriesIds: [$series->id],
        overwriteExisting: false,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $ep1->refresh();
    $ep2->refresh();

    // Episode titles should be updated from TMDB (stripping quality tags)
    expect($ep1->title)->toBe('The Hedge Knight')
        ->and($ep2->title)->toBe('Hard Salt Beef');

    // Dedicated tmdb_id column should be set
    expect($ep1->tmdb_id)->toBe(4360857)
        ->and($ep2->tmdb_id)->toBe(5329379);

    // Dedicated plot column should be set
    expect($ep1->plot)->toBe('Dunk and Egg arrive at the tourney.')
        ->and($ep2->plot)->toBe('Dunk faces the consequences.');

    // Cover should be set from TMDB still_path
    expect($ep1->cover)->toBe('https://image.tmdb.org/t/p/original/hedge_knight.jpg')
        ->and($ep2->cover)->toBe('https://image.tmdb.org/t/p/original/hard_salt_beef.jpg');

    // Info array should also contain the metadata
    expect($ep1->info['tmdb_id'])->toBe(4360857)
        ->and($ep1->info['movie_image'])->toBe('https://image.tmdb.org/t/p/original/hedge_knight.jpg')
        ->and($ep1->info['plot'])->toBe('Dunk and Egg arrive at the tourney.')
        ->and($ep1->info['releasedate'])->toBe('2025-04-06')
        ->and($ep1->info['rating'])->toBe(8.5)
        ->and($ep1->info['duration_secs'])->toBe(3720);
});

it('enriches episodes even when series is skipped due to complete metadata', function () {
    Http::fake([
        // getAllSeasons call
        'https://api.themoviedb.org/3/tv/1396?*' => Http::response([
            'seasons' => [
                ['season_number' => 1, 'episode_count' => 1],
            ],
        ], 200),
        // getSeasonDetails call
        'https://api.themoviedb.org/3/tv/1396/season/1*' => Http::response([
            'id' => 139601,
            'season_number' => 1,
            'poster_path' => '/bb_s1.jpg',
            'episodes' => [
                [
                    'id' => 62085,
                    'episode_number' => 1,
                    'name' => 'Pilot',
                    'overview' => 'Walter White begins his descent.',
                    'air_date' => '2008-01-20',
                    'still_path' => '/bb_pilot.jpg',
                    'vote_average' => 8.8,
                    'runtime' => 58,
                ],
            ],
        ], 200),
    ]);

    // Series with complete metadata (would normally be skipped entirely)
    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'Breaking Bad',
        'tmdb_id' => 1396,
        'plot' => 'A high school chemistry teacher turned drug lord.',
        'cover' => 'https://image.tmdb.org/t/p/w500/breakingbad.jpg',
        'last_metadata_fetch' => now()->subDay(),
        'metadata' => ['tmdb_id' => 1396],
    ]);

    $season = Season::factory()->create([
        'series_id' => $series->id,
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'season_number' => 1,
    ]);

    // Episode with no TMDB enrichment
    $episode = Episode::factory()->create([
        'series_id' => $series->id,
        'season_id' => $season->id,
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'title' => 'Episode 1',
        'season' => 1,
        'episode_num' => 1,
        'tmdb_id' => null,
        'cover' => null,
        'plot' => null,
        'info' => [],
    ]);

    $job = new TestableFetchTmdbIds(
        seriesIds: [$series->id],
        overwriteExisting: false,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $episode->refresh();
    $series->refresh();

    // Series metadata should remain unchanged (still skipped for re-processing)
    expect($series->tmdb_id)->toBe(1396)
        ->and($series->plot)->toBe('A high school chemistry teacher turned drug lord.');

    // But the episode should be enriched with TMDB data
    expect($episode->title)->toBe('Pilot')
        ->and($episode->tmdb_id)->toBe(62085)
        ->and($episode->plot)->toBe('Walter White begins his descent.')
        ->and($episode->cover)->toBe('https://image.tmdb.org/t/p/original/bb_pilot.jpg');
});

it('re-enriches series genre when it is a library name placeholder', function () {
    // This test requires auto_create_groups to be enabled
    mockTmdbSettings(true);

    Http::fake([
        'https://api.themoviedb.org/3/tv/1396?*' => Http::response([
            'id' => 1396,
            'name' => 'Breaking Bad',
            'genres' => [
                ['name' => 'Drama'],
                ['name' => 'Crime'],
            ],
            'seasons' => [],
        ], 200),
        // getSeasonDetails should not be called since there are no seasons with episodes needing enrichment
    ]);

    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'Breaking Bad',
        'tmdb_id' => 1396,
        'plot' => 'A high school chemistry teacher turned drug lord.',
        'cover' => 'https://image.tmdb.org/t/p/w500/breakingbad.jpg',
        'genre' => 'tv', // Library name placeholder — should be replaced
        'last_metadata_fetch' => now()->subDay(),
        'metadata' => ['tmdb_id' => 1396],
    ]);

    $libraryCategory = Category::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'tv',
        'name_internal' => 'tv',
    ]);
    $series->update(['category_id' => $libraryCategory->id]);

    $job = new TestableFetchTmdbIds(
        seriesIds: [$series->id],
        overwriteExisting: false,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $series->refresh();

    // Genre should be updated from 'tv' to TMDB genres
    expect($series->genre)->toContain('Drama')
        ->and($series->genre)->toContain('Crime');

    // Category should be updated to the primary TMDB genre
    $updatedCategory = Category::find($series->category_id);
    expect($updatedCategory->name)->toBe('Drama');
});

it('re-enriches VOD genre when it is a library name placeholder', function () {
    // This test requires auto_create_groups to be enabled
    mockTmdbSettings(true);

    Http::fake([
        'https://api.themoviedb.org/3/movie/603*' => Http::response([
            'id' => 603,
            'title' => 'The Matrix',
            'overview' => 'A computer hacker learns about the true nature of reality.',
            'poster_path' => '/matrix.jpg',
            'genres' => [
                ['name' => 'Action'],
                ['name' => 'Sci-Fi'],
            ],
        ], 200),
    ]);

    $libraryGroup = Group::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'Movies',
        'name_internal' => 'Movies',
        'type' => 'vod',
    ]);

    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'title' => 'The Matrix',
        'tmdb_id' => 603,
        'group' => 'Movies',
        'group_internal' => 'Movies',
        'group_id' => $libraryGroup->id,
        'last_metadata_fetch' => now()->subDay(),
        'info' => [
            'tmdb_id' => 603,
            'plot' => 'A computer hacker learns about the true nature of reality.',
            'cover_big' => 'https://image.tmdb.org/t/p/w500/matrix.jpg',
            'genre' => 'Movies', // Library name placeholder
        ],
    ]);

    $job = new TestableFetchTmdbIds(
        vodChannelIds: [$channel->id],
        seriesIds: null,
        overwriteExisting: false,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $channel->refresh();

    // Group should be updated from 'Movies' to TMDB primary genre
    $actionGroup = Group::where('name', 'Action')->where('playlist_id', $this->playlist->id)->first();
    expect($channel->group)->toBe('Action')
        ->and($channel->group_internal)->toBe('Action')
        ->and($channel->group_id)->toBe($actionGroup->id);

    // Info genre should be updated to TMDB genres
    expect($channel->info['genre'])->toContain('Action');
});

it('skips genre re-enrichment when genre is already a TMDB genre', function () {
    Http::fake([
        'https://api.themoviedb.org/3/tv/1396?*' => Http::response([
            'id' => 1396,
            'name' => 'Breaking Bad',
            'genres' => [
                ['name' => 'Drama'],
                ['name' => 'Crime'],
            ],
            'seasons' => [],
        ], 200),
    ]);

    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'Breaking Bad',
        'tmdb_id' => 1396,
        'plot' => 'A high school chemistry teacher turned drug lord.',
        'cover' => 'https://image.tmdb.org/t/p/w500/breakingbad.jpg',
        'genre' => 'Drama', // Single word but IS a valid TMDB genre — should NOT be replaced
        'last_metadata_fetch' => now()->subDay(),
        'metadata' => ['tmdb_id' => 1396],
    ]);

    $dramaCategory = Category::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'Drama',
        'name_internal' => 'Drama',
    ]);
    $series->update(['category_id' => $dramaCategory->id]);

    $job = new TestableFetchTmdbIds(
        seriesIds: [$series->id],
        overwriteExisting: false,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $series->refresh();

    // Genre should remain as 'Drama' (it's a valid TMDB genre, not a placeholder)
    expect($series->genre)->toBe('Drama')
        ->and($series->category_id)->toBe($dramaCategory->id);
});

it('skips episode enrichment when all episodes already have tmdb_id', function () {
    Http::fake();

    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'Breaking Bad',
        'tmdb_id' => 1396,
        'plot' => 'A high school chemistry teacher turned drug lord.',
        'cover' => 'https://image.tmdb.org/t/p/w500/breakingbad.jpg',
        'genre' => 'Drama, Crime',
        'last_metadata_fetch' => now()->subDay(),
        'metadata' => ['tmdb_id' => 1396],
    ]);

    $season = Season::factory()->create([
        'series_id' => $series->id,
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'season_number' => 1,
    ]);

    // Episode already enriched
    Episode::factory()->create([
        'series_id' => $series->id,
        'season_id' => $season->id,
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'title' => 'Pilot',
        'season' => 1,
        'episode_num' => 1,
        'tmdb_id' => 62085,
        'cover' => 'https://image.tmdb.org/t/p/original/bb_pilot.jpg',
        'plot' => 'Walter White begins his descent.',
    ]);

    $job = new TestableFetchTmdbIds(
        seriesIds: [$series->id],
        overwriteExisting: false,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    // No HTTP calls should have been made (series and episodes both skipped)
    Http::assertNothingSent();
});

it('does not create groups from TMDB genres when auto_create_groups is disabled', function () {
    Http::fake([
        'https://api.themoviedb.org/3/search/movie*' => Http::response([
            'results' => [
                [
                    'id' => 603,
                    'title' => 'The Matrix',
                    'release_date' => '1999-03-30',
                    'popularity' => 85.5,
                ],
            ],
        ], 200),
        'https://api.themoviedb.org/3/movie/603/external_ids*' => Http::response([
            'imdb_id' => 'tt0133093',
        ], 200),
        'https://api.themoviedb.org/3/movie/603*' => Http::response([
            'id' => 603,
            'title' => 'The Matrix',
            'overview' => 'A computer hacker learns about the true nature of reality.',
            'poster_path' => '/matrix.jpg',
            'genres' => [
                ['name' => 'Action'],
                ['name' => 'Sci-Fi'],
            ],
        ], 200),
    ]);

    $group = Group::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'Uncategorized',
    ]);

    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'group_id' => $group->id,
        'is_vod' => true,
        'title' => 'The Matrix',
        'year' => 1999,
        'group' => 'Uncategorized',
        'group_internal' => 'Uncategorized',
        'info' => [],
    ]);

    $groupCountBefore = Group::count();

    $job = new TestableFetchTmdbIds(
        vodChannelIds: [$channel->id],
        overwriteExisting: false,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $channel->refresh();

    // TMDB IDs should still be fetched
    expect($channel->tmdb_id)->toBe(603);

    // No new groups should have been created
    expect(Group::count())->toBe($groupCountBefore);

    // Channel group should remain unchanged
    expect($channel->group)->toBe('Uncategorized');
});

it('creates groups from TMDB genres when auto_create_groups is enabled', function () {
    // Override the mock to enable auto_create_groups
    mockTmdbSettings(true);

    Http::fake([
        'https://api.themoviedb.org/3/search/movie*' => Http::response([
            'results' => [
                [
                    'id' => 603,
                    'title' => 'The Matrix',
                    'release_date' => '1999-03-30',
                    'popularity' => 85.5,
                ],
            ],
        ], 200),
        'https://api.themoviedb.org/3/movie/603/external_ids*' => Http::response([
            'imdb_id' => 'tt0133093',
        ], 200),
        'https://api.themoviedb.org/3/movie/603*' => Http::response([
            'id' => 603,
            'title' => 'The Matrix',
            'overview' => 'A computer hacker learns about the true nature of reality.',
            'poster_path' => '/matrix.jpg',
            'genres' => [
                ['name' => 'Action'],
                ['name' => 'Sci-Fi'],
            ],
        ], 200),
    ]);

    $group = Group::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'Uncategorized',
    ]);

    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'group_id' => $group->id,
        'is_vod' => true,
        'title' => 'The Matrix',
        'year' => 1999,
        'group' => 'Uncategorized',
        'group_internal' => 'Uncategorized',
        'info' => [],
    ]);

    $job = new TestableFetchTmdbIds(
        vodChannelIds: [$channel->id],
        overwriteExisting: false,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $channel->refresh();

    // TMDB IDs should be fetched
    expect($channel->tmdb_id)->toBe(603);

    // A new 'Action' group should have been created
    expect(Group::where('name', 'Action')->where('playlist_id', $this->playlist->id)->exists())->toBeTrue();

    // Channel should be assigned to the new group
    expect($channel->group)->toBe('Action');
});

it('does not create categories for series when auto_create_groups is disabled', function () {
    Http::fake([
        'https://api.themoviedb.org/3/search/tv*' => Http::response([
            'results' => [
                [
                    'id' => 1399,
                    'name' => 'Game of Thrones',
                    'first_air_date' => '2011-04-17',
                    'popularity' => 90.0,
                ],
            ],
        ], 200),
        'https://api.themoviedb.org/3/tv/1399/external_ids*' => Http::response([
            'tvdb_id' => 121361,
            'imdb_id' => 'tt0944947',
        ], 200),
        'https://api.themoviedb.org/3/tv/1399*' => Http::response([
            'id' => 1399,
            'name' => 'Game of Thrones',
            'overview' => 'Seven noble families fight for control of the mythical land of Westeros.',
            'poster_path' => '/got.jpg',
            'genres' => [
                ['name' => 'Drama'],
                ['name' => 'Fantasy'],
            ],
        ], 200),
    ]);

    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'Game of Thrones',
        'genre' => 'Uncategorized',
        'category_id' => null,
        'metadata' => [],
    ]);

    $categoryCountBefore = Category::count();

    $job = new TestableFetchTmdbIds(
        seriesIds: [$series->id],
        overwriteExisting: false,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $series->refresh();

    // TMDB IDs should still be fetched
    expect($series->tmdb_id)->toBe(1399);

    // No new categories should have been created
    expect(Category::count())->toBe($categoryCountBefore);

    // Series category should remain unset
    expect($series->category_id)->toBeNull();
});

it('creates categories for series when auto_create_groups is enabled', function () {
    mockTmdbSettings(true);

    Http::fake([
        'https://api.themoviedb.org/3/search/tv*' => Http::response([
            'results' => [
                [
                    'id' => 1399,
                    'name' => 'Game of Thrones',
                    'first_air_date' => '2011-04-17',
                    'popularity' => 90.0,
                ],
            ],
        ], 200),
        'https://api.themoviedb.org/3/tv/1399/external_ids*' => Http::response([
            'tvdb_id' => 121361,
            'imdb_id' => 'tt0944947',
        ], 200),
        'https://api.themoviedb.org/3/tv/1399*' => Http::response([
            'id' => 1399,
            'name' => 'Game of Thrones',
            'overview' => 'Seven noble families fight for control of the mythical land of Westeros.',
            'poster_path' => '/got.jpg',
            'genres' => [
                ['name' => 'Drama'],
                ['name' => 'Fantasy'],
            ],
            'seasons' => [],
        ], 200),
    ]);

    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'Game of Thrones',
        'genre' => 'Uncategorized',
        'category_id' => null,
        'metadata' => [],
    ]);

    $job = new TestableFetchTmdbIds(
        seriesIds: [$series->id],
        overwriteExisting: false,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $series->refresh();

    // TMDB IDs should be fetched
    expect($series->tmdb_id)->toBe(1399);

    // A new 'Drama' category should have been created
    expect(Category::where('name', 'Drama')->where('playlist_id', $this->playlist->id)->exists())->toBeTrue();

    // Series should be assigned to the primary TMDB genre category
    $category = Category::where('name', 'Drama')->where('playlist_id', $this->playlist->id)->first();
    expect($series->category_id)->toBe($category->id)
        ->and($series->source_category_id)->toBe($category->id);
});

it('excludes VOD channels that were attempted but had no match from query when overwrite is false', function () {
    // This channel was already attempted but no TMDB match was found. Marked via
    // info['tmdb_search_failed'] rather than bare last_metadata_fetch, since that field
    // is also stamped by ordinary provider metadata syncs (Channel::fetchMetadata()) and
    // by media-server syncs (SyncMediaServer) for reasons unrelated to a TMDB attempt.
    Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'enabled' => true,
        'title' => 'Obscure Movie With No Match',
        'tmdb_id' => null,
        'imdb_id' => null,
        'last_metadata_fetch' => now(),
        'info' => ['tmdb_search_failed' => true],
    ]);

    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);
    $tmdb->shouldNotReceive('searchMovie');
    $tmdb->shouldNotReceive('getMovieDetailsWithTvFallback');

    $job = new TestableFetchTmdbIds(
        vodPlaylistId: $this->playlist->id,
        overwriteExisting: false,
        user: $this->user,
    );
    $job->handle($tmdb);
});

it('includes VOD channels with tmdb_id but missing metadata even when overwrite is false', function () {
    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);
    $tmdb->shouldReceive('getMovieDetailsWithTvFallback')->with(603, null)->andReturn([
        'tmdb_id' => 603,
        'overview' => 'A computer hacker learns about the true nature of reality.',
        'poster_url' => 'https://image.tmdb.org/t/p/w500/matrix.jpg',
    ]);

    // Has tmdb_id and last_metadata_fetch but missing plot and cover
    $needsMetadata = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'enabled' => true,
        'title' => 'The Matrix',
        'tmdb_id' => 603,
        'last_metadata_fetch' => now(),
        'info' => [],
    ]);

    $job = new TestableFetchTmdbIds(
        vodPlaylistId: $this->playlist->id,
        overwriteExisting: false,
        user: $this->user,
    );
    $job->handle($tmdb);

    $needsMetadata->refresh();
    expect($needsMetadata->info)->toHaveKey('plot');
});

it('retries series that have last_metadata_fetch set but no movie DB IDs', function () {
    // last_metadata_fetch is stamped by the provider episode-data fetch (SeriesMetadata phase),
    // not by TMDB lookup. Series without any movie DB IDs must always be eligible for lookup
    // regardless of last_metadata_fetch, because the two concerns are independent.
    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'enabled' => true,
        'name' => 'Obscure Series With No Match',
        'tmdb_id' => null,
        'tvdb_id' => null,
        'imdb_id' => null,
        'last_metadata_fetch' => now(),
    ]);

    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);
    $tmdb->shouldReceive('searchTvSeries')->once()->andReturn(null);

    $job = new TestableFetchTmdbIds(
        seriesPlaylistId: $this->playlist->id,
        overwriteExisting: false,
        user: $this->user,
    );
    $job->handle($tmdb);
});

it('processes legacy VOD channel IDs when dispatched without a user (import pipeline)', function () {
    Http::fake([
        'https://api.themoviedb.org/3/search/movie*' => Http::response([
            'results' => [
                [
                    'id' => 603,
                    'title' => 'The Matrix',
                    'release_date' => '1999-03-30',
                    'popularity' => 85.5,
                ],
            ],
        ], 200),
        'https://api.themoviedb.org/3/movie/603/external_ids*' => Http::response([
            'imdb_id' => 'tt0133093',
        ], 200),
        'https://api.themoviedb.org/3/movie/603*' => Http::response([
            'id' => 603,
            'title' => 'The Matrix',
            'overview' => 'A computer hacker learns about the true nature of reality.',
            'poster_path' => '/matrix.jpg',
        ], 200),
    ]);

    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'title' => 'The Matrix',
        'year' => 1999,
        'info' => [],
    ]);

    $job = new TestableFetchTmdbIds(
        vodChannelIds: [$channel->id],
        seriesIds: null,
        overwriteExisting: false,
        user: null,
    );

    $job->handle(app(TmdbService::class));

    $channel->refresh();

    expect($channel->info['tmdb_id'])->toBe(603);
});

it('processes legacy series IDs when dispatched without a user (import pipeline)', function () {
    Http::fake([
        'https://api.themoviedb.org/3/search/tv*' => Http::response([
            'results' => [
                [
                    'id' => 4592,
                    'name' => 'ALF',
                    'first_air_date' => '1986-09-22',
                    'popularity' => 45.2,
                ],
            ],
        ], 200),
        'https://api.themoviedb.org/3/tv/4592/external_ids*' => Http::response([
            'tvdb_id' => 78020,
            'imdb_id' => 'tt0090390',
        ], 200),
        'https://api.themoviedb.org/3/tv/4592*' => Http::response([
            'id' => 4592,
            'name' => 'ALF',
            'overview' => 'An alien lifestyle.',
            'poster_path' => '/alf.jpg',
        ], 200),
    ]);

    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'ALF',
        'release_date' => '1986-09-22',
        'metadata' => [],
    ]);

    $job = new TestableFetchTmdbIds(
        vodChannelIds: null,
        seriesIds: [$series->id],
        overwriteExisting: false,
        user: null,
    );

    $job->handle(app(TmdbService::class));

    $series->refresh();

    expect($series->metadata['tmdb_id'])->toBe(4592);
});

it('retries a previously-attempted series when overwriteExisting is true (single-item action)', function () {
    Http::fake([
        'https://api.themoviedb.org/3/search/tv*' => Http::response([
            'results' => [
                [
                    'id' => 4592,
                    'name' => 'ALF',
                    'first_air_date' => '1986-09-22',
                    'popularity' => 45.2,
                ],
            ],
        ], 200),
        'https://api.themoviedb.org/3/tv/4592/external_ids*' => Http::response([
            'tvdb_id' => 78020,
            'imdb_id' => 'tt0090390',
        ], 200),
        'https://api.themoviedb.org/3/tv/4592*' => Http::response([
            'id' => 4592,
            'name' => 'ALF',
            'overview' => 'An alien lifestyle.',
            'poster_path' => '/alf.jpg',
        ], 200),
    ]);

    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'ALF',
        'release_date' => '1986-09-22',
        'metadata' => [],
        'last_metadata_fetch' => now(),
    ]);

    $job = new TestableFetchTmdbIds(
        vodChannelIds: null,
        seriesIds: [$series->id],
        overwriteExisting: true,
        user: $this->user,
    );

    $job->handle(app(TmdbService::class));

    $series->refresh();

    expect($series->metadata['tmdb_id'])->toBe(4592);
});

it('with lookupScope new, only processes VOD channels with new=true regardless of enabled status', function () {
    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);

    // New + disabled — should be processed
    Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'enabled' => false,
        'new' => true,
        'title' => 'New Disabled Movie',
        'tmdb_id' => null,
        'last_metadata_fetch' => null,
    ]);

    // Old + enabled — should be skipped (new=false)
    Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'enabled' => true,
        'new' => false,
        'title' => 'Old Enabled Movie',
        'tmdb_id' => null,
        'last_metadata_fetch' => null,
    ]);

    $tmdb->shouldReceive('searchMovie')->once()->with('New Disabled Movie', Mockery::any())->andReturn(null);
    $tmdb->shouldNotReceive('getMovieDetailsWithTvFallback');

    $job = new TestableFetchTmdbIds(
        vodPlaylistId: $this->playlist->id,
        lookupScope: 'new',
        user: $this->user,
    );
    $job->handle($tmdb);
});

it('with lookupScope new, only processes series with new=true regardless of enabled status', function () {
    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);

    // New + disabled — should be processed
    Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'enabled' => false,
        'new' => true,
        'name' => 'New Disabled Show',
        'tmdb_id' => null,
        'last_metadata_fetch' => null,
    ]);

    // Old + enabled — should be skipped (new=false)
    Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'enabled' => true,
        'new' => false,
        'name' => 'Old Enabled Show',
        'tmdb_id' => null,
        'last_metadata_fetch' => null,
    ]);

    $tmdb->shouldReceive('searchTvSeries')->once()->with('New Disabled Show', Mockery::any())->andReturn(null);
    $tmdb->shouldNotReceive('getTvSeriesDetails');

    $job = new TestableFetchTmdbIds(
        seriesPlaylistId: $this->playlist->id,
        lookupScope: 'new',
        user: $this->user,
    );
    $job->handle($tmdb);
});

it('with lookupScope both, processes VOD channels that are enabled OR new', function () {
    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);

    // New + disabled — should be processed
    Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'enabled' => false,
        'new' => true,
        'title' => 'New Disabled Movie',
        'tmdb_id' => null,
        'last_metadata_fetch' => null,
    ]);

    // Old + enabled — should be processed (enabled=true)
    Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'enabled' => true,
        'new' => false,
        'title' => 'Old Enabled Movie',
        'tmdb_id' => null,
        'last_metadata_fetch' => null,
    ]);

    // Old + disabled — should be skipped (enabled=false, new=false)
    Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'enabled' => false,
        'new' => false,
        'title' => 'Old Disabled Movie',
        'tmdb_id' => null,
        'last_metadata_fetch' => null,
    ]);

    $tmdb->shouldReceive('searchMovie')->twice()->andReturn(null);

    $job = new TestableFetchTmdbIds(
        vodPlaylistId: $this->playlist->id,
        lookupScope: 'both',
        user: $this->user,
    );
    $job->handle($tmdb);
});

it('with lookupScope both, processes series that are enabled OR new', function () {
    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);

    // New + disabled — should be processed
    Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'enabled' => false,
        'new' => true,
        'name' => 'New Disabled Show',
        'tmdb_id' => null,
        'last_metadata_fetch' => null,
    ]);

    // Old + enabled — should be processed
    Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'enabled' => true,
        'new' => false,
        'name' => 'Old Enabled Show',
        'tmdb_id' => null,
        'last_metadata_fetch' => null,
    ]);

    // Old + disabled — should be skipped
    Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'enabled' => false,
        'new' => false,
        'name' => 'Old Disabled Show',
        'tmdb_id' => null,
        'last_metadata_fetch' => null,
    ]);

    $tmdb->shouldReceive('searchTvSeries')->twice()->andReturn(null);

    $job = new TestableFetchTmdbIds(
        seriesPlaylistId: $this->playlist->id,
        lookupScope: 'both',
        user: $this->user,
    );
    $job->handle($tmdb);
});

it('fetches IDs only for enabled VOD channels in the given groups', function () {
    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);

    $groupA = Group::factory()->for($this->user)->for($this->playlist)->create(['type' => 'vod', 'name' => 'Movies A']);
    $groupB = Group::factory()->for($this->user)->for($this->playlist)->create(['type' => 'vod', 'name' => 'Movies B']);

    // Enabled channel in group A — should be processed
    $enabledInA = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'enabled' => true,
        'group_id' => $groupA->id,
        'title' => 'Enabled In A',
        'tmdb_id' => null,
        'last_metadata_fetch' => null,
    ]);

    // Disabled channel in group A — should NOT be processed (applyScopeFilter default = enabled)
    Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'enabled' => false,
        'group_id' => $groupA->id,
        'title' => 'Disabled In A',
        'tmdb_id' => null,
        'last_metadata_fetch' => null,
    ]);

    // Enabled channel in group B — should NOT be processed (different group)
    Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'enabled' => true,
        'group_id' => $groupB->id,
        'title' => 'Enabled In B',
        'tmdb_id' => null,
        'last_metadata_fetch' => null,
    ]);

    $tmdb->shouldReceive('searchMovie')->once()->with('Enabled In A', Mockery::any())->andReturn(null);
    $tmdb->shouldNotReceive('getMovieDetailsWithTvFallback');

    $job = new TestableFetchTmdbIds(
        vodGroupIds: [$groupA->id],
        user: $this->user,
    );
    $job->handle($tmdb);
});

it('fetches IDs only for enabled series in the given categories', function () {
    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);

    $categoryA = Category::factory()->for($this->user)->for($this->playlist)->create(['name' => 'Shows A']);
    $categoryB = Category::factory()->for($this->user)->for($this->playlist)->create(['name' => 'Shows B']);

    // Enabled series in category A — should be processed
    Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'category_id' => $categoryA->id,
        'enabled' => true,
        'name' => 'Enabled Show In A',
        'tmdb_id' => null,
        'last_metadata_fetch' => null,
    ]);

    // Disabled series in category A — should NOT be processed
    Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'category_id' => $categoryA->id,
        'enabled' => false,
        'name' => 'Disabled Show In A',
        'tmdb_id' => null,
        'last_metadata_fetch' => null,
    ]);

    // Enabled series in category B — should NOT be processed
    Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'category_id' => $categoryB->id,
        'enabled' => true,
        'name' => 'Enabled Show In B',
        'tmdb_id' => null,
        'last_metadata_fetch' => null,
    ]);

    $tmdb->shouldReceive('searchTvSeries')->once()->with('Enabled Show In A', Mockery::any())->andReturn(null);
    $tmdb->shouldNotReceive('getTvSeriesDetails');

    $job = new TestableFetchTmdbIds(
        seriesCategoryIds: [$categoryA->id],
        user: $this->user,
    );
    $job->handle($tmdb);
});

it('expands a merged VOD group to its child groups', function () {
    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);

    $merged = Group::factory()->for($this->user)->for($this->playlist)->create([
        'type' => 'vod',
        'name' => 'Merged Movies',
        'is_merged' => true,
        'custom' => true,
    ]);
    $child = Group::factory()->for($this->user)->for($this->playlist)->create([
        'type' => 'vod',
        'name' => 'Child Movies',
        'parent_id' => $merged->id,
    ]);

    // Enabled channel lives on the child group (merged parents never own channels directly)
    Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'enabled' => true,
        'group_id' => $child->id,
        'title' => 'On Child Group',
        'tmdb_id' => null,
        'last_metadata_fetch' => null,
    ]);

    $tmdb->shouldReceive('searchMovie')->once()->with('On Child Group', Mockery::any())->andReturn(null);
    $tmdb->shouldNotReceive('getMovieDetailsWithTvFallback');

    $job = new TestableFetchTmdbIds(
        vodGroupIds: [$merged->id],
        user: $this->user,
    );
    $job->handle($tmdb);
});

it('hands a large group lookup to the Rust worker as one run of ids', function () {
    $group = Group::factory()->for($this->user)->for($this->playlist)->create(['type' => 'vod', 'name' => 'Big Group']);

    Channel::factory()
        ->count(5)
        ->create([
            'playlist_id' => $this->playlist->id,
            'user_id' => $this->user->id,
            'is_vod' => true,
            'enabled' => true,
            'group_id' => $group->id,
            'info' => [],
        ]);

    Bus::fake();
    $worker = app(RustWorker::class);

    $job = new FetchTmdbIds(
        vodGroupIds: [$group->id],
        overwriteExisting: false,
        user: $this->user,
    );

    $job->batchChunkSize = 2;

    $job->handle(app(TmdbService::class));

    expect($worker->pushed)->toHaveCount(1)
        ->and($worker->pushed[0]['data']['options']['channel_ids'])->toHaveCount(5)
        ->and($worker->pushed[0]['data']['context']['batched'])->toBeTrue();
});

it('advances the sync pipeline when TMDB is not configured', function () {
    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(false);

    $syncRun = SyncRun::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'phases' => ['vod_tmdb', 'find_replace'],
        'phase_statuses' => (object) [],
        'status' => SyncRunStatus::Running->value,
        'current_phase' => 'vod_tmdb',
    ]);

    $pipeline = Mockery::mock(SyncPipelineService::class)->makePartial();
    $pipeline->shouldReceive('completePhase')
        ->once()
        ->with($syncRun->id, SyncRunPhase::VodTmdb);
    app()->instance(SyncPipelineService::class, $pipeline);

    $job = new FetchTmdbIds(
        vodPlaylistId: $this->playlist->id,
        user: $this->user,
        syncRunId: $syncRun->id,
        completionPhase: SyncRunPhase::VodTmdb,
    );
    $job->handle($tmdb);
});

// ---------------------------------------------------------------------------
// Helper: build a GeneralSettings mock with name-filter settings wired up.
// ---------------------------------------------------------------------------
function mockTmdbSettingsWithNameFilter(
    array $vodPatterns = [],
    bool $vodEnabled = true,
    array $seriesPatterns = [],
    bool $seriesEnabled = true,
    bool $autoCreateGroups = false,
): void {
    test()->mock(GeneralSettings::class, function ($mock) use (
        $vodPatterns,
        $vodEnabled,
        $seriesPatterns,
        $seriesEnabled,
        $autoCreateGroups,
    ) {
        $mock->shouldReceive('getAttribute')->with('tmdb_api_key')->andReturn('fake-api-key');
        $mock->shouldReceive('getAttribute')->with('tmdb_language')->andReturn('en-US');
        $mock->shouldReceive('getAttribute')->with('tmdb_rate_limit')->andReturn(40);
        $mock->shouldReceive('getAttribute')->with('tmdb_confidence_threshold')->andReturn(80);
        $mock->shouldReceive('getAttribute')->with('tmdb_auto_create_groups')->andReturn($autoCreateGroups);
        $mock->tmdb_api_key = 'fake-api-key';
        $mock->tmdb_language = 'en-US';
        $mock->tmdb_rate_limit = 40;
        $mock->tmdb_confidence_threshold = 80;
        $mock->tmdb_auto_create_groups = $autoCreateGroups;
        $mock->vod_stream_file_sync_name_filter_enabled = $vodEnabled;
        $mock->vod_stream_file_sync_name_filter_patterns = $vodPatterns;
        $mock->stream_file_sync_name_filter_enabled = $seriesEnabled;
        $mock->stream_file_sync_name_filter_patterns = $seriesPatterns;
    });
}

// ---------------------------------------------------------------------------
// cleanTitleForSearch — unit tests
// ---------------------------------------------------------------------------

describe('cleanTitleForSearch', function () {
    beforeEach(function () {
        $this->job = new TestableFetchTmdbIds(vodChannelIds: []);
    });

    it('returns an empty string for null input', function () {
        $this->job->initSettings(app(GeneralSettings::class));
        expect($this->job->callCleanTitle(null))->toBe('');
    });

    it('returns the title unchanged when the VOD filter is disabled', function () {
        $settings = app(GeneralSettings::class);
        $settings->vod_stream_file_sync_name_filter_enabled = false;
        $settings->vod_stream_file_sync_name_filter_patterns = ['EN - '];
        $this->job->initSettings($settings);

        expect($this->job->callCleanTitle('EN - The Matrix'))->toBe('EN - The Matrix');
    });

    it('strips a single VOD prefix pattern', function () {
        $settings = app(GeneralSettings::class);
        $settings->vod_stream_file_sync_name_filter_enabled = true;
        $settings->vod_stream_file_sync_name_filter_patterns = ['EN - '];
        $this->job->initSettings($settings);

        expect($this->job->callCleanTitle('EN - The Matrix'))->toBe('The Matrix');
    });

    it('strips multiple VOD patterns in sequence', function () {
        $settings = app(GeneralSettings::class);
        $settings->vod_stream_file_sync_name_filter_enabled = true;
        $settings->vod_stream_file_sync_name_filter_patterns = ['4K-EN - ', 'NF - '];
        $this->job->initSettings($settings);

        expect($this->job->callCleanTitle('4K-EN - The Conjuring'))->toBe('The Conjuring')
            ->and($this->job->callCleanTitle('NF - My Hero Academia'))->toBe('My Hero Academia');
    });

    it('strips leading numbering left after prefix removal', function () {
        $settings = app(GeneralSettings::class);
        $settings->vod_stream_file_sync_name_filter_enabled = true;
        $settings->vod_stream_file_sync_name_filter_patterns = ['EN-TOP - '];
        $this->job->initSettings($settings);

        expect($this->job->callCleanTitle('EN-TOP - 42. Interstellar'))->toBe('Interstellar')
            ->and($this->job->callCleanTitle('EN-TOP - 7) Dune'))->toBe('Dune');
    });

    it('strips leading numbering even when no patterns are configured', function () {
        $settings = app(GeneralSettings::class);
        $settings->vod_stream_file_sync_name_filter_enabled = false;
        $settings->vod_stream_file_sync_name_filter_patterns = [];
        $this->job->initSettings($settings);

        expect($this->job->callCleanTitle('123. Inception'))->toBe('Inception');
    });

    it('does not strip numeric movie titles without a separator', function () {
        $settings = app(GeneralSettings::class);
        $settings->vod_stream_file_sync_name_filter_enabled = false;
        $settings->vod_stream_file_sync_name_filter_patterns = [];
        $this->job->initSettings($settings);

        expect($this->job->callCleanTitle('1917'))->toBe('1917')
            ->and($this->job->callCleanTitle('65'))->toBe('65')
            ->and($this->job->callCleanTitle('10 Cloverfield Lane'))->toBe('10 Cloverfield Lane')
            ->and($this->job->callCleanTitle('2001: A Space Odyssey'))->toBe('2001: A Space Odyssey')
            ->and($this->job->callCleanTitle('3.10 to Yuma'))->toBe('3.10 to Yuma');
    });

    it('trims surrounding whitespace after stripping', function () {
        $settings = app(GeneralSettings::class);
        $settings->vod_stream_file_sync_name_filter_enabled = true;
        $settings->vod_stream_file_sync_name_filter_patterns = ['D+ - '];
        $this->job->initSettings($settings);

        expect($this->job->callCleanTitle('D+ - Avengers: Endgame'))->toBe('Avengers: Endgame');
    });

    it('uses series patterns (not VOD patterns) when isSeries is true', function () {
        $settings = app(GeneralSettings::class);
        $settings->vod_stream_file_sync_name_filter_enabled = true;
        $settings->vod_stream_file_sync_name_filter_patterns = ['VOD-PREFIX - '];
        $settings->stream_file_sync_name_filter_enabled = true;
        $settings->stream_file_sync_name_filter_patterns = ['NF - '];
        $this->job->initSettings($settings);

        expect($this->job->callCleanTitle('NF - Breaking Bad', isSeries: true))->toBe('Breaking Bad')
            ->and($this->job->callCleanTitle('VOD-PREFIX - The Matrix', isSeries: true))->toBe('VOD-PREFIX - The Matrix');
    });

    it('does not apply series patterns to VOD titles', function () {
        $settings = app(GeneralSettings::class);
        $settings->vod_stream_file_sync_name_filter_enabled = true;
        $settings->vod_stream_file_sync_name_filter_patterns = ['EN - '];
        $settings->stream_file_sync_name_filter_enabled = true;
        $settings->stream_file_sync_name_filter_patterns = ['SERIES-PREFIX - '];
        $this->job->initSettings($settings);

        expect($this->job->callCleanTitle('EN - The Matrix', isSeries: false))->toBe('The Matrix')
            ->and($this->job->callCleanTitle('SERIES-PREFIX - The Matrix', isSeries: false))->toBe('SERIES-PREFIX - The Matrix');
    });

    it('returns the title unchanged when no patterns are provided', function () {
        $settings = app(GeneralSettings::class);
        $settings->vod_stream_file_sync_name_filter_enabled = true;
        $settings->vod_stream_file_sync_name_filter_patterns = [];
        $this->job->initSettings($settings);

        expect($this->job->callCleanTitle('EN - The Matrix'))->toBe('EN - The Matrix');
    });
});

// ---------------------------------------------------------------------------
// Name-filter integration — TMDB is called with the cleaned title
// ---------------------------------------------------------------------------

it('searches TMDB with cleaned VOD title when name filter is enabled', function () {
    mockTmdbSettingsWithNameFilter(vodPatterns: ['EN - '], vodEnabled: true);

    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'title' => 'EN - The Matrix',
        'tmdb_id' => null,
        'last_metadata_fetch' => null,
        'info' => [],
    ]);

    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);
    $tmdb->shouldReceive('searchMovie')
        ->once()
        ->with('The Matrix', Mockery::any())
        ->andReturn(['tmdb_id' => 603, 'imdb_id' => 'tt0133093']);
    $tmdb->shouldReceive('getMovieDetailsWithTvFallback')->andReturn(null);

    $job = new TestableFetchTmdbIds(vodChannelIds: [$channel->id], user: $this->user);
    $job->handle($tmdb);
});

it('searches TMDB with raw VOD title when name filter is disabled', function () {
    mockTmdbSettingsWithNameFilter(vodPatterns: ['EN - '], vodEnabled: false);

    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'title' => 'EN - The Matrix',
        'tmdb_id' => null,
        'last_metadata_fetch' => null,
        'info' => [],
    ]);

    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);
    $tmdb->shouldReceive('searchMovie')
        ->once()
        ->with('EN - The Matrix', Mockery::any())
        ->andReturn(null);

    $job = new TestableFetchTmdbIds(vodChannelIds: [$channel->id], user: $this->user);
    $job->handle($tmdb);
});

it('searches TMDB with cleaned series title when series name filter is enabled', function () {
    mockTmdbSettingsWithNameFilter(seriesPatterns: ['NF - '], seriesEnabled: true);

    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'NF - Breaking Bad',
        'tmdb_id' => null,
        'last_metadata_fetch' => null,
        'metadata' => [],
    ]);

    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);
    $tmdb->shouldReceive('searchTvSeries')
        ->once()
        ->with('Breaking Bad', Mockery::any())
        ->andReturn(null);

    $job = new TestableFetchTmdbIds(seriesIds: [$series->id], user: $this->user);
    $job->handle($tmdb);
});

it('strips numbering from VOD title even without prefix patterns', function () {
    mockTmdbSettingsWithNameFilter(vodPatterns: [], vodEnabled: false);

    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'title' => '42. Interstellar',
        'tmdb_id' => null,
        'last_metadata_fetch' => null,
        'info' => [],
    ]);

    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);
    $tmdb->shouldReceive('searchMovie')
        ->once()
        ->with('Interstellar', Mockery::any())
        ->andReturn(null);

    $job = new TestableFetchTmdbIds(vodChannelIds: [$channel->id], user: $this->user);
    $job->handle($tmdb);
});

// ──────────────────────────────────────────────────────────────────────────────
// Repeat lookups: titles TMDB has already been asked about must not be fetched
// again on every sync.
// ──────────────────────────────────────────────────────────────────────────────

it('does not re-fetch a VOD title that TMDB has no poster for once it has been looked up', function () {
    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'title' => 'Example Documentary (2010)',
        'tmdb_id' => 900001,
        'info' => [
            'tmdb_id' => 900001,
            'plot' => 'A documentary TMDB has an overview for but no poster.',
            'genre' => 'Documentary, History',
            'related_tmdb' => [],
        ],
    ]);

    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);
    $tmdb->shouldNotReceive('getMovieDetailsWithTvFallback');
    $tmdb->shouldNotReceive('searchMovie');

    (new TestableFetchTmdbIds(vodChannelIds: [$channel->id], overwriteExisting: false, user: $this->user))->handle($tmdb);
});

it('runs the VOD library-name genre check only once per title', function () {
    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'title' => 'A Drama',
        'tmdb_id' => 4242,
        'info' => [
            'tmdb_id' => 4242,
            'plot' => 'Plot.',
            'cover_big' => 'https://image.tmdb.org/t/p/w500/drama.jpg',
            'genre' => 'Drama',
            'related_tmdb' => [],
        ],
    ]);

    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);
    // Genuinely single-genre: nothing to change, but it must not be asked again.
    $tmdb->shouldReceive('getMovieDetailsWithTvFallback')->once()->with(4242, null)->andReturn(['genres' => 'Drama']);

    foreach ([1, 2] as $run) {
        (new TestableFetchTmdbIds(vodChannelIds: [$channel->id], overwriteExisting: false, user: $this->user))->handle($tmdb);
    }

    expect($channel->fresh()->info['tmdb_genre_checked'])->toBe('Drama')
        ->and($channel->fresh()->info['genre'])->toBe('Drama');
});

it('checks the VOD genre again when a provider refresh sets it back to a library name', function () {
    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'title' => 'An Action Film',
        'tmdb_id' => 4244,
        'info' => [
            'tmdb_id' => 4244,
            'plot' => 'Plot.',
            'cover_big' => 'https://image.tmdb.org/t/p/w500/action.jpg',
            'genre' => 'Movies',
            'related_tmdb' => [],
        ],
    ]);

    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);
    $tmdb->shouldReceive('getMovieDetailsWithTvFallback')->twice()->with(4244, null)->andReturn(['genres' => 'Action']);
    $run = fn () => (new TestableFetchTmdbIds(vodChannelIds: [$channel->id], overwriteExisting: false, user: $this->user))->handle($tmdb);

    $run();
    $run();
    expect($channel->fresh()->info['genre'])->toBe('Action');

    // A provider refresh replaces info (the marker is carried over) and restores the placeholder.
    $channel->update(['info' => array_merge($channel->fresh()->info, ['genre' => 'Movies'])]);
    $run();

    expect($channel->fresh()->info)->toMatchArray(['genre' => 'Action', 'tmdb_genre_checked' => 'Action']);
});

it('retries the VOD genre check when the TMDB lookup failed', function () {
    $channel = Channel::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'is_vod' => true,
        'title' => 'A Drama',
        'tmdb_id' => 4243,
        'info' => [
            'tmdb_id' => 4243,
            'plot' => 'Plot.',
            'cover_big' => 'https://image.tmdb.org/t/p/w500/drama.jpg',
            'genre' => 'Drama',
            'related_tmdb' => [],
        ],
    ]);

    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);
    $tmdb->shouldReceive('getMovieDetailsWithTvFallback')->twice()->with(4243, null)->andReturn(null);

    foreach ([1, 2] as $run) {
        (new TestableFetchTmdbIds(vodChannelIds: [$channel->id], overwriteExisting: false, user: $this->user))->handle($tmdb);
    }

    expect($channel->fresh()->info)->not->toHaveKey('tmdb_genre_checked');
});

it('does not re-fetch a series that TMDB has no poster for once it has been looked up', function () {
    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'Example Series (1991)',
        'tmdb_id' => 900101,
        'plot' => 'Plot from TMDB.',
        'cover' => null,
        'genre' => 'Comedy, Drama',
        'metadata' => ['tmdb_id' => 900101, 'related_tmdb' => []],
    ]);

    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);
    $tmdb->shouldNotReceive('getTvSeriesDetails');
    $tmdb->shouldNotReceive('searchTvSeries');

    (new TestableFetchTmdbIds(seriesIds: [$series->id], overwriteExisting: false, user: $this->user))->handle($tmdb);
});

it('remembers a series TMDB search with no match and does not search again', function () {
    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'Example Shorts (2011)',
        'tmdb_id' => null,
        'tvdb_id' => null,
        'metadata' => [],
    ]);

    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);
    $tmdb->shouldReceive('searchTvSeries')->once()->andReturn(null);

    foreach ([1, 2] as $run) {
        (new TestableFetchTmdbIds(seriesIds: [$series->id], overwriteExisting: false, user: $this->user))->handle($tmdb);
    }

    expect($series->fresh()->metadata['tmdb_search_failed'])->toBeTrue();

    // Overwrite (the single-item "look up again" action) still searches.
    $retry = Mockery::mock(TmdbService::class);
    $retry->shouldReceive('isConfigured')->andReturn(true);
    $retry->shouldReceive('searchTvSeries')->once()->andReturn(null);
    (new TestableFetchTmdbIds(seriesIds: [$series->id], overwriteExisting: true, user: $this->user))->handle($retry);
});

it('looks up unmatched episodes again only when new episodes arrive or a week has passed', function () {
    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'Example Cartoon',
        'tmdb_id' => 900102,
        'plot' => 'Plot.',
        'cover' => 'https://image.tmdb.org/t/p/w500/cartoon.jpg',
        'genre' => 'Animation, Action',
        'metadata' => ['tmdb_id' => 900102, 'related_tmdb' => []],
    ]);
    $season = Season::factory()->create([
        'series_id' => $series->id,
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'season_number' => 1,
    ]);
    $makeEpisode = fn (int $number) => Episode::factory()->create([
        'series_id' => $series->id,
        'season_id' => $season->id,
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'season' => 1,
        'episode_num' => $number,
        'tmdb_id' => null,
        'info' => [],
    ]);
    $makeEpisode(1);

    $calls = 0;
    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);
    // TMDB has nothing for this episode, so it stays without a tmdb_id.
    $tmdb->shouldReceive('getSeasonDetailsResults')->andReturnUsing(function () use (&$calls) {
        $calls++;

        return [1 => ['status' => 'found', 'payload' => ['episodes' => [['episode_number' => 99, 'id' => 1]]]]];
    });
    $run = fn () => (new TestableFetchTmdbIds(seriesIds: [$series->id], overwriteExisting: false, user: $this->user))->handle($tmdb);

    $run();
    $run();
    expect($calls)->toBe(1);

    $this->travel(5)->seconds();
    $makeEpisode(2);
    $run();
    expect($calls)->toBe(2);

    $run();
    expect($calls)->toBe(2);

    $this->travel(8)->days();
    $run();
    expect($calls)->toBe(3);
});

it('looks up episodes again on the next run when a TMDB season lookup failed', function () {
    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'Example Cartoon',
        'tmdb_id' => 900104,
        'plot' => 'Plot.',
        'cover' => 'https://image.tmdb.org/t/p/w500/cartoon.jpg',
        'genre' => 'Animation, Action',
        'metadata' => ['tmdb_id' => 900104, 'related_tmdb' => []],
    ]);
    $season = Season::factory()->create([
        'series_id' => $series->id,
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'season_number' => 1,
    ]);
    Episode::factory()->create([
        'series_id' => $series->id,
        'season_id' => $season->id,
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'season' => 1,
        'episode_num' => 1,
        'tmdb_id' => null,
        'info' => [],
    ]);

    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);
    $tmdb->shouldReceive('getSeasonDetailsResults')->twice()->andReturn([1 => ['status' => 'error']]);

    foreach ([1, 2] as $run) {
        (new TestableFetchTmdbIds(seriesIds: [$series->id], overwriteExisting: false, user: $this->user))->handle($tmdb);
    }

    expect($series->fresh()->metadata)->not->toHaveKey('tmdb_episodes_checked_at');
});

it('does not look up episodes again when TMDB verifiably has no season data', function (array $seasonResults) {
    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'Example Cartoon',
        'tmdb_id' => 900105,
        'plot' => 'Plot.',
        'cover' => 'https://image.tmdb.org/t/p/w500/cartoon.jpg',
        'genre' => 'Animation, Action',
        'metadata' => ['tmdb_id' => 900105, 'related_tmdb' => []],
    ]);
    $season = Season::factory()->create([
        'series_id' => $series->id,
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'season_number' => 1,
    ]);
    Episode::factory()->create([
        'series_id' => $series->id,
        'season_id' => $season->id,
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'season' => 1,
        'episode_num' => 1,
        'tmdb_id' => null,
        'info' => [],
    ]);

    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);
    // Seasons TMDB does not list are left out of the results.
    $tmdb->shouldReceive('getSeasonDetailsResults')->once()->andReturn($seasonResults);

    foreach ([1, 2] as $run) {
        (new TestableFetchTmdbIds(seriesIds: [$series->id], overwriteExisting: false, user: $this->user))->handle($tmdb);
    }

    expect($series->fresh()->metadata)->toHaveKey('tmdb_episodes_checked_at');
})->with([
    'no seasons on TMDB' => [[]],
    'season not found on TMDB' => [[1 => ['status' => 'not_found']]],
]);

it('treats only a TMDB "resource not found" as no seasons when asked for failures', function () {
    Http::fake([
        'https://api.themoviedb.org/3/tv/404404*' => Http::response(['status_code' => 34, 'status_message' => 'Not found.'], 404),
        'https://api.themoviedb.org/3/tv/500500*' => Http::response([], 500),
    ]);

    $tmdb = app(TmdbService::class);

    expect($tmdb->getAllSeasons(404404, nullOnError: true))->toBe([])
        ->and($tmdb->getAllSeasons(500500, nullOnError: true))->toBeNull()
        ->and($tmdb->getAllSeasons(500500))->toBe([]);
});

it('looks up several seasons and their trailers in one TMDB request', function () {
    Http::fake([
        'https://api.themoviedb.org/3/tv/7001?*' => Http::response([
            'id' => 7001,
            'seasons' => [
                ['id' => 501, 'season_number' => 1],
                ['id' => 502, 'season_number' => 2],
            ],
            'season/1' => [
                '_id' => 'abc',
                'season_number' => 1,
                'poster_path' => '/s1.jpg',
                'episodes' => [['id' => 9001, 'episode_number' => 1, 'name' => 'Pilot', 'runtime' => 42]],
            ],
            'season/1/videos' => ['results' => [['site' => 'YouTube', 'type' => 'Trailer', 'key' => 'trailer1']]],
            'season/2' => [
                '_id' => 'def',
                'season_number' => 2,
                'episodes' => [],
            ],
        ]),
    ]);

    $tmdb = app(TmdbService::class);
    $results = $tmdb->getSeasonDetailsResults(7001, [1, 2, 3]);

    expect($results)->toHaveKeys([1, 2])
        ->not->toHaveKey(3)
        ->and($results[1]['status'])->toBe('found')
        ->and($results[1]['payload']['season_id'])->toBe(501)
        ->and($results[1]['payload']['poster_path'])->toBe('/s1.jpg')
        ->and($results[1]['payload']['youtube_trailer'])->toBe('https://www.youtube.com/watch?v=trailer1')
        ->and($results[1]['payload']['episodes'][0]['runtime'])->toBe(42)
        ->and($results[2]['status'])->toBe('found');

    Http::assertSentCount(1);
    Http::assertSent(fn ($request) => $request['append_to_response'] === 'season/1,season/1/videos,season/2,season/2/videos,season/3,season/3/videos');

    // The per-season cache is shared with getSeasonDetailsResult().
    expect($tmdb->getSeasonDetailsResult(7001, 1))->toBe($results[1]);
    Http::assertSentCount(1);
});

it('splits season lookups into requests of ten seasons', function () {
    Http::fake([
        'https://api.themoviedb.org/3/tv/7002?*' => Http::response(['id' => 7002, 'seasons' => []]),
    ]);

    expect(app(TmdbService::class)->getSeasonDetailsResults(7002, range(1, 11)))->toBe([]);

    Http::assertSentCount(2);
});

it('looks up a listed season directly when TMDB leaves it out of the append', function () {
    Http::fake([
        'https://api.themoviedb.org/3/tv/7003/season/1*' => Http::response(['status_code' => 34, 'status_message' => 'Not found.'], 404),
        'https://api.themoviedb.org/3/tv/7003?*' => Http::response([
            'id' => 7003,
            'seasons' => [['id' => 601, 'season_number' => 1]],
        ]),
    ]);

    expect(app(TmdbService::class)->getSeasonDetailsResults(7003, [1]))->toBe([1 => ['status' => 'not_found']]);

    Http::assertSentCount(2);
});

it('reports failed season lookups as errors and a missing series as no seasons', function () {
    Http::fake([
        'https://api.themoviedb.org/3/tv/404404?*' => Http::response(['status_code' => 34, 'status_message' => 'Not found.'], 404),
        'https://api.themoviedb.org/3/tv/500500?*' => Http::response([], 500),
    ]);

    $tmdb = app(TmdbService::class);

    expect($tmdb->getSeasonDetailsResults(404404, [1, 2]))->toBe([])
        ->and($tmdb->getSeasonDetailsResults(500500, [1, 2]))->toBe([1 => ['status' => 'error'], 2 => ['status' => 'error']]);
});

it('looks up only the seasons a series has locally and skips specials', function () {
    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'tmdb_id' => 900106,
        'metadata' => ['tmdb_id' => 900106],
    ]);
    foreach ([[0, 1], [2, 1], [2, 2], [4, 1]] as [$seasonNumber, $episodeNumber]) {
        Episode::factory()->create([
            'series_id' => $series->id,
            'playlist_id' => $this->playlist->id,
            'user_id' => $this->user->id,
            'season' => $seasonNumber,
            'episode_num' => $episodeNumber,
            'tmdb_id' => null,
            'info' => [],
        ]);
    }

    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('getSeasonDetailsResults')->once()->with(900106, [2, 4])->andReturn([
        2 => ['status' => 'found', 'payload' => ['episodes' => [
            ['id' => 8001, 'episode_number' => 1, 'name' => 'One'],
            ['id' => 8002, 'episode_number' => 2, 'name' => 'Two'],
        ]]],
    ]);

    (new TestableFetchTmdbIds(seriesIds: [$series->id], user: $this->user))
        ->callProcessSeriesEpisodes($tmdb, $series, 900106);

    expect($series->episodes()->where('season', 2)->orderBy('episode_num')->pluck('tmdb_id')->all())->toBe([8001, 8002])
        ->and($series->episodes()->where('season', 4)->value('tmdb_id'))->toBeNull()
        ->and($series->fresh()->metadata)->toHaveKey('tmdb_episodes_checked_at');
});

it('keeps the TMDB lookup markers through a provider metadata refresh', function () {
    $existing = [
        'related_tmdb' => [],
        'tmdb_genre_checked' => true,
        'tmdb_episodes_checked_at' => '2026-10-01T00:00:00+00:00',
        'tmdb_search_failed' => true,
    ];

    $refreshed = TmdbEnrichment::preserveOnProviderRefresh($existing, ['plot' => 'From the provider.']);

    expect($refreshed)
        ->toMatchArray([
            'plot' => 'From the provider.',
            'tmdb_genre_checked' => true,
            'tmdb_episodes_checked_at' => '2026-10-01T00:00:00+00:00',
        ])
        // A refresh is what earns a no-match title another search.
        ->not->toHaveKey('tmdb_search_failed')
        // The markers alone don't mean the row holds TMDB data.
        ->and(TmdbEnrichment::isEnriched(['tmdb_genre_checked' => true, 'tmdb_episodes_checked_at' => '2026-10-01T00:00:00+00:00']))->toBeFalse();
});

it('runs the series library-name genre check only once per series', function () {
    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'Example Detective Show',
        'tmdb_id' => 900103,
        'plot' => 'Plot.',
        'cover' => 'https://image.tmdb.org/t/p/w500/detective.jpg',
        'genre' => 'Drama',
        'metadata' => ['tmdb_id' => 900103, 'related_tmdb' => []],
    ]);

    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);
    $tmdb->shouldReceive('getTvSeriesDetails')->once()->with(900103)->andReturn(['genres' => 'Drama']);

    foreach ([1, 2] as $run) {
        (new TestableFetchTmdbIds(seriesIds: [$series->id], overwriteExisting: false, user: $this->user))->handle($tmdb);
    }

    expect($series->fresh()->metadata['tmdb_genre_checked'])->toBe('Drama')
        ->and($series->fresh()->genre)->toBe('Drama');
});

it('checks the series genre again when a provider refresh sets it back to a library name', function () {
    $series = Series::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'Example Action Show',
        'tmdb_id' => 900105,
        'plot' => 'Plot.',
        'cover' => 'https://image.tmdb.org/t/p/w500/action.jpg',
        'genre' => 'Shows',
        'metadata' => ['tmdb_id' => 900105, 'related_tmdb' => []],
    ]);

    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);
    $tmdb->shouldReceive('getTvSeriesDetails')->twice()->with(900105)->andReturn(['genres' => 'Action']);
    $run = fn () => (new TestableFetchTmdbIds(seriesIds: [$series->id], overwriteExisting: false, user: $this->user))->handle($tmdb);

    $run();
    $run();
    expect($series->fresh()->genre)->toBe('Action');

    $series->fresh()->update(['genre' => 'Shows']);
    $run();

    expect($series->fresh()->genre)->toBe('Action')
        ->and($series->fresh()->metadata['tmdb_genre_checked'])->toBe('Action');
});

class TestableFetchTmdbIds extends InlineFetchTmdbIds
{
    protected function notifyUser(string $title, string $body, string $type = 'success'): void {}

    public function callCleanTitle(?string $title, bool $isSeries = false): string
    {
        return $this->cleanTitleForSearch($title, $isSeries);
    }

    public function initSettings(GeneralSettings $settings): void
    {
        $this->settings = $settings;
    }

    public function callProcessSeriesEpisodes(TmdbService $tmdb, Series $series, int $tmdbId): void
    {
        $this->processSeriesEpisodes($tmdb, $series, $tmdbId);
    }
}
