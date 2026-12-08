<?php

/**
 * Post processes run in the Rust worker (`post-process.run`): the editor hands over the post
 * process, the playlist or EPG it runs for (with its attributes once deleted) and the sync it
 * follows. The run itself (conditions, email, webhook, script, logs) is the worker's.
 */

use App\Enums\Status;
use App\Events\SyncCompleted;
use App\Listeners\SyncListener;
use App\Models\Epg;
use App\Models\Playlist;
use App\Models\PlaylistSyncStatus;
use App\Models\PostProcess;
use App\Models\User;
use App\Services\RustWorker;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Http;
use Tests\Support\RecordingRustWorker;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();

    $this->user = User::factory()->create();
});

/**
 * The post process runs handed to the worker so far.
 *
 * @return list<array<string, mixed>>
 */
function rustPostProcessRuns(): array
{
    $worker = app(RustWorker::class);
    assert($worker instanceof RecordingRustWorker);

    return array_values(array_map(
        fn (array $pushed): array => $pushed['data'],
        array_filter($worker->pushed, fn (array $pushed): bool => $pushed['job'] === 'post-process.run'),
    ));
}

function rustPostProcessFor(User $user, string $event, bool $enabled = true): PostProcess
{
    return PostProcess::factory()->create([
        'user_id' => $user->id,
        'event' => $event,
        'enabled' => $enabled,
        'metadata' => ['local' => 'url', 'path' => 'https://example.com/hook'],
    ]);
}

it('runs a playlist\'s post processes assigned before its morph alias', function () {
    $playlist = Playlist::factory()->for($this->user)->createQuietly(['status' => Status::Completed]);
    $legacy = rustPostProcessFor($this->user, 'synced');
    $current = rustPostProcessFor($this->user, 'synced');
    // Saved under the class name, as assignments were before the `playlist` alias
    DB::table('processables')->insert(['post_process_id' => $legacy->id, 'processable_type' => Playlist::class, 'processable_id' => $playlist->id]);
    $playlist->postProcesses()->attach($current->id);

    app(RustWorker::class)->runPostProcesses($playlist, 'synced');

    expect(array_column(rustPostProcessRuns(), 'post_process_id'))->toBe([$legacy->id, $current->id]);
});

it('queues each enabled post process of the event with the sync it follows', function () {
    $playlist = Playlist::factory()->for($this->user)->createQuietly(['status' => Status::Completed]);
    $first = rustPostProcessFor($this->user, 'synced');
    $second = rustPostProcessFor($this->user, 'synced');
    $disabled = rustPostProcessFor($this->user, 'synced', enabled: false);
    $otherEvent = rustPostProcessFor($this->user, 'updated');
    $playlist->postProcesses()->attach([$first->id, $second->id, $disabled->id, $otherEvent->id]);
    $sync = PlaylistSyncStatus::create([
        'name' => $playlist->name,
        'user_id' => $this->user->id,
        'playlist_id' => $playlist->id,
        'sync_stats' => ['time' => 12.5],
    ]);

    app(RustWorker::class)->runPostProcesses($playlist, 'synced', $sync);

    expect(rustPostProcessRuns())->toBe([
        [
            'post_process_id' => $first->id,
            'target' => ['type' => 'playlist', 'id' => $playlist->id, 'attributes' => null],
            'sync_status_id' => $sync->id,
        ],
        [
            'post_process_id' => $second->id,
            'target' => ['type' => 'playlist', 'id' => $playlist->id, 'attributes' => null],
            'sync_status_id' => $sync->id,
        ],
    ]);
});

it('hands over a deleted EPG with its attributes', function () {
    $epg = Epg::factory()->for($this->user)->createQuietly([
        'name' => 'Guide',
        'status' => Status::Completed,
        'sync_time' => 4.25,
    ]);
    $postProcess = rustPostProcessFor($this->user, 'deleted');
    $epg->postProcesses()->attach($postProcess->id);

    $epg->delete();

    expect(rustPostProcessRuns())->toBe([[
        'post_process_id' => $postProcess->id,
        'target' => [
            'type' => 'epg',
            'id' => $epg->id,
            'attributes' => [
                'id' => $epg->id,
                'uuid' => (string) $epg->uuid,
                'name' => 'Guide',
                'url' => $epg->url,
                'status' => 'completed',
                'sync_time' => 4.25,
                'user_id' => $this->user->id,
            ],
        ],
        'sync_status_id' => null,
    ]])
        ->and($epg->postProcesses()->count())->toBe(0);
});

it('queues a completed sync\'s post processes from the sync listener', function () {
    $playlist = Playlist::factory()->for($this->user)->createQuietly(['status' => Status::Completed]);
    $postProcess = rustPostProcessFor($this->user, 'synced');
    $playlist->postProcesses()->attach($postProcess->id);

    (new SyncListener)->handle(new SyncCompleted($playlist));

    expect(rustPostProcessRuns())->toHaveCount(1)
        ->and(rustPostProcessRuns()[0]['post_process_id'])->toBe($postProcess->id);
});
