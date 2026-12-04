<?php

use App\Enums\SeriesProbeScope;
use App\Events\PlaylistCreated;
use App\Events\PlaylistUpdated;
use App\Filament\Resources\Playlists\Pages\EditPlaylist;
use App\Jobs\ProbeStreams;
use App\Jobs\ProbeStreamsChunk;
use App\Jobs\ProbeStreamsComplete;
use App\Models\Channel;
use App\Models\Episode;
use App\Models\Playlist;
use App\Models\Season;
use App\Models\Series;
use App\Models\User;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Cache;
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

function probeVod(Playlist $playlist, array $attributes = []): Channel
{
    return Channel::factory()->for($playlist)->create([
        'user_id' => $playlist->user_id,
        'enabled' => true,
        'is_vod' => true,
        'probe_enabled' => true,
        'url_custom' => null,
        'stream_stats' => null,
        'stream_stats_probed_at' => null,
        ...$attributes,
    ]);
}

function probeEpisode(Playlist $playlist, Series $series, Season $season, int $episodeNum, array $attributes = []): Episode
{
    return Episode::factory()->create([
        'user_id' => $playlist->user_id,
        'playlist_id' => $playlist->id,
        'series_id' => $series->id,
        'season_id' => $season->id,
        'season' => $season->season_number,
        'episode_num' => $episodeNum,
        'enabled' => true,
        'probe_enabled' => true,
        'stream_stats' => null,
        'stream_stats_probed_at' => null,
        ...$attributes,
    ]);
}

function probeSeason(Playlist $playlist, Series $series, int $number): Season
{
    return Season::factory()->create([
        'user_id' => $playlist->user_id,
        'playlist_id' => $playlist->id,
        'series_id' => $series->id,
        'season_number' => $number,
    ]);
}

function sampleStats(): array
{
    return [['stream' => ['codec_type' => 'video', 'codec_name' => 'hevc', 'width' => 3840, 'height' => 2160]]];
}

// ── ProbeStreamsChunk: recording outcomes ──────────────────────────────────

// ── Circuit breaker ────────────────────────────────────────────────────────

it('sends a paused notification when the run breaker tripped', function () {
    Cache::put('probe-run:paused-run:attempted', 20);
    Cache::put('probe-run:paused-run:failed', 19);
    Cache::put('probe-run:paused-run:tripped', true);

    (new ProbeStreamsComplete(
        playlistId: $this->playlist->id,
        total: 100,
        start: now()->subMinute(),
        probeRunKey: 'paused-run',
        failureThreshold: 80,
    ))->handle();

    Notification::assertSentTo(
        $this->user,
        DatabaseNotification::class,
        fn ($notification) => $notification->toArray()['title'] === 'VOD stream probing paused'
            && str_contains($notification->toArray()['body'], 'Stopped after 19 of 20 probes failed (more than 80%)')
    );
    expect(Cache::has('probe-run:paused-run:tripped'))->toBeFalse();
});

it('counts only real measurements as probed in the completion notification', function () {
    $start = now()->subMinute();
    probeVod($this->playlist, ['stream_stats' => sampleStats(), 'stream_stats_probed_at' => now()]);
    probeVod($this->playlist, ['stream_stats_probed_at' => now()]);

    (new ProbeStreamsComplete(playlistId: $this->playlist->id, total: 2, start: $start))->handle();

    Notification::assertSentTo(
        $this->user,
        DatabaseNotification::class,
        fn ($notification) => $notification->toArray()['body'] === 'Probed 1 of 2 VOD channel(s) and episode(s). (1 failed)'
    );
});

// ── ProbeStreams: selection ────────────────────────────────────────────────

it('leaves up to date inferred copies alone', function () {
    Bus::fake();
    $this->playlist->update(['auto_probe_series_scope' => SeriesProbeScope::Series]);

    $series = Series::factory()->create(['user_id' => $this->user->id, 'playlist_id' => $this->playlist->id]);
    $seasonOne = probeSeason($this->playlist, $series, 1);
    $seasonTwo = probeSeason($this->playlist, $series, 2);
    $source = probeEpisode($this->playlist, $series, $seasonOne, 1, ['stream_stats' => sampleStats(), 'stream_stats_probed_at' => now()->subDays(10)]);
    $copy = probeEpisode($this->playlist, $series, $seasonTwo, 1, ['stream_stats' => sampleStats(), 'stream_stats_probed_at' => now()->subDays(5), 'stream_stats_inferred_from_id' => $source->id]);

    // A specials-only series is sampled from a special, which never counts as a series-wide
    // source, so its copies must not send it back for probing every run.
    $specialsOnly = Series::factory()->create(['user_id' => $this->user->id, 'playlist_id' => $this->playlist->id]);
    $specials = probeSeason($this->playlist, $specialsOnly, 0);
    $special = probeEpisode($this->playlist, $specialsOnly, $specials, 1, ['stream_stats' => sampleStats(), 'stream_stats_probed_at' => now()->subDays(10)]);
    $specialCopy = probeEpisode($this->playlist, $specialsOnly, $specials, 2, ['stream_stats' => sampleStats(), 'stream_stats_probed_at' => now()->subDays(5), 'stream_stats_inferred_from_id' => $special->id]);

    (new ProbeStreams(playlistId: $this->playlist->id, isSeriesProbe: true))->handle();

    Bus::assertNothingDispatched();
    expect($copy->fresh()->stream_stats_probed_at->lt(now()->subDays(4)))->toBeTrue()
        ->and($specialCopy->fresh()->stream_stats_probed_at->lt(now()->subDays(4)))->toBeTrue();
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
