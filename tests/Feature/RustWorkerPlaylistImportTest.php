<?php

/**
 * The opt-in hand-off of ProcessM3uImport's Xtream import to the Rust worker, and the
 * handlers the worker queues back (App\Jobs\RustWorker). The Rust side's import is checked
 * against the PHP one by rust-worker's own tests and the recorded-provider parity runs.
 */

use App\Enums\Status;
use App\Jobs\CreateBackup;
use App\Jobs\Middleware\SkipIfSyncReset;
use App\Jobs\ProcessM3uImport;
use App\Jobs\ProcessM3uImportChunk;
use App\Jobs\ProcessM3uImportComplete;
use App\Jobs\ProcessM3uImportSeriesChunk;
use App\Jobs\RustWorker\PlaylistChannelsImported;
use App\Jobs\RustWorker\PlaylistImportCompleted;
use App\Jobs\RustWorker\PlaylistImportFailed;
use App\Jobs\RustWorker\PlaylistImportStaged;
use App\Jobs\RustWorker\PlaylistSeriesImported;
use App\Jobs\RustWorker\StartRustPlaylistChunks;
use App\Models\Bouquet;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\RustWorker;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Notification;
use Illuminate\Support\Facades\Storage;

beforeEach(function () {
    Bus::fake();
    Storage::fake('local');
    Http::preventStrayRequests();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create([
        'xtream' => true,
        'xtream_config' => [
            'url' => 'http://provider.example.test',
            'username' => 'user',
            'password' => 'pass',
            'output' => 'm3u8',
            'import_options' => ['live', 'vod', 'series'],
        ],
        'import_prefs' => ['selected_groups' => ['News'], 'selected_categories' => ['Comedy']],
        'status' => Status::Processing,
        'auto_sort' => true,
        'server_timezone' => null,
    ]));

    $this->context = fn (array $overrides = []): array => [
        'started_at' => (float) now()->subSeconds(5)->format('U.u'),
        'queued_at' => microtime(true) - 5,
        'is_new' => false,
        'sync_run_id' => null,
        'backup' => false,
        'chunk_options' => ['auto_sort' => true, 'can_merge_enabled' => true, 'epg_map_enabled' => true, 'probe_enabled' => true],
        ...$overrides,
    ];
    $this->queueJob = function (): QueueJob {
        $job = Mockery::mock(QueueJob::class);
        $job->shouldReceive('delete')->once();

        return $job;
    };
});

it('hands the Xtream import to the Rust worker with the playlist settings and snapshots', function () {
    Group::create([
        'name' => 'Sports',
        'name_internal' => 'Sports',
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'live',
        'enabled' => true,
    ]);
    $this->playlist->updateQuietly(['url_find_replace_rules' => [
        ['enabled' => true, 'find' => 'http://', 'replace_with' => 'https://', 'use_regex' => false],
        ['enabled' => false, 'find' => 'skipped'],
    ]]);

    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('runPostProcesses');
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('importXtreamPlaylist')->once()->withArgs(function (Playlist $playlist, array $options, array $context): bool {
            return $playlist->is($this->playlist)
                && $options['base_url'] === 'http://provider.example.test'
                && $options['output'] === 'm3u8'
                && $options['import_options'] === ['live', 'vod', 'series']
                && $options['selected_groups'] === ['News']
                && $options['enabled_live_groups'] === ['Sports']
                && count($options['url_rules']) === 1
                && $options['auto_sort'] === true
                && $options['folder'] === Storage::disk('local')->path($this->playlist->folder_path)
                && is_string($options['batch_no'])
                && $context['backup'] === false
                && $context['chunk_options']['auto_sort'] === true;
        })->andReturn('job-id');
    });

    (new ProcessM3uImport($this->playlist->fresh(), force: true))->handle();

    Bus::assertNotDispatched(ProcessM3uImportChunk::class);
    Bus::assertNotDispatched(ProcessM3uImportComplete::class);
});

it('applies the editor-side steps and hands the staged rows back to the worker', function () {
    $bouquet = Bouquet::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'group_selections' => ['selected_groups' => ['News']],
    ]);
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('runPostProcesses');
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('recordReset')->zeroOrMoreTimes();
        $mock->shouldReceive('importPlaylistChunks')->once()->withArgs(
            fn (array $options, array $context): bool => $options['playlist_id'] === $this->playlist->id
                && $options['batch_no'] === 'batch-1'
                && $options['live_chunks'] === 3
                && $options['auto_sort'] === true
                && $context['series_categories'][0]['category_name'] === 'Comedy'
                && $context['previous_series_batch_no'] === 'batch-0'
        );
    });

    (new PlaylistImportStaged)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'batch_no' => 'batch-1',
        'deferred' => [
            'user_info' => ['user_info' => ['auth' => 1], 'server_info' => ['timezone' => 'Europe/London']],
            'import_prefs' => ['selected_groups' => ['World News']],
            'renames' => [['live', [['News', 'World News']]]],
            'new_group_names' => [['live', []], ['vod', []]],
        ],
        'result' => [
            'outcome' => 'staged',
            'stage_file' => '/tmp/stage.jsonl',
            'live_enabled' => true,
            'vod_enabled' => true,
            'live_chunks' => 3,
            'vod_chunks' => 0,
            'series_categories' => [['category_id' => '7', 'category_name' => 'Comedy', 'auto_enable' => false]],
            'previous_series_batch_no' => 'batch-0',
        ],
        'context' => ($this->context)(),
    ]);

    $playlist = $this->playlist->fresh();
    expect($playlist->xtream_status['user_info']['auth'])->toBe(1)
        ->and($playlist->server_timezone)->toBe('Europe/London')
        ->and($playlist->import_prefs['selected_groups'])->toBe(['World News'])
        ->and($bouquet->fresh()->group_selections['selected_groups'])->toBe(['World News']);
});

it('runs the pre-sync backup before handing the rows back', function () {
    (new PlaylistImportStaged)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'batch_no' => 'batch-1',
        'deferred' => [],
        'result' => [
            'outcome' => 'staged',
            'stage_file' => '/tmp/stage.jsonl',
            'live_enabled' => true,
            'vod_enabled' => false,
            'live_chunks' => 1,
            'vod_chunks' => 0,
            'series_categories' => [],
            'previous_series_batch_no' => null,
        ],
        'context' => ($this->context)(['backup' => true]),
    ]);

    Bus::assertChained([CreateBackup::class, StartRustPlaylistChunks::class]);
});

it('completes a preprocessing run', function () {
    Notification::fake();

    (new PlaylistImportStaged)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'batch_no' => 'batch-1',
        'deferred' => [],
        'result' => ['outcome' => 'preprocessed', 'live_enabled' => true, 'vod_enabled' => false],
        'context' => ($this->context)(),
    ]);

    $playlist = $this->playlist->fresh();
    expect($playlist->status)->toBe(Status::Completed)
        ->and((float) $playlist->progress)->toEqual(100)
        ->and((float) $playlist->vod_progress)->toEqual(0);
    Notification::assertSentTo($this->user, DatabaseNotification::class);
});

it('drops the import when the sync was reset after it was queued', function () {
    $context = ($this->context)();
    SkipIfSyncReset::recordReset($this->playlist);
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('runPostProcesses');
        $mock->shouldReceive('isEnabled')->andReturnFalse();
        $mock->shouldNotReceive('importPlaylistChunks');
    });

    (new PlaylistImportStaged)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'batch_no' => 'batch-1',
        'deferred' => ['import_prefs' => ['selected_groups' => ['Changed']]],
        'result' => ['outcome' => 'staged', 'stage_file' => '/tmp/none.jsonl', 'live_enabled' => true, 'vod_enabled' => true, 'live_chunks' => 0, 'vod_chunks' => 0, 'series_categories' => [], 'previous_series_batch_no' => null],
        'context' => $context,
    ]);

    expect($this->playlist->fresh()->import_prefs['selected_groups'])->toBe(['News']);
});

it('hands the series categories to the worker and announces the series sync', function () {
    Notification::fake();
    $categories = [
        ['category_id' => '7', 'category_name' => 'Comedy', 'auto_enable' => true],
        ['category_id' => '8', 'category_name' => 'Drama', 'auto_enable' => false],
    ];
    $this->mock(RustWorker::class, function ($mock) use ($categories) {
        $mock->shouldReceive('runPostProcesses');
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('importPlaylistSeries')->once()->withArgs(
            fn (Playlist $playlist, string $batchNo, array $sent, array $context): bool => $playlist->is($this->playlist)
                && $batchNo === 'batch-1'
                && $sent === $categories
                && $context['previous_series_batch_no'] === 'batch-0'
        );
    });

    (new PlaylistChannelsImported)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'batch_no' => 'batch-1',
        'context' => ($this->context)([
            'live_enabled' => true,
            'vod_enabled' => true,
            'series_categories' => $categories,
            'previous_series_batch_no' => 'batch-0',
        ]),
    ]);

    Bus::assertNotDispatched(ProcessM3uImportSeriesChunk::class);
    Bus::assertNotDispatched(ProcessM3uImportComplete::class);
    $playlist = $this->playlist->fresh();
    expect($playlist->processing['series_processing'])->toBeTrue()
        ->and((float) $playlist->series_progress)->toEqual(0);
    Notification::assertSentTo($this->user, DatabaseNotification::class);
});

it('hands the completion to the worker once the series are imported', function () {
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('runPostProcesses');
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('recordReset')->zeroOrMoreTimes();
        $mock->shouldReceive('completeImport')->once()->withArgs(
            fn (ProcessM3uImportComplete $job, array $context): bool => $job->batchNo === 'batch-1'
                && $job->runningLiveImport
                && ! $job->runningVodImport
                && $job->runningSeriesImport
                && $job->previousSeriesBatchNo === 'batch-0'
                && $job->start->tzName === date_default_timezone_get()
        );
    });

    (new PlaylistSeriesImported)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'batch_no' => 'batch-1',
        'result' => null,
        'context' => ($this->context)([
            'live_enabled' => true,
            'vod_enabled' => false,
            'series_categories' => [['category_id' => '7', 'category_name' => 'Comedy', 'auto_enable' => false]],
            'previous_series_batch_no' => 'batch-0',
        ]),
    ]);

    Bus::assertNotDispatched(ProcessM3uImportComplete::class);
});

it('hands the completion to the worker straight away when there are no series to import', function () {
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('runPostProcesses');
        $mock->shouldReceive('completeImport')->once()->withArgs(
            fn (ProcessM3uImportComplete $job): bool => ! $job->runningSeriesImport
        );
    });

    (new PlaylistChannelsImported)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'batch_no' => 'batch-1',
        'context' => ($this->context)([
            'live_enabled' => true,
            'vod_enabled' => true,
            'series_categories' => [],
            'previous_series_batch_no' => null,
        ]),
    ]);
});

it('finishes a completed import: status, notification, auto-sync rules and the pipeline', function () {
    Notification::fake();
    $this->playlist->updateQuietly(['auto_sync_to_custom_config' => [
        ['type' => 'series_categories', 'groups' => [5, 6]],
    ]]);

    (new PlaylistImportCompleted)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'batch_no' => 'batch-1',
        'result' => ['outcome' => 'completed', 'completed_in' => 12.5, 'removed_category_ids' => [5]],
        'context' => ($this->context)([
            'live_enabled' => true,
            'vod_enabled' => false,
            'series_categories' => [],
            'previous_series_batch_no' => null,
        ]),
    ]);

    $playlist = $this->playlist->fresh();
    expect($playlist->status)->toBe(Status::Completed)
        ->and((float) $playlist->sync_time)->toEqual(12.5)
        ->and((float) $playlist->progress)->toEqual(100)
        ->and($playlist->auto_sync_to_custom_config[0]['groups'])->toBe([6])
        ->and(SyncRun::where('playlist_id', $playlist->id)->exists())->toBeTrue();
    Notification::assertSentTo($this->user, DatabaseNotification::class);
});

it('fails an invalidated import', function () {
    Notification::fake();

    (new PlaylistImportCompleted)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'batch_no' => 'batch-1',
        'result' => ['outcome' => 'canceled', 'completed_in' => 3.0, 'reason' => 'too many removed', 'message' => 'Playlist Sync Invalidated: too many removed'],
        'context' => ($this->context)([
            'live_enabled' => true,
            'vod_enabled' => true,
            'series_categories' => [],
            'previous_series_batch_no' => null,
        ]),
    ]);

    $playlist = $this->playlist->fresh();
    expect($playlist->status)->toBe(Status::Failed)
        ->and($playlist->errors)->toBe('Playlist Sync Invalidated: too many removed');
    Notification::assertSentTo($this->user, DatabaseNotification::class);
});

it('reports a provider error like sendError()', function () {
    Notification::fake();

    (new PlaylistImportFailed)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'batch_no' => 'batch-1',
        'deferred' => [],
        'result' => ['kind' => 'send_error', 'message' => 'Error processing Live categories: nope', 'error' => 'nope'],
        'context' => ($this->context)(),
    ]);

    $playlist = $this->playlist->fresh();
    expect($playlist->status)->toBe(Status::Failed)
        ->and($playlist->errors)->toBe('nope');
    Notification::assertSentTo($this->user, DatabaseNotification::class);
});

it('reports a failed chunk import like the import chain catch', function () {
    Notification::fake();

    (new PlaylistImportFailed)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'batch_no' => 'batch-1',
        'result' => ['kind' => 'chain', 'message' => 'database went away'],
        'context' => ($this->context)(),
    ]);

    $playlist = $this->playlist->fresh();
    expect($playlist->status)->toBe(Status::Failed)
        ->and($playlist->errors)->toBe("Error processing \"{$playlist->name}\": database went away")
        ->and((float) $playlist->progress)->toEqual(100);
});

it('hands an M3U import to the Rust worker with where to read the playlist', function () {
    $this->playlist->updateQuietly([
        'xtream' => false,
        'url' => 'http://provider.example.test/get.php?type=m3u plus',
        'import_prefs' => ['ignored_file_types' => ['.mkv']],
    ]);
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('runPostProcesses');
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('importM3uPlaylist')->once()->withArgs(function (Playlist $playlist, array $options, array $context): bool {
            return $playlist->is($this->playlist)
                && $options['source'] === ['type' => 'download', 'url' => 'http://provider.example.test/get.php?type=m3u%20plus', 'timeout_seconds' => (int) config('dev.playlist_download_timeout', 900)]
                && $options['file'] === Storage::disk('local')->path($this->playlist->file_path)
                && $options['ignored_file_types'] === ['.mkv']
                && $options['max_items'] === config('dev.max_channels') + 1
                && $context['mode'] === 'm3u';
        })->andReturn('job-id');
    });

    (new ProcessM3uImport($this->playlist->fresh(), force: true))->handle();

    Bus::assertNotDispatched(ProcessM3uImportChunk::class);
});

it('reads an uploaded M3U file from local storage', function () {
    Storage::disk('local')->put('uploads/list.m3u', "#EXTM3U\n");
    $this->playlist->updateQuietly(['xtream' => false, 'url' => null, 'uploads' => 'uploads/list.m3u']);
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('runPostProcesses');
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('importM3uPlaylist')->once()->withArgs(
            fn (Playlist $playlist, array $options): bool => $options['source'] === ['type' => 'file', 'path' => Storage::disk('local')->path('uploads/list.m3u')]
        )->andReturn('job-id');
    });

    (new ProcessM3uImport($this->playlist->fresh(), force: true))->handle();
});

it('warns about rejected M3U lines and hands the staged rows back', function () {
    Notification::fake();
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('runPostProcesses');
        $mock->shouldReceive('importPlaylistChunks')->once()->withArgs(
            fn (array $options, array $context): bool => $options['live_chunks'] === 2
                && $options['vod_chunks'] === 0
                && $context['mode'] === 'm3u'
                && $context['max_hit'] === true
        );
    });

    (new PlaylistImportStaged)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'batch_no' => 'batch-1',
        'deferred' => [],
        'result' => ['outcome' => 'staged', 'mode' => 'm3u', 'stage_file' => '/tmp/stage.jsonl', 'live_chunks' => 2, 'max_hit' => true, 'parse_errors' => ['Line 3: bad']],
        'context' => ($this->context)(['mode' => 'm3u']),
    ]);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), 'Line 3: bad'));
});

it('hands only the completion to the worker after an M3U import', function () {
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('runPostProcesses');
        $mock->shouldReceive('completeImport')->once()->withArgs(
            fn (ProcessM3uImportComplete $job): bool => $job->maxHit
                && $job->batchNo === 'batch-1'
                && $job->runningLiveImport
                && $job->runningVodImport
        );
        $mock->shouldNotReceive('importPlaylistSeries');
    });

    (new PlaylistChannelsImported)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'batch_no' => 'batch-1',
        'context' => ($this->context)(['mode' => 'm3u', 'max_hit' => true]),
    ]);
});

it('reports an unreadable M3U file', function () {
    Notification::fake();

    (new PlaylistImportFailed)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'batch_no' => 'batch-1',
        'result' => ['kind' => 'invalid_file'],
        'context' => ($this->context)(['mode' => 'm3u']),
    ]);

    $playlist = $this->playlist->fresh();
    expect($playlist->status)->toBe(Status::Failed)
        ->and($playlist->errors)->toStartWith('Invalid playlist file.')
        ->and((float) $playlist->progress)->toEqual(100);
});

it('leaves the playlist alone when the M3U import dies like the PHP job would', function () {
    (new PlaylistImportFailed)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'batch_no' => 'batch-1',
        'result' => ['kind' => 'fatal', 'message' => 'getPath(): Return value must be of type string, null returned'],
        'context' => ($this->context)(['mode' => 'm3u']),
    ]);

    expect($this->playlist->fresh()->status)->toBe(Status::Processing);
});
