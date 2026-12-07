<?php

/**
 * The VOD, Series and Episodes panel actions (App\Panel\Vod\..., App\Panel\Series\...,
 * App\Panel\Episodes\...), run in-process as the SQLite tests do: the Rust app serves the
 * same contract (rust-worker/src/http/panel/{vod,series,episodes}.rs), held to it by the http
 * parity suite.
 */

use App\Jobs\FetchTmdbIds;
use App\Jobs\ProcessM3uImportSeriesEpisodes;
use App\Jobs\ProcessVodChannels;
use App\Jobs\RustWorker\PanelJobRequested;
use App\Jobs\SeriesFindAndReplace;
use App\Jobs\SyncSeriesStrmFiles;
use App\Jobs\SyncVodStrmFiles;
use App\Jobs\SyncXtreamSeries;
use App\Models\Category;
use App\Models\Channel;
use App\Models\Episode;
use App\Models\Playlist;
use App\Models\Season;
use App\Models\Series;
use App\Models\User;
use App\Panel\Episodes\ProbeEpisodes;
use App\Panel\Episodes\UpdateEpisodes;
use App\Panel\Series\FindReplaceSeries;
use App\Panel\Series\ImportSeries;
use App\Panel\Series\MoveSeries;
use App\Panel\Series\ProbeSeries;
use App\Panel\Series\ProcessSeries;
use App\Panel\Series\RefreshSeriesPosters;
use App\Panel\Series\SyncSeriesStrm;
use App\Panel\Series\UpdateSeries;
use App\Panel\Tmdb\FetchTmdbMetadata;
use App\Panel\Vod\ProcessVod;
use App\Panel\Vod\SortVodByReleaseDate;
use App\Panel\Vod\SyncVodStrm;
use App\Services\LogoCacheService;
use App\Services\RustWorker;
use Illuminate\Auth\Access\AuthorizationException;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Storage;
use Illuminate\Validation\ValidationException;
use Symfony\Component\HttpKernel\Exception\HttpException;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();
    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->createQuietly();
    $this->category = Category::factory()->for($this->user)->for($this->playlist)->createQuietly();
    $this->series = Series::factory()->for($this->user)->for($this->playlist)->for($this->category)->count(2)->createQuietly(['enabled' => true]);
    $this->seriesIds = $this->series->modelKeys();
    $season = Season::factory()->for($this->user)->for($this->playlist)->for($this->series[0])->createQuietly();
    $this->episodes = Episode::factory()->for($this->user)->for($this->playlist)->for($this->series[0])->for($season)->count(2)->createQuietly(['enabled' => true, 'probe_enabled' => false]);
    $this->episodeIds = $this->episodes->modelKeys();
});

it('moves only the category playlist\'s series into it, naming the rest, never into a merged or another user\'s one', function () {
    $target = Category::factory()->for($this->user)->for($this->playlist)->createQuietly(['name' => 'Drama']);
    $elsewhere = Series::factory()->for($this->user)->for(Playlist::factory()->for($this->user))->createQuietly(['name' => 'Other Show']);
    $merged = Category::factory()->for($this->user)->for($this->playlist)->createQuietly(['is_merged' => true]);
    $input = ['ids' => [...$this->seriesIds, $elsewhere->id]];

    expect(MoveSeries::run([...$input, 'category_id' => $target->id], $this->user))->toBe(['category' => 'Drama', 'moved' => 2, 'skipped' => ['Other Show']])
        ->and(MoveSeries::run([...$input, 'category_id' => $target->id], $this->user)['moved'])->toBe(0)
        ->and(Series::query()->whereKey($this->seriesIds)->pluck('category_id')->unique()->all())->toBe([$target->id])
        ->and(fn () => MoveSeries::run([...$input, 'category_id' => $merged->id], $this->user))->toThrow(ValidationException::class)
        ->and(fn () => MoveSeries::run([...$input, 'category_id' => Category::factory()->createQuietly()->id], $this->user))->toThrow(AuthorizationException::class);
});

it('sets one column on the selected series, clearing an empty poster URL', function () {
    expect(UpdateSeries::run(['ids' => $this->seriesIds, 'values' => ['enabled' => false]], $this->user))->toBe(['updated' => 2])
        ->and(Series::query()->whereKey($this->seriesIds)->where('enabled', true)->count())->toBe(0)
        ->and(UpdateSeries::run(['ids' => $this->seriesIds, 'values' => ['cover' => '']], $this->user))->toBe(['updated' => 2])
        ->and(Series::query()->whereKey($this->seriesIds)->whereNotNull('cover')->count())->toBe(0)
        ->and(fn () => UpdateSeries::run(['ids' => $this->seriesIds, 'values' => ['name' => 'x']], $this->user))->toThrow(ValidationException::class);
});

it('clears the cached posters of the selected series', function () {
    Storage::fake('local');
    $this->series[0]->forceFill(['cover' => 'https://example.com/a.jpg'])->saveQuietly();
    $this->series[1]->forceFill(['cover' => ''])->saveQuietly();
    Storage::disk('local')->put(LogoCacheService::cacheFileForUrl('https://example.com/a.jpg', 'jpg'), 'image');

    expect(RefreshSeriesPosters::run(['ids' => $this->seriesIds], $this->user))->toBe(['cleared' => 1])
        ->and(RefreshSeriesPosters::run(['ids' => $this->seriesIds], $this->user))->toBe(['cleared' => 0]);
});

it('enables or disables selected episodes only where they differ, and a series\' episodes all at once', function () {
    $this->episodes[0]->forceFill(['enabled' => false])->saveQuietly();
    $this->episodes[1]->forceFill(['aio_item_id' => 'aio-1'])->saveQuietly();

    expect(UpdateEpisodes::run(['ids' => $this->episodeIds, 'values' => ['enabled' => true]], $this->user))->toBe(['updated' => 1])
        ->and(UpdateEpisodes::run(['ids' => $this->episodeIds, 'values' => ['probe_enabled' => true]], $this->user))->toBe(['updated' => 1])
        ->and($this->episodes[1]->fresh()->probe_enabled)->toBeFalse()
        ->and(UpdateEpisodes::run(['series_ids' => $this->seriesIds, 'values' => ['enabled' => false]], $this->user))->toBe(['updated' => 2])
        ->and(UpdateEpisodes::run(['series_ids' => [$this->seriesIds[0]], 'values' => ['probe_enabled' => false]], $this->user))->toBe(['updated' => 2])
        ->and(fn () => UpdateEpisodes::run(['values' => ['enabled' => true]], $this->user))->toThrow(ValidationException::class)
        ->and(fn () => UpdateEpisodes::run(['series_ids' => [Series::factory()->createQuietly()->id], 'values' => ['enabled' => true]], $this->user))->toThrow(HttpException::class, 'This action is unauthorized.');
});

it('queues series metadata fetches, .strm syncs, find and replace, imports and probes for what the user owns', function () {
    $this->episodes[0]->forceFill(['probe_enabled' => true])->saveQuietly();
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('probeItems')->once()->with([], [$this->episodeIds[0]], $this->user->id);
    $worker->shouldReceive('probeItems')->once()->with([], $this->episodeIds, $this->user->id);
    app()->instance(RustWorker::class, $worker);

    expect(ProcessSeries::run(['ids' => [$this->seriesIds[0]], 'sync_stream_files' => false], $this->user))->toBe(['queued' => true])
        ->and(ProcessSeries::run(['all_playlists' => true, 'overwrite_existing' => true], $this->user))->toBe(['queued' => true])
        ->and(SyncSeriesStrm::run(['ids' => $this->seriesIds], $this->user))->toBe(['queued' => true])
        ->and(SyncSeriesStrm::run(['playlist_id' => $this->playlist->id], $this->user))->toBe(['queued' => true])
        ->and(FindReplaceSeries::run(['ids' => $this->seriesIds, 'column' => 'genre', 'find_replace' => 'x'], $this->user))->toBe(['queued' => true])
        ->and(FindReplaceSeries::run(['series_id' => $this->seriesIds[1], 'column' => 'name', 'find_replace' => 'y', 'use_regex' => false], $this->user))->toBe(['queued' => true])
        ->and(ImportSeries::run(['playlist' => $this->playlist->id, 'category' => 7, 'category_name' => 'Kids', 'import_all' => true], $this->user))->toBe(['queued' => true])
        ->and(ProbeSeries::run(['ids' => $this->seriesIds], $this->user))->toBe(['queued' => true])
        ->and(ProbeEpisodes::run(['ids' => $this->episodeIds], $this->user))->toBe(['queued' => true]);

    Bus::assertDispatched(ProcessM3uImportSeriesEpisodes::class, fn (ProcessM3uImportSeriesEpisodes $job): bool => $job->seriesIds === [$this->seriesIds[0]] && $job->sync_stream_files === false);
    Bus::assertDispatched(ProcessM3uImportSeriesEpisodes::class, fn (ProcessM3uImportSeriesEpisodes $job): bool => $job->all_playlists && $job->overwrite_existing && $job->user_id === $this->user->id);
    Bus::assertDispatched(SyncSeriesStrmFiles::class, fn (SyncSeriesStrmFiles $job): bool => $job->series_ids === $this->seriesIds && $job->user_id === null);
    Bus::assertDispatched(SyncSeriesStrmFiles::class, fn (SyncSeriesStrmFiles $job): bool => $job->playlist_id === $this->playlist->id && ! $job->all_playlists);
    Bus::assertDispatched(SeriesFindAndReplace::class, fn (SeriesFindAndReplace $job): bool => $job->series_ids === $this->seriesIds && $job->use_regex && $job->replace_with === '');
    Bus::assertDispatched(SeriesFindAndReplace::class, fn (SeriesFindAndReplace $job): bool => $job->series_id === $this->seriesIds[1] && ! $job->use_regex && $job->series_ids === null);
    Bus::assertDispatched(SyncXtreamSeries::class, fn (SyncXtreamSeries $job): bool => $job->playlist === $this->playlist->id && $job->catId === 7 && $job->importAll && $job->series === []);
});

it('refuses to queue series work on another user\'s series or playlist', function () {
    $foreign = Series::factory()->createQuietly();

    expect(fn () => ProcessSeries::run(['ids' => [$foreign->id]], $this->user))->toThrow(HttpException::class, 'This action is unauthorized.')
        ->and(fn () => SyncSeriesStrm::run(['playlist_id' => Playlist::factory()->createQuietly()->id], $this->user))->toThrow(AuthorizationException::class)
        ->and(fn () => FindReplaceSeries::run(['series_id' => $foreign->id, 'column' => 'name', 'find_replace' => 'x'], $this->user))->toThrow(AuthorizationException::class)
        ->and(fn () => FindReplaceSeries::run(['column' => 'name', 'find_replace' => 'x'], $this->user))->toThrow(ValidationException::class)
        ->and(fn () => ImportSeries::run(['playlist' => Playlist::factory()->createQuietly()->id, 'category' => 1, 'category_name' => 'x'], $this->user))->toThrow(AuthorizationException::class)
        ->and(fn () => ProbeEpisodes::run(['ids' => [999999]], $this->user))->toThrow(HttpException::class, 'Episode not found.');

    Bus::assertNothingDispatched();
});

it('queues VOD metadata fetches and .strm syncs, and sorts a playlist\'s VOD by release date', function () {
    $vod = Channel::factory()->for($this->user)->for($this->playlist)->createQuietly(['is_vod' => true]);
    $live = Channel::factory()->for($this->user)->for($this->playlist)->createQuietly(['is_vod' => false]);

    expect(ProcessVod::run(['ids' => [$vod->id, $live->id], 'overwrite_existing' => true], $this->user))->toBe(['queued' => true])
        ->and(ProcessVod::run(['playlist_id' => $this->playlist->id], $this->user))->toBe(['queued' => true])
        ->and(SyncVodStrm::run(['ids' => [$vod->id]], $this->user))->toBe(['queued' => true])
        ->and(SortVodByReleaseDate::run(['ids' => [$this->playlist->id], 'sort' => 'ASC'], $this->user))->toBe(['sorted' => [$this->playlist->id]])
        ->and(fn () => SortVodByReleaseDate::run(['ids' => [$this->playlist->id], 'sort' => 'up'], $this->user))->toThrow(ValidationException::class)
        ->and(fn () => SyncVodStrm::run(['playlist_id' => Playlist::factory()->createQuietly()->id], $this->user))->toThrow(AuthorizationException::class);

    Bus::assertDispatched(ProcessVodChannels::class, fn (ProcessVodChannels $job): bool => $job->channelIds === [$vod->id] && $job->force);
    Bus::assertDispatched(ProcessVodChannels::class, fn (ProcessVodChannels $job): bool => $job->playlist?->is($this->playlist) && ! $job->force);
    Bus::assertDispatched(SyncVodStrmFiles::class, fn (SyncVodStrmFiles $job): bool => $job->channel_ids === [$vod->id] && $job->user_id === null);
});

it('fetches TMDB metadata for selected items, or all the user\'s playlists', function () {
    expect(FetchTmdbMetadata::run(['ids' => $this->seriesIds, 'type' => 'series', 'scope' => 'items'], $this->user))->toBe(['fetching' => $this->seriesIds])
        ->and(FetchTmdbMetadata::run(['type' => 'vod', 'scope' => 'all', 'overwrite_existing' => true], $this->user))->toBe(['fetching' => []])
        ->and(fn () => FetchTmdbMetadata::run(['ids' => [Series::factory()->createQuietly()->id], 'type' => 'series', 'scope' => 'items'], $this->user))->toThrow(HttpException::class, 'This action is unauthorized.');

    Bus::assertDispatched(FetchTmdbIds::class, fn (FetchTmdbIds $job): bool => $job->seriesIds === $this->seriesIds && $job->vodChannelIds === null);
    Bus::assertDispatched(FetchTmdbIds::class, fn (FetchTmdbIds $job): bool => $job->allVodPlaylists && $job->overwriteExisting && ! $job->allSeriesPlaylists);
});

it('fetches TMDB metadata the Rust app accepted for selected items or all playlists', function () {
    $job = Mockery::mock(Job::class);
    $job->shouldReceive('delete')->twice();

    (new PanelJobRequested)->handle($job, ['job' => 'fetch_tmdb_ids', 'data' => ['series_ids' => $this->seriesIds, 'overwrite_existing' => false, 'user_id' => $this->user->id]]);
    (new PanelJobRequested)->handle($job, ['job' => 'fetch_tmdb_ids', 'data' => ['all_series_playlists' => true, 'overwrite_existing' => true, 'user_id' => $this->user->id]]);

    Bus::assertDispatched(FetchTmdbIds::class, fn (FetchTmdbIds $job): bool => $job->seriesIds === $this->seriesIds && $job->user?->is($this->user));
    Bus::assertDispatched(FetchTmdbIds::class, fn (FetchTmdbIds $job): bool => $job->allSeriesPlaylists && $job->overwriteExisting);
});
