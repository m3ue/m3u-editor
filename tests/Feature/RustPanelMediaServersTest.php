<?php

/**
 * The media server panel actions (App\Panel\MediaServers\...), run in-process as the SQLite
 * tests do: the Rust app serves the same contract (rust-worker/src/http/handlers/panel/media_servers.rs),
 * held to it by the http parity suite.
 */

use App\Models\Category;
use App\Models\Channel;
use App\Models\Episode;
use App\Models\Group;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\Season;
use App\Models\Series;
use App\Models\User;
use App\Panel\MediaServers\FlushMediaServerLibraries;
use App\Panel\MediaServers\ResetMediaServers;
use App\Panel\MediaServers\SyncMediaServers;
use App\Services\RustWorker;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Illuminate\Validation\ValidationException;
use Symfony\Component\HttpKernel\Exception\HttpException;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();
    $this->user = User::factory()->create();
    $this->integration = MediaServerIntegration::factory()->for($this->user)->createQuietly([
        'status' => 'completed', 'progress' => 100, 'movie_progress' => 80, 'series_progress' => 60,
        'total_movies' => 12, 'total_series' => 3, 'sync_stats' => ['movies' => 12],
    ]);
});

it('starts syncs, refusing media servers the user does not own', function () {
    expect(SyncMediaServers::run(['ids' => [$this->integration->id]], $this->user))->toBe(['syncing' => [$this->integration->id]])
        ->and($this->integration->refresh()->only(['status', 'progress', 'movie_progress', 'series_progress', 'total_movies']))
        ->toEqual(['status' => 'processing', 'progress' => 0, 'movie_progress' => 0, 'series_progress' => 0, 'total_movies' => 12])
        ->and(fn () => SyncMediaServers::run(['ids' => [MediaServerIntegration::factory()->createQuietly()->id]], $this->user))
        ->toThrow(HttpException::class, 'This action is unauthorized.')
        ->and(fn () => SyncMediaServers::run(['ids' => []], $this->user))->toThrow(ValidationException::class);
    expect(collect(app(RustWorker::class)->pushed)->where('job', 'media-server.start')->pluck('data.integration_id')->all())
        ->toBe([$this->integration->id]);
});

it('resets sync status', function () {
    expect(ResetMediaServers::run(['ids' => [$this->integration->id]], $this->user))->toBe(['reset' => [$this->integration->id]])
        ->and($this->integration->refresh()->only(['status', 'progress', 'movie_progress', 'series_progress', 'total_movies', 'total_series', 'sync_stats']))
        ->toEqual(['status' => 'idle', 'progress' => 0, 'movie_progress' => 0, 'series_progress' => 0, 'total_movies' => 0, 'total_series' => 0,
            'sync_stats' => ['movies' => 12]]);
    Bus::assertNothingDispatched();
});

it('flushes the library, keeping custom channels and groups, then syncs again', function () {
    $playlist = Playlist::factory()->for($this->user)->createQuietly();
    $this->integration->update(['playlist_id' => $playlist->id]);
    $series = Series::factory()->for($this->user)->createQuietly(['playlist_id' => $playlist->id]);
    $season = Season::factory()->for($this->user)->createQuietly(['playlist_id' => $playlist->id, 'series_id' => $series->id]);
    Episode::factory()->for($this->user)->createQuietly(['playlist_id' => $playlist->id, 'series_id' => $series->id, 'season_id' => $season->id]);
    Category::factory()->for($this->user)->createQuietly(['playlist_id' => $playlist->id]);
    $customGroup = Group::factory()->for($this->user)->createQuietly(['playlist_id' => $playlist->id, 'custom' => true]);
    Group::factory()->for($this->user)->createQuietly(['playlist_id' => $playlist->id, 'custom' => false]);
    $customChannel = Channel::factory()->for($this->user)->createQuietly(['playlist_id' => $playlist->id, 'is_custom' => true]);
    Channel::factory()->for($this->user)->createQuietly(['playlist_id' => $playlist->id, 'is_custom' => false]);

    expect(FlushMediaServerLibraries::run(['ids' => [$this->integration->id]], $this->user))->toBe(['flushed' => [$this->integration->id]])
        ->and(Episode::where('playlist_id', $playlist->id)->count() + Season::where('playlist_id', $playlist->id)->count()
            + Series::where('playlist_id', $playlist->id)->count() + Category::where('playlist_id', $playlist->id)->count())->toBe(0)
        ->and(Channel::where('playlist_id', $playlist->id)->pluck('id')->all())->toBe([$customChannel->id])
        ->and(Group::where('playlist_id', $playlist->id)->pluck('id')->all())->toBe([$customGroup->id])
        ->and($this->integration->refresh()->only(['status', 'total_movies', 'sync_stats']))->toEqual(['status' => 'idle', 'total_movies' => 0, 'sync_stats' => null]);
    expect(collect(app(RustWorker::class)->pushed)->where('job', 'media-server.start')->pluck('data.integration_id')->all())
        ->toBe([$this->integration->id]);
});
