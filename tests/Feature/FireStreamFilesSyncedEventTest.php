<?php

/**
 * Tests for the FireStreamFilesSyncedEvent job and its integration
 * into the VOD and series STRM sync pipeline chains.
 */

use App\Enums\Status;
use App\Jobs\FireStreamFilesSyncedEvent;
use App\Models\Playlist;
use App\Models\PostProcess;
use App\Models\User;
use App\Services\RustWorker;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Tests\Support\RecordingRustWorker;

uses(RefreshDatabase::class);

/**
 * The post process runs handed to the Rust worker (`post-process.run`) so far.
 *
 * @return list<array<string, mixed>>
 */
function fireStreamFilesPostProcessRuns(): array
{
    $worker = app(RustWorker::class);
    assert($worker instanceof RecordingRustWorker);

    return array_values(array_map(
        fn (array $pushed): array => $pushed['data'],
        array_filter($worker->pushed, fn (array $pushed): bool => $pushed['job'] === 'post-process.run'),
    ));
}

beforeEach(function () {
    Bus::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->createQuietly([
        'status' => Status::Completed,
    ]);
});

// ──────────────────────────────────────────────────────────────────────────────
// FireStreamFilesSyncedEvent - queues the Rust post process run for matching records
// ──────────────────────────────────────────────────────────────────────────────

it('queues a post process run for each enabled vod_stream_files_synced post-process', function () {
    $pp1 = PostProcess::factory()->create([
        'user_id' => $this->user->id,
        'event' => 'vod_stream_files_synced',
        'enabled' => true,
        'metadata' => ['local' => 'url', 'path' => 'https://example.com/hook'],
    ]);
    $pp2 = PostProcess::factory()->create([
        'user_id' => $this->user->id,
        'event' => 'vod_stream_files_synced',
        'enabled' => true,
        'metadata' => ['local' => 'url', 'path' => 'https://example.com/hook2'],
    ]);

    $this->playlist->postProcesses()->attach([$pp1->id, $pp2->id]);

    (new FireStreamFilesSyncedEvent($this->playlist, 'vod_stream_files_synced'))->handle();

    expect(fireStreamFilesPostProcessRuns())->toHaveCount(2);
});

it('queues a post process run for each enabled series_stream_files_synced post-process', function () {
    $pp = PostProcess::factory()->create([
        'user_id' => $this->user->id,
        'event' => 'series_stream_files_synced',
        'enabled' => true,
        'metadata' => ['local' => 'url', 'path' => 'https://example.com/hook'],
    ]);

    $this->playlist->postProcesses()->attach($pp->id);

    (new FireStreamFilesSyncedEvent($this->playlist, 'series_stream_files_synced'))->handle();

    expect(fireStreamFilesPostProcessRuns())->toHaveCount(1);
});

it('does not queue a post process run for disabled stream_files_synced post-processes', function () {
    $pp = PostProcess::factory()->create([
        'user_id' => $this->user->id,
        'event' => 'vod_stream_files_synced',
        'enabled' => false,
        'metadata' => ['local' => 'url', 'path' => 'https://example.com/hook'],
    ]);

    $this->playlist->postProcesses()->attach($pp->id);

    (new FireStreamFilesSyncedEvent($this->playlist, 'vod_stream_files_synced'))->handle();

    expect(fireStreamFilesPostProcessRuns())->toBeEmpty();
});

it('does not queue a post process run for a different event type', function () {
    $pp = PostProcess::factory()->create([
        'user_id' => $this->user->id,
        'event' => 'vod_stream_files_synced',
        'enabled' => true,
        'metadata' => ['local' => 'url', 'path' => 'https://example.com/hook'],
    ]);

    $this->playlist->postProcesses()->attach($pp->id);

    // Fire series event — should NOT run the VOD post-process
    (new FireStreamFilesSyncedEvent($this->playlist, 'series_stream_files_synced'))->handle();

    expect(fireStreamFilesPostProcessRuns())->toBeEmpty();
});

it('does not queue a post process run for synced post-processes', function () {
    $pp = PostProcess::factory()->create([
        'user_id' => $this->user->id,
        'event' => 'synced',
        'enabled' => true,
        'metadata' => ['local' => 'url', 'path' => 'https://example.com/hook'],
    ]);

    $this->playlist->postProcesses()->attach($pp->id);

    (new FireStreamFilesSyncedEvent($this->playlist))->handle();

    expect(fireStreamFilesPostProcessRuns())->toBeEmpty();
});

it('dispatches nothing when the playlist has no post-processes', function () {
    (new FireStreamFilesSyncedEvent($this->playlist))->handle();

    expect(fireStreamFilesPostProcessRuns())->toBeEmpty();
});
