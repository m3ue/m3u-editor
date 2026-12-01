<?php

use App\Enums\CachedContentManagedBy;
use App\Enums\CacheDispatchResult;
use App\Jobs\DownloadCachedContentFile;
use App\Jobs\QueueEpisodePrefetch;
use App\Models\CachedContentFile;
use App\Models\Episode;
use App\Models\Playlist;
use App\Models\Season;
use App\Models\Series;
use App\Models\User;
use App\Services\CachedContentDispatchService;
use App\Services\CachedContentRetentionService;
use App\Settings\GeneralSettings;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Storage;

uses(RefreshDatabase::class);

function cppfSettings(bool $enableCache = true): void
{
    $settings = new GeneralSettings;
    $settings->enable_cache = $enableCache;
    app()->instance(GeneralSettings::class, $settings);
}

/**
 * A playlist with playback prefetch set to `$episodes` and an enabled series.
 *
 * @return array{0: Playlist, 1: Series}
 */
function cppfSeries(int $episodes = 2, int $keepDays = 3): array
{
    $user = User::factory()->create(['name' => 'prefetch'.uniqid()]);
    $playlist = Playlist::factory()->for($user)->create([
        'cache_prefetch_episodes' => $episodes,
        'cache_prefetch_keep_days' => $keepDays,
    ]);
    $series = Series::factory()->create([
        'user_id' => $user->id,
        'playlist_id' => $playlist->id,
        'enabled' => true,
    ]);

    return [$playlist, $series];
}

function cppfEpisode(Series $series, int $season, int $episodeNum, bool $enabled = true): Episode
{
    // The Xtream series route resolves the series through the season.
    $seasonRow = Season::factory()->create([
        'series_id' => $series->id,
        'playlist_id' => $series->playlist_id,
    ]);

    return Episode::factory()->create([
        'user_id' => $series->user_id,
        'playlist_id' => $series->playlist_id,
        'series_id' => $series->id,
        'season_id' => $seasonRow->id,
        'enabled' => $enabled,
        'season' => $season,
        'episode_num' => $episodeNum,
        'url' => "https://provider.example.com/{$series->id}/s{$season}e{$episodeNum}.mkv",
    ]);
}

/**
 * A completed prefetch-owned file for `$episode` with its bytes on disk.
 *
 * @param  array<string, mixed>  $attributes
 */
function cppfPrefetchedFile(Episode $episode, array $attributes = []): CachedContentFile
{
    $file = CachedContentFile::factory()->completed()->forItem($episode)->create([
        'user_id' => $episode->user_id,
        'playlist_id' => $episode->playlist_id,
        'managed_by' => CachedContentManagedBy::PlaybackPrefetch,
        ...$attributes,
    ]);
    Storage::disk(CachedContentFile::DISK)->put($file->file_path, 'bytes');

    return $file;
}

beforeEach(function () {
    // Playlist::factory() fires PlaylistListener -> dispatch(ProcessM3uImport).
    Bus::fake();
    Http::preventStrayRequests();
    Storage::fake(CachedContentFile::DISK);
    cppfSettings();
});

// --- prefetchUpcomingEpisodes() ---

it('queues the next episodes across a season boundary as prefetch-owned', function () {
    [, $series] = cppfSeries(episodes: 3);
    cppfEpisode($series, 1, 1);
    $playing = cppfEpisode($series, 1, 2);
    $nextInSeason = cppfEpisode($series, 1, 3);
    cppfEpisode($series, 1, 4, enabled: false);
    $nextSeasonFirst = cppfEpisode($series, 2, 1);
    $nextSeasonSecond = cppfEpisode($series, 2, 2);
    cppfEpisode($series, 2, 3);

    $counts = app(CachedContentDispatchService::class)->prefetchUpcomingEpisodes($playing);

    expect($counts[CacheDispatchResult::Queued->value])->toBe(3)
        ->and(CachedContentFile::orderBy('id')->pluck('cacheable_id')->all())
        ->toBe([$nextInSeason->id, $nextSeasonFirst->id, $nextSeasonSecond->id])
        ->and(CachedContentFile::pluck('managed_by')->unique()->all())
        ->toBe([CachedContentManagedBy::PlaybackPrefetch]);

    Bus::assertDispatchedTimes(DownloadCachedContentFile::class, 3);
});

it('queues nothing when the playlist has prefetch off', function () {
    [, $series] = cppfSeries(episodes: 0);
    $playing = cppfEpisode($series, 1, 1);
    cppfEpisode($series, 1, 2);

    app(CachedContentDispatchService::class)->prefetchUpcomingEpisodes($playing);

    expect(CachedContentFile::count())->toBe(0);
});

it('queues nothing when caching is disabled', function () {
    cppfSettings(enableCache: false);
    [, $series] = cppfSeries();
    $playing = cppfEpisode($series, 1, 1);
    cppfEpisode($series, 1, 2);

    app(CachedContentDispatchService::class)->prefetchUpcomingEpisodes($playing);

    expect(CachedContentFile::count())->toBe(0);
});

it('leaves an existing manual copy manual', function () {
    [, $series] = cppfSeries(episodes: 1);
    $playing = cppfEpisode($series, 1, 1);
    $next = cppfEpisode($series, 1, 2);
    $manual = cppfPrefetchedFile($next, ['managed_by' => null]);

    $counts = app(CachedContentDispatchService::class)->prefetchUpcomingEpisodes($playing);

    expect($counts[CacheDispatchResult::AlreadyCached->value])->toBe(1)
        ->and($manual->fresh()->managed_by)->toBeNull();
});

it('keeps nextInSeries() on the same playback order', function () {
    [, $series] = cppfSeries();
    $last = cppfEpisode($series, 1, 2);
    $first = cppfEpisode($series, 1, 1);
    $nextSeason = cppfEpisode($series, 2, 1);

    expect($first->nextInSeries()?->id)->toBe($last->id)
        ->and($last->nextInSeries()?->id)->toBe($nextSeason->id)
        ->and($nextSeason->nextInSeries())->toBeNull();
});

// --- Xtream series stream route ---

it('queues one prefetch job per episode when playback starts', function () {
    [$playlist, $series] = cppfSeries();
    $episode = cppfEpisode($series, 1, 1);
    $url = "/series/{$playlist->user->name}/{$playlist->uuid}/{$episode->id}.mkv";

    $this->get($url)->assertRedirect();
    $this->get($url)->assertRedirect();

    Bus::assertDispatchedTimes(QueueEpisodePrefetch::class, 1);
    Bus::assertDispatched(QueueEpisodePrefetch::class, fn (QueueEpisodePrefetch $job): bool => $job->episodeId === $episode->id);
});

it('does not queue a prefetch job when the playlist has prefetch off', function () {
    [$playlist, $series] = cppfSeries(episodes: 0);
    $episode = cppfEpisode($series, 1, 1);

    $this->get("/series/{$playlist->user->name}/{$playlist->uuid}/{$episode->id}.mkv")->assertRedirect();

    Bus::assertNotDispatched(QueueEpisodePrefetch::class);
});

it('records the last playback on a cache hit', function () {
    [$playlist, $series] = cppfSeries();
    $episode = cppfEpisode($series, 1, 1);
    $file = cppfPrefetchedFile($episode);

    $this->get("/series/{$playlist->user->name}/{$playlist->uuid}/{$episode->id}.mkv")
        ->assertRedirectContains("/cached-content/{$playlist->user->name}/{$playlist->uuid}/{$file->uuid}");

    expect($file->fresh()->last_played_at)->not->toBeNull();
});

// --- releasePlaybackPrefetchCaches() ---

it('releases prefetched files once they go the keep days without playback', function () {
    [, $series] = cppfSeries(keepDays: 3);
    $staleWatched = cppfPrefetchedFile(cppfEpisode($series, 1, 1), ['last_played_at' => now()->subDays(4)]);
    $recentWatched = cppfPrefetchedFile(cppfEpisode($series, 1, 2), ['last_played_at' => now()->subDay()]);
    $neverPlayed = cppfPrefetchedFile(cppfEpisode($series, 1, 3));
    $neverPlayed->forceFill(['updated_at' => now()->subDays(4)])->saveQuietly();
    $freshUnplayed = cppfPrefetchedFile(cppfEpisode($series, 1, 4));

    $released = app(CachedContentRetentionService::class)->releasePlaybackPrefetchCaches();

    expect($released)->toBe(2)
        ->and(CachedContentFile::find($staleWatched->id))->toBeNull()
        ->and(CachedContentFile::find($neverPlayed->id))->toBeNull()
        ->and($recentWatched->fresh())->not->toBeNull()
        ->and($freshUnplayed->fresh())->not->toBeNull();

    Storage::disk(CachedContentFile::DISK)->assertMissing($staleWatched->file_path);
});

it('never releases kept or group-managed files', function () {
    [, $series] = cppfSeries(keepDays: 1);
    $kept = cppfPrefetchedFile(cppfEpisode($series, 1, 1), ['last_played_at' => now()->subDays(30)]);
    $kept->keep();
    $grouped = cppfPrefetchedFile(cppfEpisode($series, 1, 2), [
        'managed_by' => CachedContentManagedBy::DynamicGroup,
        'last_played_at' => now()->subDays(30),
    ]);

    expect(app(CachedContentRetentionService::class)->releasePlaybackPrefetchCaches())->toBe(0)
        ->and($kept->fresh())->not->toBeNull()
        ->and($grouped->fresh())->not->toBeNull();
});
