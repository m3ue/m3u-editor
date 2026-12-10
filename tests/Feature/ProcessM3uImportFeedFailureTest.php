<?php

use App\Enums\PlaylistSourceType;
use App\Enums\Status;
use App\Filament\Resources\Playlists\Resources\SyncRuns\SyncRunResource;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\DateFormatService;
use App\Services\RustWorker;
use App\Settings\GeneralSettings;
use Filament\Facades\Filament;
use Illuminate\Cache\RateLimiter;
use Illuminate\Routing\Middleware\ThrottleRequests;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Storage;
use Tests\TestCase;

beforeEach(function () {
    Bus::fake();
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
    $test->getJson(route('api.playlist.sync', ['uuid' => $playlist->uuid]))->assertOk();
    $pushed = app(RustWorker::class)->pushedData('playlist.import');
    $import = end($pushed);
    expect($import['playlist_id'])->toBe($playlist->id)->and($import['force'])->toBeTrue();
    $run = SyncRun::findOrFail($import['sync_run_id']);
    expect($run->trigger)->toBe('api_refresh')->and($run->status)->toBe('running');

    return $run;
}

/**
 * What the Rust worker writes when the feed can't be downloaded $seconds into the import (its
 * editor::failed(), covered by rust-worker/tests/playlist_import.rs): the run and the playlist
 * failed.
 */
function feedFailureFail(TestCase $test, Playlist $playlist, SyncRun $run, string $error, int $seconds): void
{
    $test->travel($seconds)->seconds();
    $run->update([
        'status' => 'failed',
        'phase_statuses' => ['import' => ['status' => 'failed', 'at' => now()->toIso8601String()]],
        'finished_at' => now(),
        'progress_message' => $error,
    ]);
    Playlist::withoutEvents(fn () => $playlist->update([
        'status' => Status::Failed,
        'errors' => $error,
        'progress' => 100,
        'processing' => ['live_processing' => false, 'vod_processing' => false, 'series_processing' => false],
    ]));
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

it('shows a failed feed attempt as a finished run and gives the retry its own', function () {
    $playlist = feedFailurePlaylist();
    $other = feedFailurePlaylist();
    $otherRun = SyncRun::factory()->for($other)->create();
    $otherBefore = $other->refresh()->getAttributes();
    $otherRunBefore = $otherRun->refresh()->getAttributes();

    $failed = feedFailureStart($this, $playlist);
    feedFailureFail($this, $playlist, $failed, 'Synthetic feed connection failure', 7);

    expect($failed->refresh()->duration)->toBe(7.0);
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
