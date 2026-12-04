<?php

use App\Enums\PlaylistSourceType;
use App\Enums\Status;
use App\Events\SyncCompleted;
use App\Filament\Resources\Playlists\Resources\SyncRuns\SyncRunResource;
use App\Jobs\ProcessM3uImport;
use App\Jobs\RustWorker\PlaylistImportFailed;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\DateFormatService;
use App\Services\RustWorker;
use App\Settings\GeneralSettings;
use Filament\Facades\Filament;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Cache\RateLimiter;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Routing\Middleware\ThrottleRequests;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Event;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Notification;
use Illuminate\Support\Facades\Storage;
use Tests\TestCase;

beforeEach(function () {
    Bus::fake();
    Notification::fake();
    Http::preventStrayRequests();
    Storage::fake('local');
    Storage::fake('public');
    $this->withoutVite();
    app('router')->aliasMiddleware('throttle', ThrottleRequests::class);
    config(['cache.limiter' => 'array', 'dev.max_channels' => 100, 'dev.invalidate_import' => false, 'dev.disable_sync_logs' => false]);
    app()->forgetInstance(RateLimiter::class);
    $settings = app(GeneralSettings::class);
    $settings->tmdb_auto_lookup_on_import = false;
    $settings->alerts_on_sync_invalidated = false;
    app()->instance(GeneralSettings::class, $settings);
    $this->travelTo(now()->startOfSecond());
    $this->actingAs(User::factory()->admin()->create());
    Filament::setCurrentPanel(Filament::getPanel('admin'));
    $this->syncEvents = [];
    Event::listen(SyncCompleted::class, function (SyncCompleted $event): void {
        $this->syncEvents[] = $event;
    });
});

afterEach(function () {
    $this->travelBack();
});

function feedFailurePlaylist(): Playlist
{
    return Playlist::withoutEvents(fn (): Playlist => Playlist::factory()->for(auth()->user())->create([
        'name' => 'Feed failure regression',
        'url' => 'https://feed.invalid/native.m3u',
        'xtream' => false,
        'source_type' => PlaylistSourceType::M3u,
        'is_network_playlist' => false,
        'status' => Status::Pending,
        'synced' => null,
        'errors' => null,
        'enable_channels' => true,
        'auto_sort' => false,
        'backup_before_sync' => false,
        'sync_logs_enabled' => true,
        'profiles_enabled' => false,
        'import_prefs' => ['preprocess' => false],
        'auto_probe_streams' => false,
        'auto_probe_vod_streams' => false,
        'auto_fetch_vod_metadata' => false,
        'auto_fetch_series_metadata' => false,
        'auto_sync_vod_stream_files' => false,
        'auto_sync_series_stream_files' => false,
        'auto_merge_channels_enabled' => false,
        'prefer_media_server_sources' => false,
        'find_replace_rules' => [],
        'sort_alpha_config' => [],
        'channel_enable_rules' => [],
        'auto_sync_to_custom_config' => [],
        'dynamic_groups_config' => [],
    ]));
}

function feedFailureStart(TestCase $test, Playlist $playlist): SyncRun
{
    Bus::fake();
    $test->getJson(route('api.playlist.sync', ['uuid' => $playlist->uuid]))->assertOk();
    $job = Bus::dispatched(ProcessM3uImport::class)->sole();
    expect($job->playlist->id)->toBe($playlist->id)->and($job->force)->toBeTrue();
    $run = SyncRun::findOrFail($job->syncRunId);
    expect($run->trigger)->toBe('api_refresh')->and($run->status)->toBe('running');

    return $run;
}

/**
 * Run the queued ProcessM3uImport (the hand-off to the Rust worker), then the worker's report
 * that the feed could not be downloaded, as App\Jobs\RustWorker\PlaylistImportFailed runs it.
 */
function feedFailureFail(TestCase $test, Playlist $playlist, string $error): void
{
    $job = Bus::dispatched(ProcessM3uImport::class)->sole();
    $test->travel(7)->seconds();
    app()->call([$job, 'handle']);
    $pushed = app(RustWorker::class)->pushed;
    expect(end($pushed)['job'])->toBe('playlist.import-m3u');

    $queueJob = Mockery::mock(QueueJob::class);
    $queueJob->shouldReceive('delete')->once();
    (new PlaylistImportFailed)->handle($queueJob, [
        'playlist_id' => $playlist->id,
        'batch_no' => end($pushed)['data']['options']['batch_no'],
        'result' => ['kind' => 'm3u_exception', 'message' => $error],
        'context' => end($pushed)['data']['context'],
    ]);
}

function feedFailureTimeline(TestCase $test, SyncRun $run): string
{
    $response = $test->get(SyncRunResource::getUrl('view', [
        'playlist' => $run->playlist_id, 'record' => $run->id,
    ]))->assertOk();

    $text = preg_replace('/\s+/u', ' ', html_entity_decode(strip_tags($response->getContent())));
    $run->refresh();
    expect($text)->toContain(app(DateFormatService::class)->format($run->started_at));
    if ($run->finished_at) {
        expect($text)->toContain(app(DateFormatService::class)->format($run->finished_at));
    }

    return $text;
}

it('finishes a failed feed attempt in its own run and leaves the playlist data alone', function () {
    $playlist = feedFailurePlaylist();
    $other = feedFailurePlaylist();
    $otherRun = SyncRun::factory()->for($other)->create();
    $otherBefore = $other->refresh()->getAttributes();
    $otherRunBefore = $otherRun->refresh()->getAttributes();
    $notificationsBefore = Notification::sent($playlist->user, DatabaseNotification::class)->count();

    $failed = feedFailureStart($this, $playlist);
    feedFailureFail($this, $playlist, 'Synthetic feed connection failure');

    $playlist->refresh();
    expect($playlist->status)->toBe(Status::Failed)
        ->and($playlist->progress)->toBe(100.0)
        ->and($playlist->processing['live_processing'])->toBeFalse()
        ->and($playlist->processing['vod_processing'])->toBeFalse()
        ->and($playlist->isProcessing())->toBeFalse()
        ->and($playlist->channels()->count())->toBe(0)
        ->and(Notification::sent($playlist->user, DatabaseNotification::class)->count())->toBe($notificationsBefore + 1);
    expect(count($this->syncEvents))->toBe(1)
        ->and(end($this->syncEvents)->syncRunId)->toBeNull();
    expect($failed->refresh()->status)->toBe('failed')
        ->and($failed->finished_at)->not->toBeNull()
        ->and($failed->phase_statuses['import']['status'])->toBe('failed')
        ->and($failed->progress_message)->toContain('Synthetic feed connection failure')
        ->and($failed->duration)->toBe(7.0);
    $failedBefore = $failed->getAttributes();
    $timelineBefore = $failed->phase_timeline;
    expect(feedFailureTimeline($this, $failed))->toContain('Phase Timeline', 'Failed', '7s')
        ->not->toContain('Running…', 'Resolving phases…');

    $this->travel(120)->seconds();
    expect($failed->fresh()->duration)->toBe(7.0)
        ->and($failed->getAttributes())->toBe($failedBefore)
        ->and($failed->phase_timeline)->toBe($timelineBefore);
    expect(feedFailureTimeline($this, $failed))->toContain('Failed', '7s')
        ->not->toContain('Running…', 'Resolving phases…');

    // A retry gets a run of its own
    $retry = feedFailureStart($this, $playlist->fresh());
    expect($retry->id)->not->toBe($failed->id)
        ->and($failed->fresh()->getAttributes())->toBe($failedBefore)
        ->and($other->fresh()->getAttributes())->toBe($otherBefore)
        ->and($otherRun->fresh()->getAttributes())->toBe($otherRunBefore);
});
