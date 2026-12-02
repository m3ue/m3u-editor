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
use App\Jobs\RustWorker\PlaylistImportFailed;
use App\Jobs\RustWorker\PlaylistImportStaged;
use App\Jobs\RustWorker\StartRustPlaylistChunks;
use App\Models\Bouquet;
use App\Models\Group;
use App\Models\Playlist;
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

it('queues the series discovery and completion once the channels are imported', function () {
    (new PlaylistChannelsImported)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'batch_no' => 'batch-1',
        'context' => ($this->context)([
            'live_enabled' => true,
            'vod_enabled' => true,
            'series_categories' => [
                ['category_id' => '7', 'category_name' => 'Comedy', 'auto_enable' => true],
                ['category_id' => '8', 'category_name' => 'Drama', 'auto_enable' => false],
            ],
            'previous_series_batch_no' => 'batch-0',
        ]),
    ]);

    Bus::assertChained([
        ProcessM3uImportSeriesChunk::class,
        ProcessM3uImportSeriesChunk::class,
        ProcessM3uImportComplete::class,
    ]);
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
