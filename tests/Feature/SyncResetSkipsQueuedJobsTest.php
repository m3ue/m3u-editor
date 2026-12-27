<?php

use App\Enums\EpgSourceType;
use App\Enums\Status;
use App\Enums\SyncRunStatus;
use App\Exceptions\SchedulesDirectAuthBlockedException;
use App\Exceptions\SchedulesDirectRateLimitException;
use App\Filament\Resources\EpgMaps\Pages\ListEpgMaps;
use App\Filament\Resources\Epgs\Pages\ListEpgs;
use App\Filament\Resources\Playlists\Pages\EditPlaylist;
use App\Filament\Resources\Playlists\Pages\ListPlaylists;
use App\Jobs\MapPlaylistChannelsToEpg;
use App\Jobs\Middleware\SkipIfSyncReset;
use App\Jobs\ProcessEpgImport;
use App\Jobs\ProcessEpgImportChunk;
use App\Jobs\ProcessM3uImport;
use App\Models\Epg;
use App\Models\EpgMap;
use App\Models\Job;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\SchedulesDirectService;
use App\Services\SyncPipelineService;
use Filament\Actions\Testing\TestAction;
use Illuminate\Http\Client\Request;
use Illuminate\Notifications\SendQueuedNotifications;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Pipeline;
use Illuminate\Support\Facades\Queue;
use Illuminate\Support\Facades\Storage;
use Livewire\Livewire;
use Tests\Support\RecordsSyncStepJob;

/**
 * Whether $job would run, or be skipped by its own middleware (#1806).
 */
function syncResetGuardLetsJobRun(object $job): bool
{
    return Pipeline::send($job)
        ->through($job->middleware())
        ->then(fn (): bool => true) === true;
}

beforeEach(function () {
    // Import rows go to the jobs connection, which is a real file even in tests
    $this->tempJobsDb = sys_get_temp_dir().'/jobs_test_'.uniqid('', true).'.sqlite';
    touch($this->tempJobsDb);
    config(['database.connections.jobs.database' => $this->tempJobsDb]);
    DB::purge('jobs');
    (require database_path('migrations/2025_02_13_215803_create_jobs_table.php'))->up();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create());
    $this->epg = Epg::withoutEvents(fn () => Epg::factory()->for($this->user)->create());
});

afterEach(function () {
    DB::purge('jobs');
    config(['database.connections.jobs.database' => database_path('jobs.sqlite')]);
    foreach (glob($this->tempJobsDb.'*') as $path) {
        @unlink($path);
    }
});

it('drops the rest of a sync chain once the playlist is reset mid-run', function () {
    $guard = new SkipIfSyncReset(Playlist::class, $this->playlist->id, microtime(true));

    // The default queue connection is Redis even in tests, so run the chain inline
    Bus::chain($guard->guard([
        new RecordsSyncStepJob('first', resetPlaylistId: $this->playlist->id),
        new RecordsSyncStepJob('second'),
        new RecordsSyncStepJob('third'),
    ]))->onConnection('sync')->dispatch();

    expect(cache('sync-steps'))->toBe(['first']);
});

it('runs a sync queued after the reset, and runs as before with no reset', function (bool $resetFirst) {
    if ($resetFirst) {
        SkipIfSyncReset::recordReset($this->playlist);
    }

    $guard = new SkipIfSyncReset(Playlist::class, $this->playlist->id, microtime(true));
    Bus::chain($guard->guard([new RecordsSyncStepJob('first'), new RecordsSyncStepJob('second')]))->onConnection('sync')->dispatch();

    expect(cache('sync-steps'))->toBe(['first', 'second']);
})->with([
    'reset before the sync was queued' => true,
    'no reset recorded' => false,
]);

it('only skips syncs of the model that was reset', function () {
    $otherPlaylist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create());
    $queued = new ProcessM3uImport($this->playlist, force: true);

    SkipIfSyncReset::recordReset($otherPlaylist);
    SkipIfSyncReset::recordReset($this->epg);

    expect(syncResetGuardLetsJobRun($queued))->toBeTrue();
});

it('cancels the running sync when a playlist is reset', function (string $action) {
    Queue::fake();
    $this->actingAs($this->user);
    $this->playlist->update([
        'status' => Status::Processing,
        'processing' => ['live_processing' => true, 'vod_processing' => false, 'series_processing' => false],
    ]);
    $run = SyncRun::factory()->for($this->playlist)->create([
        'status' => SyncRunStatus::Running->value,
        'started_at' => now()->subHour(),
        'finished_at' => null,
    ]);
    $queuedImport = new ProcessM3uImport($this->playlist, force: true, syncRunId: $run->id);

    Livewire::test(EditPlaylist::class, ['record' => $this->playlist->id])
        ->callAction($action);

    $run->refresh();
    expect($run->status)->toBe(SyncRunStatus::Cancelled->value)
        ->and($run->finished_at)->not->toBeNull()
        ->and(syncResetGuardLetsJobRun($queuedImport))->toBeFalse();

    // The next sync gets its own run instead of attaching to the cancelled one, and runs
    $nextRun = app(SyncPipelineService::class)->startImport($this->playlist->fresh());
    expect($nextRun->id)->not->toBe($run->id)
        ->and(syncResetGuardLetsJobRun(new ProcessM3uImport($this->playlist->fresh(), force: true, syncRunId: $nextRun->id)))->toBeTrue();
})->with(['reset', 'reset_processing']);

it('cancels the running sync of every playlist reset in bulk', function () {
    Queue::fake();
    $this->actingAs($this->user);
    // Processing playlists can't be selected for bulk actions; the post-import phases still run on a Running SyncRun
    $this->playlist->update(['status' => Status::Completed]);
    $run = SyncRun::factory()->for($this->playlist)->create([
        'status' => SyncRunStatus::Running->value,
        'started_at' => now()->subHour(),
        'finished_at' => null,
    ]);

    Livewire::test(ListPlaylists::class)
        ->selectTableRecords([$this->playlist])
        ->callAction(TestAction::make('reset')->table()->bulk());

    expect($run->fresh()->status)->toBe(SyncRunStatus::Cancelled->value);
});

it('skips an EPG import queued before the EPG was reset', function () {
    Queue::fake();
    $this->actingAs($this->user);
    $this->epg->update(['status' => Status::Processing, 'processing' => true]);
    $queuedImport = new ProcessEpgImport($this->epg, force: true);

    Livewire::test(ListEpgs::class)
        ->callAction(TestAction::make('reset')->table($this->epg));

    expect(syncResetGuardLetsJobRun($queuedImport))->toBeFalse()
        ->and(syncResetGuardLetsJobRun(new ProcessEpgImport($this->epg->fresh(), force: true)))->toBeTrue();
});

it('skips the previous run of an EPG map once it is restarted', function () {
    Queue::fake();
    Bus::fake([MapPlaylistChannelsToEpg::class]);
    $this->actingAs($this->user);
    $map = EpgMap::factory()->create([
        'epg_id' => $this->epg->id,
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'status' => Status::Processing,
        'processing' => true,
    ]);
    $previousRun = new MapPlaylistChannelsToEpg(epg: $this->epg->id, playlist: $this->playlist->id, epgMapId: $map->id);

    Livewire::test(ListEpgMaps::class)
        ->callAction(TestAction::make('restart')->table($map));

    expect(syncResetGuardLetsJobRun($previousRun))->toBeFalse();
    Bus::assertDispatched(MapPlaylistChannelsToEpg::class, fn (MapPlaylistChannelsToEpg $job) => syncResetGuardLetsJobRun($job));
});

/**
 * Import $playlist from a faked provider. With $resetDuring, the user resets it
 * while the first request whose URL contains that text is being answered (#1990).
 */
function importWithResetDuring(Playlist $playlist, ?string $resetDuring, int $status = 200): void
{
    Http::preventStrayRequests();
    Http::fake(function (Request $request) use ($playlist, $resetDuring, $status) {
        $isResetRequest = $resetDuring !== null && str_contains($request->url(), $resetDuring);
        if ($isResetRequest) {
            app(SyncPipelineService::class)->cancelActiveRuns($playlist);
            Playlist::withoutEvents(fn () => Playlist::find($playlist->id)->update(['status' => Status::Pending, 'progress' => 0, 'vod_progress' => 0]));
        }

        return Http::response(match (true) {
            str_contains($request->url(), 'list.m3u') => "#EXTM3U\n#EXTINF:-1 tvg-id=\"qa.orchard\" group-title=\"East\",Orchard Radio\nhttp://203.0.113.10/live/orchard.ts\n",
            str_contains($request->url(), '_categories') => [['category_id' => '1', 'category_name' => 'East']],
            str_contains($request->url(), '_streams') => [['name' => 'Orchard', 'stream_id' => 1, 'category_id' => '1']],
            default => ['user_info' => ['auth' => 1], 'server_info' => []],
        }, $isResetRequest ? $status : 200);
    });

    (new ProcessM3uImport($playlist, force: true))->handle();
}

/**
 * @param  array<string, mixed>  $attributes
 */
function playlistToReset(User $user, array $attributes): Playlist
{
    return Playlist::withoutEvents(fn () => Playlist::factory()->for($user)->create([
        'xtream' => false,
        'import_prefs' => [],
        'progress' => 0,
        'vod_progress' => 0,
        'errors' => null,
        ...$attributes,
    ]))->fresh();
}

/**
 * @param  list<string>  $importOptions
 * @return array<string, mixed>
 */
function xtreamSourceToReset(array $importOptions): array
{
    return [
        'xtream' => true,
        'xtream_config' => [
            'url' => 'http://203.0.113.10',
            'username' => 'a',
            'password' => 'b',
            'import_options' => $importOptions,
        ],
    ];
}

dataset('downloads to reset', [
    'm3u' => [['url' => 'http://203.0.113.10/list.m3u'], 'list.m3u'],
    'xtream live categories' => [fn (): array => xtreamSourceToReset(['live']), 'get_live_categories'],
    'xtream live streams' => [fn (): array => xtreamSourceToReset(['live']), 'get_live_streams'],
    'xtream vod categories' => [fn (): array => xtreamSourceToReset(['vod']), 'get_vod_categories'],
    'xtream vod streams' => [fn (): array => xtreamSourceToReset(['vod']), 'get_vod_streams'],
    'xtream series categories' => [fn (): array => xtreamSourceToReset(['series']), 'get_series_categories'],
]);

it('changes nothing when a download ends after a reset', function (array $source, string $resetDuring, int $status) {
    Bus::fake();
    Storage::fake('local');
    $playlist = playlistToReset($this->user, $source);
    Storage::disk('local')->put($playlist->file_path, 'saved by the next sync');

    importWithResetDuring($playlist, $resetDuring, $status);

    $playlist->refresh();
    expect($playlist->status)->toBe(Status::Pending)
        ->and((int) $playlist->progress)->toBe(0)
        ->and((int) $playlist->vod_progress)->toBe(0)
        ->and($playlist->errors)->toBeNull()
        ->and($playlist->groups()->count())->toBe(0)
        ->and($playlist->sourceGroups()->count())->toBe(0)
        ->and($playlist->categories()->count())->toBe(0)
        ->and(Job::count())->toBe(0)
        ->and($this->user->notifications()->count())->toBe(0)
        ->and(Storage::disk('local')->get($playlist->file_path))->toBe('saved by the next sync');
    Bus::assertNothingDispatched();
})->with('downloads to reset')->with(['answered' => 200, 'failed' => 404]);

it('adds no groups when a category download ends after a reset', function (string $type) {
    Bus::fake();
    Storage::fake('local');
    $playlist = playlistToReset($this->user, [
        ...xtreamSourceToReset([$type]),
        'import_prefs' => ['import_via_category' => true],
    ]);

    importWithResetDuring($playlist, "get_{$type}_streams");

    $playlist->refresh();
    expect($playlist->status)->toBe(Status::Pending)
        ->and((int) $playlist->progress)->toBeLessThan(10)
        ->and((int) $playlist->vod_progress)->toBeLessThan(10)
        ->and($playlist->groups()->count())->toBe(0);
    Bus::assertNothingDispatched();
})->with(['live', 'vod']);

it('imports as before when the reset came before the sync was queued', function (array $source) {
    Bus::fake();
    Storage::fake('local');
    $playlist = playlistToReset($this->user, $source);
    SkipIfSyncReset::recordReset($playlist);

    importWithResetDuring($playlist, null);

    expect($playlist->groups()->pluck('name')->all())->toBe(['East']);
})->with([
    'm3u' => [['url' => 'http://203.0.113.10/list.m3u']],
    'xtream' => [fn (): array => xtreamSourceToReset(['live'])],
]);

it('marks the playlist failed when a download fails without a reset', function () {
    Bus::fake();
    Storage::fake('local');
    $playlist = playlistToReset($this->user, ['url' => 'http://203.0.113.10/list.m3u']);
    Http::fake(['*' => Http::response('', 404)]);

    (new ProcessM3uImport($playlist, force: true))->handle();

    expect($playlist->fresh()->status)->toBe(Status::Failed);
});

/**
 * The user resets $epg, as the "Reset status" action does.
 */
function resetEpgSync(Epg $epg): void
{
    SkipIfSyncReset::recordReset($epg);
    Epg::withoutEvents(fn () => Epg::find($epg->id)->update(['status' => Status::Pending, 'processing' => false, 'progress' => 0, 'sd_progress' => 0]));
}

/**
 * @param  array<string, mixed>  $attributes
 */
function epgToReset(User $user, array $attributes): Epg
{
    Bus::fake();
    Storage::fake('local');
    $epg = Epg::factory()->for($user)->createQuietly([
        'auto_resync_on_failure' => true,
        'auto_resync_retries' => 3,
        'resync_attempt' => 0,
        ...$attributes,
    ])->fresh();
    Storage::disk('local')->put($epg->file_path, 'the current guide');

    return $epg;
}

function expectEpgLeftAsReset(Epg $epg): void
{
    $epg->refresh();
    expect($epg->status)->toBe(Status::Pending)
        ->and($epg->processing)->toBeFalse()
        ->and((int) $epg->progress)->toBe(0)
        ->and($epg->errors)->toBeNull()
        ->and($epg->resync_attempt)->toBe(0)
        ->and(Job::count())->toBe(0)
        ->and(Storage::disk('local')->get($epg->file_path))->toBe('the current guide');

    // Only the notification SchedulesDirect syncs start with, and no import or resync
    $titles = Bus::dispatched(SendQueuedNotifications::class)->map(fn ($job) => $job->notification->data['title']);
    expect($titles->diff(['Starting SchedulesDirect Data Sync'])->all())->toBe([]);
    Bus::assertNotDispatched(ProcessEpgImport::class);
    Bus::assertNotDispatched(ProcessEpgImportChunk::class);
}

const RESET_TEST_XMLTV = '<?xml version="1.0"?><tv><channel id="one.test"><display-name>One</display-name></channel></tv>';

it('changes nothing when an EPG download ends after a reset', function (int $status) {
    $epg = epgToReset($this->user, ['url' => 'http://203.0.113.10/guide.xml']);
    $nextDownload = "{$epg->file_path}.download";
    Http::fake(function () use ($epg, $nextDownload, $status) {
        resetEpgSync($epg);

        // The next sync downloads to the same path
        Storage::disk('local')->put($nextDownload, 'the next sync');

        return Http::response(RESET_TEST_XMLTV, $status);
    });

    (new ProcessEpgImport($epg, force: true))->handle(app(SchedulesDirectService::class));

    expectEpgLeftAsReset($epg);
    expect(Storage::disk('local')->exists($nextDownload))->toBeTrue();
})->with(['answered' => 200, 'failed' => 404]);

it('keeps the guide when an EPG is reset while its channels are read', function () {
    $epg = epgToReset($this->user, ['url' => 'http://203.0.113.10/guide.xml']);
    Http::fake(['*' => Http::response(RESET_TEST_XMLTV)]);
    Job::created(fn () => resetEpgSync($epg));

    (new ProcessEpgImport($epg, force: true))->handle(app(SchedulesDirectService::class));

    expectEpgLeftAsReset($epg);
});

it('keeps the guide when a merged EPG is reset while it is built', function () {
    $epg = epgToReset($this->user, ['is_merged' => true, 'url' => null]);
    $source = Epg::factory()->for($this->user)->createQuietly(['url' => 'http://203.0.113.10/guide.xml']);
    $epg->sourceEpgs()->attach($source->id, ['sort_order' => 0]);
    Storage::disk('local')->put($source->file_path, RESET_TEST_XMLTV);
    Epg::retrieved(function (Epg $retrieved) use ($epg, $source) {
        if ($retrieved->id === $source->id) {
            resetEpgSync($epg);
        }
    });

    (new ProcessEpgImport($epg, force: true))->handle(app(SchedulesDirectService::class));

    expectEpgLeftAsReset($epg);
    expect(Storage::disk('local')->files($epg->folder_path))->toBe([$epg->file_path]);
});

it('leaves a SchedulesDirect EPG as reset when its sync ends afterwards', function (string $outcome) {
    $epg = epgToReset($this->user, [
        'source_type' => EpgSourceType::SCHEDULES_DIRECT,
        'sd_username' => 'person@example.com',
        'sd_password' => 'secret',
        'url' => null,
    ]);
    $this->mock(SchedulesDirectService::class)->shouldReceive('syncEpgData')->once()
        ->andReturnUsing(function () use ($epg, $outcome) {
            resetEpgSync($epg);
            match ($outcome) {
                'finished' => null,
                'failed' => throw new Exception('No lineup'),
                'server error' => throw new SchedulesDirectRateLimitException(now()->addHour(), reason: SchedulesDirectRateLimitException::REASON_SERVER_ERROR),
                'login rejected' => throw new SchedulesDirectAuthBlockedException('Account expired'),
            };
        });

    (new ProcessEpgImport($epg, force: true))->handle(app(SchedulesDirectService::class));

    expectEpgLeftAsReset($epg);
})->with(['finished', 'failed', 'server error', 'login rejected']);

it('imports an EPG as before when the reset came before the sync was queued', function () {
    $epg = epgToReset($this->user, ['url' => 'http://203.0.113.10/guide.xml']);
    SkipIfSyncReset::recordReset($epg);
    Http::fake(['*' => Http::response(RESET_TEST_XMLTV)]);

    (new ProcessEpgImport($epg, force: true))->handle(app(SchedulesDirectService::class));

    expect((int) $epg->fresh()->progress)->toBe(15)
        ->and(Storage::disk('local')->files($epg->folder_path))->toBe([$epg->file_path])
        ->and(Storage::disk('local')->get($epg->file_path))->toBe(RESET_TEST_XMLTV);
});

it('stops a SchedulesDirect sync at the request the EPG is reset during', function (string $resetDuring, int $status, array $requested) {
    $epg = epgToReset($this->user, [
        'source_type' => EpgSourceType::SCHEDULES_DIRECT,
        'sd_username' => 'person@example.com',
        'sd_password' => 'secret',
        'sd_token' => 'token',
        'sd_token_expires_at' => now()->addHours(6),
        'sd_lineup_ids' => ['USA-A'],
        'sd_days_to_import' => 1,
        'sd_progress' => 0,
        'sd_station_ids' => ['before'],
        'url' => null,
    ]);
    $today = now()->format('Y-m-d');
    $paths = [];
    Http::fake(function (Request $request) use ($epg, $today, $resetDuring, $status, &$paths) {
        $paths[] = $path = str($request->url())->after('/20141201/')->toString();
        if ($path === $resetDuring) {
            resetEpgSync($epg);
        }

        return Http::response(match ($path) {
            'status' => ['code' => 0, 'lineups' => []],
            'lineups/USA-A' => [
                'map' => [['stationID' => '1', 'channel' => '1']],
                'stations' => [['stationID' => '1', 'name' => 'One']],
            ],
            'schedules/md5' => ['1' => [$today => ['code' => 0, 'md5' => 'schedule-md5']]],
            'schedules' => [[
                'stationID' => '1',
                'programs' => [['programID' => 'EP0000000001', 'airDateTime' => "{$today}T00:00:00Z", 'duration' => 3600, 'md5' => 'program-md5']],
                'metadata' => ['startDate' => $today, 'md5' => 'schedule-md5'],
            ]],
            'programs' => [['programID' => 'EP0000000001', 'md5' => 'program-md5', 'titles' => [['title120' => 'Show']]]],
        }, $path === $resetDuring ? $status : 200);
    });

    (new ProcessEpgImport($epg, force: true))->handle(app(SchedulesDirectService::class));

    expect($paths)->toBe($requested);
    if ($resetDuring === 'never') {
        expect((int) $epg->fresh()->sd_progress)->toBe(100)
            ->and(Storage::disk('local')->get($epg->file_path))->toContain('Show');

        return;
    }

    expectEpgLeftAsReset($epg);
    expect((int) $epg->sd_progress)->toBe(0)
        ->and($epg->sd_errors)->toBeNull()
        ->and($epg->sd_last_sync)->toBeNull()
        ->and($epg->sd_station_ids)->toBe($resetDuring === 'lineups/USA-A' ? ['before'] : ['1'])
        ->and(Storage::disk('local')->exists("{$epg->file_path}.download"))->toBeFalse();
})->with([
    'lineup' => ['lineups/USA-A', 200, ['status', 'lineups/USA-A']],
    'failed lineup' => ['lineups/USA-A', 400, ['status', 'lineups/USA-A']],
    'schedules' => ['schedules', 200, ['status', 'lineups/USA-A', 'schedules/md5', 'schedules']],
    'programs' => ['programs', 200, ['status', 'lineups/USA-A', 'schedules/md5', 'schedules', 'programs']],
    'no reset' => ['never', 200, ['status', 'lineups/USA-A', 'schedules/md5', 'schedules', 'programs']],
]);
