<?php

use App\Enums\SeriesProbeScope;
use App\Events\PlaylistCreated;
use App\Events\PlaylistUpdated;
use App\Filament\Resources\Playlists\Pages\EditPlaylist;
use App\Models\Episode;
use App\Models\Playlist;
use App\Models\Season;
use App\Models\Series;
use App\Models\User;
use Illuminate\Support\Facades\Event;
use Illuminate\Support\Facades\File;
use Illuminate\Support\Facades\Notification;
use Livewire\Livewire;

/**
 * Covers issue #1575 (failed probes recorded, retried after a window, circuit breaker) and
 * issue #1576 (sampled series probing that reuses one episode's stats per season/series).
 */
beforeEach(function () {
    Event::fake([PlaylistCreated::class, PlaylistUpdated::class]);
    Notification::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->createQuietly();

    // A fake ffprobe on PATH: URLs containing "fail" exit non-zero, anything else reports a
    // single 1080p h264 stream. Items with no URL never reach ffprobe at all.
    $this->fakeBinDir = storage_path('app/testing-fake-ffprobe');
    File::ensureDirectoryExists($this->fakeBinDir);
    File::put($this->fakeBinDir.'/ffprobe', <<<'SH'
#!/bin/sh
for last; do :; done
case "$last" in
    *fail*) exit 1 ;;
esac
echo '{"streams":[{"codec_type":"video","codec_name":"h264","width":1920,"height":1080}]}'
SH);
    chmod($this->fakeBinDir.'/ffprobe', 0755);

    $this->originalPath = getenv('PATH');
    putenv('PATH='.$this->fakeBinDir.PATH_SEPARATOR.$this->originalPath);
});

afterEach(function () {
    putenv('PATH='.$this->originalPath);
    File::deleteDirectory($this->fakeBinDir);
});

// ── Playlist form ──────────────────────────────────────────────────────────

it('saves the probe retry, breaker and series scope settings from the playlist form', function () {
    $this->actingAs($this->user);

    Livewire::test(EditPlaylist::class, ['record' => $this->playlist->id])
        ->fillForm([
            'user_agent' => 'Test Agent',
            'sync_interval' => '0 0 * * *',
            'auto_probe_vod_streams' => true,
            'auto_probe_series_scope' => SeriesProbeScope::Season->value,
            'auto_probe_vod_streams_retry_failed_days' => 14,
            'auto_probe_vod_streams_failure_threshold' => 50,
        ])
        ->call('save')
        ->assertHasNoFormErrors();

    $playlist = $this->playlist->fresh();
    expect($playlist->auto_probe_series_scope)->toBe(SeriesProbeScope::Season)
        ->and($playlist->auto_probe_vod_streams_retry_failed_days)->toBe(14)
        ->and($playlist->auto_probe_vod_streams_failure_threshold)->toBe(50);
});

it('rejects fractional probe settings', function () {
    $this->actingAs($this->user);

    Livewire::test(EditPlaylist::class, ['record' => $this->playlist->id])
        ->fillForm([
            'user_agent' => 'Test Agent',
            'sync_interval' => '0 0 * * *',
            'auto_probe_vod_streams' => true,
            'auto_probe_vod_streams_only_unprobed' => true,
            'auto_probe_vod_streams_retry_failed_days' => 7.5,
            'auto_probe_vod_streams_failure_threshold' => 50.5,
            'probe_timeout' => 12.5,
        ])
        ->call('save')
        ->assertHasFormErrors([
            'auto_probe_vod_streams_retry_failed_days' => 'integer',
            'auto_probe_vod_streams_failure_threshold' => 'integer',
            'probe_timeout' => 'integer',
        ]);
});

it('only shows the retry window when incremental vod probing is on', function () {
    $this->actingAs($this->user);

    Livewire::test(EditPlaylist::class, ['record' => $this->playlist->id])
        ->fillForm([
            'auto_probe_vod_streams' => true,
            'auto_probe_vod_streams_only_unprobed' => false,
        ])
        ->assertFormFieldIsHidden('auto_probe_vod_streams_retry_failed_days')
        ->fillForm(['auto_probe_vod_streams_only_unprobed' => true])
        ->assertFormFieldVisible('auto_probe_vod_streams_retry_failed_days');
});
