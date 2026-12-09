<?php

/**
 * Generated stand-in art for DVR recordings no metadata provider matched (the Rust worker
 * files them in the library), and later TMDB matches replacing it.
 */

use App\Jobs\FetchTmdbIds;
use App\Models\Channel;
use App\Models\DvrRecording;
use App\Models\Episode;
use App\Models\Playlist;
use App\Models\Season;
use App\Models\Series;
use App\Models\User;
use App\Services\DvrArtworkService;
use App\Services\LogoCacheService;
use App\Services\TmdbService;
use App\Support\DvrLibraryFallback;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Queue;
use Illuminate\Support\Facades\Storage;

uses(RefreshDatabase::class);

const DVR_ART_LOGO = 'https://logos.example.com/espn-plus-58.png';

beforeEach(function () {
    Queue::fake();
    Storage::fake('local');
    Http::preventStrayRequests();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->create();

    // The channel logo, as the logo proxy would already have cached it.
    LogoCacheService::storeImage(LogoCacheService::sourceKeyForUrl(DVR_ART_LOGO), pngLogo(), 'image/png');
});

function pngLogo(): string
{
    $image = imagecreatetruecolor(120, 60);
    imagefill($image, 0, 0, imagecolorallocate($image, 200, 40, 40));
    ob_start();
    imagepng($image);

    return (string) ob_get_clean();
}

it('renders the generated art from a logo the logo cache already holds, behind a signed URL', function () {
    $artwork = app(DvrArtworkService::class);

    $response = $this->get($artwork->url(DvrArtworkService::POSTER, DVR_ART_LOGO))
        ->assertOk()
        ->assertHeader('Content-Type', 'image/jpeg');

    expect(array_slice(getimagesizefromstring($response->streamedContent()), 0, 2))->toBe([600, 900]);

    // Cached: a second request serves the same file without rendering again.
    $file = $artwork->cachedFile(DvrArtworkService::POSTER, DVR_ART_LOGO);
    $this->get($artwork->url(DvrArtworkService::POSTER, DVR_ART_LOGO))->assertOk();
    expect($artwork->cachedFile(DvrArtworkService::POSTER, DVR_ART_LOGO))->toBe($file);
    Http::assertNothingSent();
});

it('refuses unsigned or tampered artwork URLs', function () {
    $url = app(DvrArtworkService::class)->url(DvrArtworkService::POSTER, DVR_ART_LOGO);

    $this->get(strtok($url, '?'))->assertForbidden();
    $this->get(str_replace('/poster/', '/backdrop/', $url))->assertForbidden();
});

it('still serves art when the logo cannot be fetched, and tries the logo again later', function () {
    // A literal public IP, so the private-network guard needs no DNS lookup.
    $logoUrl = 'https://93.184.215.14/missing-logo.png';
    Http::fake([$logoUrl => Http::sequence()->push('', 404)->push(pngLogo(), 200, ['Content-Type' => 'image/png'])]);
    $artwork = app(DvrArtworkService::class);
    $url = $artwork->url(DvrArtworkService::BACKDROP, $logoUrl);

    $this->get($url)->assertOk()->assertHeader('Content-Type', 'image/jpeg');
    $withoutLogo = $artwork->cachedFile(DvrArtworkService::BACKDROP, $logoUrl);
    Http::assertSentCount(1);

    // Within the hour the logo-less art is reused without refetching.
    $this->travel(59)->minutes();
    $this->get($url)->assertOk();
    Http::assertSentCount(1);

    // After it the logo is fetched again, and the art rendered with it is kept.
    $this->travel(2)->minutes();
    $this->get($url)->assertOk();
    Http::assertSentCount(2);
    expect($artwork->cachedFile(DvrArtworkService::BACKDROP, $logoUrl))->not->toBe($withoutLogo);
});

it('caches a fetched logo under the type sniffed from its bytes, not the upstream Content-Type', function () {
    // A literal public IP, so the private-network guard needs no DNS lookup.
    $logoUrl = 'https://93.184.215.14/logo.png';
    Http::fake([$logoUrl => Http::response(pngLogo(), 200, ['Content-Type' => 'text/html'])]);

    $this->get(app(DvrArtworkService::class)->url(DvrArtworkService::POSTER, $logoUrl))->assertOk();

    expect(LogoCacheService::readCacheMetadata($logoUrl))
        ->toMatchArray(['extension' => 'png', 'content_type' => 'image/png']);
});

it('does not decode a logo whose dimensions exceed the pixel limit', function () {
    $png = oversizedPng(4200);

    expect(getimagesizefromstring($png)[0])->toBe(4200);

    $artwork = app(DvrArtworkService::class);
    expect($artwork->render(DvrArtworkService::POSTER, $png))
        ->toBe($artwork->render(DvrArtworkService::POSTER, null));
});

/**
 * A TmdbService double for a later TMDB match: search finds [$tmdbId], details
 * carry real art, and season 6 has episode 7.
 */
function lateMatchTmdb(int $tmdbId): TmdbService
{
    $details = [
        'poster_url' => 'https://image.tmdb.org/t/p/w500/poster.jpg',
        'backdrop_url' => 'https://image.tmdb.org/t/p/original/backdrop.jpg',
        'logo_url' => 'https://image.tmdb.org/t/p/original/logo.png',
        'overview' => 'TMDB overview.',
        'genres' => 'Crime',
        'vote_average' => 7.4,
    ];

    $tmdb = Mockery::mock(TmdbService::class)->shouldIgnoreMissing();
    $tmdb->allows('isConfigured')->andReturn(true);
    $tmdb->allows('searchTvSeries')->andReturn(['tmdb_id' => $tmdbId]);
    $tmdb->allows('searchMovie')->andReturn(['tmdb_id' => $tmdbId]);
    $tmdb->allows('getTvSeriesDetails')->andReturn($details);
    $tmdb->allows('getMovieDetailsWithTvFallback')->andReturn([...$details, 'media_type' => 'movie']);
    $tmdb->allows('getSeasonDetailsResults')->andReturn([6 => ['status' => 'found', 'payload' => ['episodes' => [
        ['id' => 99, 'episode_number' => 7, 'name' => 'Episode Seven', 'overview' => 'TMDB episode overview.', 'still_path' => '/still.jpg'],
    ]]]]);

    return $tmdb;
}

/**
 * An unmatched recording's episode as the library integration files it: generated cover
 * and backdrop, the channel logo as title logo, and the EPG description as plot.
 */
function dvrArtStandInEpisode($test, string $title, int $seasonNumber, int $episodeNumber): Episode
{
    $artwork = app(DvrArtworkService::class);
    $recording = DvrRecording::factory()->completed()->for($test->user)->create(['title' => $title]);
    $series = Series::factory()->for($test->user)->for($test->playlist)->create([
        'name' => $title,
        'import_batch_no' => 'dvr',
        'cover' => $artwork->url(DvrArtworkService::POSTER, DVR_ART_LOGO),
        'backdrop_path' => [$artwork->url(DvrArtworkService::BACKDROP, DVR_ART_LOGO)],
        'plot' => null,
        'metadata' => DvrLibraryFallback::mark(['clearlogo' => DVR_ART_LOGO], ['cover', 'backdrop_path', 'clearlogo'], ['cover' => true, 'backdrop_path' => true]),
    ]);
    $season = Season::factory()->for($test->user)->for($test->playlist)->for($series)->create(['season_number' => $seasonNumber]);
    $poster = $artwork->url(DvrArtworkService::POSTER, DVR_ART_LOGO);

    return Episode::factory()->for($test->user)->for($test->playlist)->for($series)->for($season)->create([
        'dvr_recording_id' => $recording->id,
        'season' => $seasonNumber,
        'episode_num' => $episodeNumber,
        'plot' => 'From the EPG.',
        'info' => DvrLibraryFallback::mark(['plot' => 'From the EPG.', 'movie_image' => $poster], ['plot', 'movie_image']),
    ]);
}

it('lets a later TMDB match replace a DVR series stand-in poster, backdrop, title logo and episode plot', function () {
    $episode = dvrArtStandInEpisode($this, 'Catfish', 6, 7);
    $series = $episode->series;

    expect(DvrLibraryFallback::isFallback($series->metadata, 'cover'))->toBeTrue();

    (new FetchTmdbIds)->processSingleSeries(lateMatchTmdb(1001), $series);

    $series->refresh();
    $episode->refresh();

    expect($series->cover)->toBe('https://image.tmdb.org/t/p/w500/poster.jpg')
        // FetchTmdbIds has always stored this JSON-encoded inside the array column.
        ->and(json_encode($series->backdrop_path))->toContain('backdrop.jpg')
        ->and($series->metadata['clearlogo'])->toBe('https://image.tmdb.org/t/p/original/logo.png')
        ->and($series->metadata)->not->toHaveKey(DvrLibraryFallback::KEY)
        ->and($episode->plot)->toBe('TMDB episode overview.')
        ->and($episode->info['plot'])->toBe('TMDB episode overview.')
        ->and($episode->info)->not->toHaveKey(DvrLibraryFallback::KEY);
});

it('searches a DVR movie by its recording title and lets a later match replace every stand-in', function () {
    $artwork = app(DvrArtworkService::class);
    $poster = $artwork->url(DvrArtworkService::POSTER, DVR_ART_LOGO);
    $recording = DvrRecording::factory()->completed()->for($this->user)->create(['title' => 'Heat']);
    $info = [
        'plot' => 'From the EPG.',
        'cover_big' => $poster,
        'movie_image' => $poster,
        'backdrop_path' => [$artwork->url(DvrArtworkService::BACKDROP, DVR_ART_LOGO)],
        'clearlogo' => DVR_ART_LOGO,
        'genre' => 'TV Movie',
    ];
    $channel = Channel::factory()->for($this->user)->for($this->playlist)->create([
        'name' => 'Heat (Nov 12, 2026)',
        'title' => 'Heat (Nov 12, 2026)',
        'is_vod' => true,
        'is_custom' => true,
        'dvr_recording_id' => $recording->id,
        'logo' => $poster,
        'info' => DvrLibraryFallback::mark($info, ['plot', 'cover_big', 'movie_image', 'backdrop_path', 'clearlogo', 'genre', 'logo'], ['logo' => $poster]),
    ]);

    $tmdb = lateMatchTmdb(949);
    (new FetchTmdbIds)->processVodChannel($tmdb, $channel);

    $tmdb->shouldHaveReceived('searchMovie')->withArgs(fn (string $title) => $title === 'Heat');
    $channel->refresh();

    expect($channel->logo)->toBe('https://image.tmdb.org/t/p/w500/poster.jpg')
        ->and($channel->info['cover_big'])->toBe('https://image.tmdb.org/t/p/w500/poster.jpg')
        ->and($channel->info['movie_image'])->toBe('https://image.tmdb.org/t/p/w500/poster.jpg')
        ->and($channel->info['backdrop_path'])->toBe(['https://image.tmdb.org/t/p/original/backdrop.jpg'])
        ->and($channel->info['clearlogo'])->toBe('https://image.tmdb.org/t/p/original/logo.png')
        ->and($channel->info['plot'])->toBe('TMDB overview.')
        ->and($channel->info['genre'])->toBe('Crime')
        ->and($channel->info)->not->toHaveKey(DvrLibraryFallback::KEY);
});

it('keeps a real title logo and cover on a later TMDB match', function () {
    $series = Series::factory()->for($this->user)->for($this->playlist)->create([
        'name' => 'Provider Show',
        'cover' => 'https://provider.test/cover.jpg',
        'plot' => null,
        'metadata' => ['clearlogo' => 'https://provider.test/logo.png'],
    ]);

    (new FetchTmdbIds)->processSingleSeries(lateMatchTmdb(1002), $series);

    expect($series->fresh()->cover)->toBe('https://provider.test/cover.jpg')
        ->and($series->fresh()->metadata['clearlogo'])->toBe('https://provider.test/logo.png');
});
