<?php

/**
 * The Playlist Viewers panel actions (App\Panel\PlaylistViewers\...), run in-process as the
 * SQLite tests do: the Rust app serves the same contract (rust-worker/src/http/handlers/panel/viewers.rs),
 * held to it by the http parity suite.
 */

use App\Models\Playlist;
use App\Models\PlaylistViewer;
use App\Models\User;
use App\Models\ViewerWatchProgress;
use App\Panel\PlaylistViewers\ClearViewerWatchProgress;
use App\Panel\PlaylistViewers\MarkWatchProgress;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Symfony\Component\HttpKernel\Exception\HttpException;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();
    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create());
    $this->viewer = PlaylistViewer::factory()->create(['viewerable_id' => $this->playlist->id]);
    $this->progress = fn (array $attributes = []) => ViewerWatchProgress::create([
        'playlist_viewer_id' => $this->viewer->id,
        'content_type' => 'vod',
        'stream_id' => fake()->unique()->numberBetween(1, 100000),
        'position_seconds' => 120,
        'duration_seconds' => 1800,
        'completed' => false,
        'last_watched_at' => now(),
        ...$attributes,
    ]);
});

it('only acts on viewers of the user\'s own playlists', function () {
    $progress = ($this->progress)();
    $other = User::factory()->create();

    expect(fn () => ClearViewerWatchProgress::run(['ids' => [$this->viewer->id]], $other))
        ->toThrow(HttpException::class, 'This action is unauthorized.')
        ->and(fn () => ClearViewerWatchProgress::run(['ids' => [999999]], $this->user))
        ->toThrow(HttpException::class, 'PlaylistViewer not found.')
        ->and(fn () => MarkWatchProgress::run(['ids' => [$progress->id], 'watched' => true], $other))
        ->toThrow(HttpException::class, 'This action is unauthorized.')
        ->and(fn () => MarkWatchProgress::run(['ids' => [999999], 'watched' => true], $this->user))
        ->toThrow(HttpException::class, 'ViewerWatchProgress not found.')
        ->and($progress->fresh()->completed)->toBeFalse();
});

it('marks progress watched at its duration and unwatched from the start', function () {
    $known = ($this->progress)();
    $unknown = ($this->progress)(['duration_seconds' => null]);
    $ids = [$known->id, $unknown->id];

    expect(MarkWatchProgress::run(['ids' => $ids, 'watched' => true], $this->user))->toBe(['marked' => $ids])
        ->and($known->fresh()->only(['completed', 'position_seconds']))->toBe(['completed' => true, 'position_seconds' => 1800])
        ->and($unknown->fresh()->only(['completed', 'position_seconds']))->toBe(['completed' => true, 'position_seconds' => 120])
        ->and(MarkWatchProgress::run(['ids' => $ids, 'watched' => false], $this->user))->toBe(['marked' => $ids])
        ->and($known->fresh()->only(['completed', 'position_seconds']))->toBe(['completed' => false, 'position_seconds' => 0]);
});

it('clears every watch progress entry of the viewers', function () {
    ($this->progress)();
    ($this->progress)();
    $otherViewer = PlaylistViewer::factory()->create(['viewerable_id' => $this->playlist->id]);
    $kept = ($this->progress)(['playlist_viewer_id' => $otherViewer->id]);

    expect(ClearViewerWatchProgress::run(['ids' => [$this->viewer->id]], $this->user))->toBe(['cleared' => [$this->viewer->id]])
        ->and(ViewerWatchProgress::query()->pluck('id')->all())->toBe([$kept->id]);
});
