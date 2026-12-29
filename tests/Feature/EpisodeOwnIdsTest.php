<?php

/**
 * An episode keeps its own TMDB and TVDB ids, and never takes its season's or series' (#2000).
 */

use App\Jobs\SyncSeriesStrmFiles;
use App\Models\Category;
use App\Models\Episode;
use App\Models\Playlist;
use App\Models\Season;
use App\Models\Series;
use App\Models\StreamFileSetting;
use App\Models\User;
use App\Settings\GeneralSettings;
use Illuminate\Support\Facades\File;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Queue;

beforeEach(function () {
    Queue::fake();
    Http::preventStrayRequests();
    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create([
        'xtream' => true,
        'xtream_config' => ['url' => 'http://provider.test', 'username' => 'user', 'password' => 'pass'],
        'include_series_in_m3u' => true,
    ]));
    $this->series = Series::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'category_id' => Category::factory()->for($this->user)->for($this->playlist)->create()->id,
        'source_series_id' => 7,
        'enabled' => true,
        'tmdb_id' => 700,
        'metadata' => ['tmdb_id' => 700],
        'last_metadata_fetch' => now()->subDay(),
    ]);
});

/** Fetches the series from a provider listing these episodes' info, in a season with TMDB id 900. */
function episodeOwnIdsImport(Series $series, array $infos, bool $preserve = false): void
{
    $series->playlist->updateQuietly(['preserve_series_metadata' => $preserve]);
    Http::fake(['provider.test/player_api.php*' => Http::response([
        'info' => ['name' => 'Show'],
        'seasons' => [['season_number' => 1, 'name' => 'Season 1', 'tmdb' => 900]],
        'episodes' => ['1' => collect($infos)->map(fn (array $info, int $id): array => [
            'id' => $id,
            'episode_num' => $id,
            'title' => "Episode {$id}",
            'container_extension' => 'mkv',
            'info' => $info,
        ])->values()->all()],
    ])]);

    expect($series->fresh()->fetchMetadata(refresh: true, sync: false, dispatchTmdb: false))->toBeTrue();
}

function episodeOwnIdsInfo(int $sourceId): array
{
    return Episode::where('source_episode_id', $sourceId)->sole()->info;
}

it('imports an episode with its own ids and never its season\'s', function () {
    foreach ([false, false, true] as $preserve) {
        episodeOwnIdsImport($this->series, [1 => ['tmdb_id' => 101, 'tvdb_id' => 201], 2 => ['plot' => 'No ids']], $preserve);

        expect(episodeOwnIdsInfo(1))->toMatchArray(['tmdb_id' => 101, 'tvdb_id' => 201])
            ->and(episodeOwnIdsInfo(2)['tmdb_id'])->toBeNull()
            ->and(episodeOwnIdsInfo(2))->not->toHaveKey('tvdb_id');
    }
});

it('clears a season id saved earlier, but keeps an id of the episode\'s own', function (bool $preserve, ?int $matched) {
    episodeOwnIdsImport($this->series, [1 => [], 2 => []]);
    foreach ([1 => 900, 2 => 555] as $id => $tmdb) {
        Episode::where('source_episode_id', $id)->sole()
            ->updateQuietly(['tmdb_id' => $matched, 'info' => ['tmdb_id' => $tmdb, 'plot' => 'Mine']]);
    }

    episodeOwnIdsImport($this->series, [1 => [], 2 => []], $preserve);

    expect(episodeOwnIdsInfo(1))->toMatchArray(['tmdb_id' => null, 'plot' => 'Mine'])
        ->and(episodeOwnIdsInfo(2))->toMatchArray(['tmdb_id' => 555, 'plot' => 'Mine']);
})->with([
    'local metadata preserved' => [true, null],
    'matched on TMDB' => [false, 555],
]);

it('leaves the series id off episodes in the M3U and STRM filenames', function () {
    $season = Season::factory()->create(['series_id' => $this->series->id, 'playlist_id' => $this->playlist->id, 'season_number' => 1]);
    foreach ([1 => null, 2 => 555] as $number => $tmdb) {
        Episode::factory()->for($this->playlist)->for($this->user)->create([
            'series_id' => $this->series->id,
            'season_id' => $season->id,
            'season' => 1,
            'episode_num' => $number,
            'enabled' => true,
            'title' => "Part {$number}",
            'tmdb_id' => $tmdb,
            'info' => [],
            'url' => "http://provider.test/series/{$number}.mp4",
            'container_extension' => 'mp4',
        ]);
    }

    $m3u = $this->get("/{$this->playlist->uuid}/playlist.m3u")->assertOk()->streamedContent();
    preg_match_all('/tmdb-id="(\d+)"/', $m3u, $ids);
    expect($m3u)->toContain('Part 1')->and($ids[1])->toBe(['555']);

    $directory = sys_get_temp_dir().'/episode-ids-'.uniqid();
    File::makeDirectory($directory);
    try {
        $this->series->update(['stream_file_setting_id' => StreamFileSetting::factory()->for($this->user)->create([
            'type' => 'series',
            'enabled' => true,
            'location' => $directory,
            'url_type' => 'original',
            'path_structure' => [],
            'filename_metadata' => ['tmdb_id'],
        ])->id]);
        (new SyncSeriesStrmFiles(series: $this->series->fresh()))->handle(app(GeneralSettings::class));

        expect(collect(File::files($directory))->map->getFilename()->sort()->values()->all())
            ->toBe(['S01E01 - Part 1.strm', 'S01E02 - Part 2 [tmdb-555].strm']);
    } finally {
        File::deleteDirectory($directory);
    }
});

it('never names a show folder with an episode\'s id', function () {
    $this->series->update(['name' => 'Show', 'release_date' => null, 'tmdb_id' => null, 'tvdb_id' => null, 'imdb_id' => null, 'metadata' => []]);
    Episode::factory()->for($this->playlist)->for($this->user)->create([
        'series_id' => $this->series->id,
        'season_id' => Season::factory()->create(['series_id' => $this->series->id, 'playlist_id' => $this->playlist->id])->id,
        'season' => 1,
        'episode_num' => 1,
        'enabled' => true,
        'title' => 'Part 1',
        'tmdb_id' => 101,
        'info' => ['tmdb_id' => 101],
        'url' => 'http://provider.test/series/1.mp4',
        'container_extension' => 'mp4',
    ]);
    $directory = sys_get_temp_dir().'/episode-ids-'.uniqid();
    File::makeDirectory($directory);
    try {
        $this->series->update(['stream_file_setting_id' => StreamFileSetting::factory()->for($this->user)->create([
            'type' => 'series',
            'enabled' => true,
            'location' => $directory,
            'url_type' => 'original',
            'path_structure' => ['series'],
            'filename_metadata' => ['tmdb_id'],
            'tmdb_id_apply_to' => 'both',
        ])->id]);
        (new SyncSeriesStrmFiles(series: $this->series->fresh()))->handle(app(GeneralSettings::class));

        expect(collect(File::allFiles($directory))->map->getRelativePathname()->all())
            ->toBe(['Show/S01E01 - Part 1 [tmdb-101].strm']);
    } finally {
        File::deleteDirectory($directory);
    }
});
