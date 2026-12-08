<?php

/**
 * The opt-in hand-off of the sync pipeline's probe phases to the Rust worker, and the progress
 * callbacks it queues back. The Rust side's probing is checked against the PHP jobs by the
 * recorded parity runs.
 */

use App\Enums\SeriesProbeScope;
use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Jobs\ProbeChannelStreams;
use App\Jobs\ProbeChannelStreamsComplete;
use App\Jobs\ProbeStreams;
use App\Jobs\RustWorker\StreamProbeProgress;
use App\Models\Channel;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Notification;

beforeEach(function () {
    Bus::fake();
    Notification::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create([
        'auto_probe_streams' => true,
        'auto_probe_streams_only_unprobed' => false,
        'auto_probe_vod_streams_failure_threshold' => 40,
        'auto_probe_series_scope' => SeriesProbeScope::Season,
        'probe_use_batching' => true,
        'probe_timeout' => 20,
    ]));
    $this->run = SyncRun::factory()->create([
        'playlist_id' => $this->playlist->id,
        'status' => SyncRunStatus::Running->value,
        'phases' => [SyncRunPhase::LiveProbe->value, SyncRunPhase::VodProbe->value, SyncRunPhase::SeriesProbe->value, SyncRunPhase::SyncCompleted->value],
        'phase_statuses' => [],
        'context' => ['playlist_id' => $this->playlist->id],
        'finished_at' => null,
    ]);
    $this->queueJob = function (): QueueJob {
        $job = Mockery::mock(QueueJob::class);
        $job->shouldReceive('delete')->once();

        return $job;
    };
    $this->progress = fn (string $kind, string $stage, array $result) => (new StreamProbeProgress)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'kind' => $kind,
        'stage' => $stage,
        'result' => $result,
        'context' => ['sync_run_id' => $this->run->id],
    ]);
});

it('hands the Live Probe phase to the Rust worker with the playlist\'s probe settings', function () {
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('probeLiveStreams')->once()->withArgs(function (Playlist $playlist, ProbeChannelStreams $probe, array $context): bool {
            $options = $probe->rustOptions($playlist);

            return $context === ['sync_run_id' => $this->run->id]
                && $options['playlist_id'] === $this->playlist->id
                && $options['only_unprobed'] === false
                && $options['probe_timeout'] === 20
                && $options['use_batching'] === true;
        });
    });

    app(SyncPipelineService::class)->dispatchPhase($this->run, SyncRunPhase::LiveProbe);

    Bus::assertNotDispatched(ProbeChannelStreams::class);
});

it('hands the Series Probe phase to the Rust worker with its sampling scope', function () {
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('probeVodStreams')->once()->withArgs(function (Playlist $playlist, ProbeStreams $probe): bool {
            $options = $probe->rustOptions($playlist);

            return $options['is_series_probe'] === true
                && $options['series_group_column'] === 'season_id'
                && $options['failure_threshold'] === 40
                && $options['retry_failed_after_days'] === 7;
        });
    });

    app(SyncPipelineService::class)->dispatchPhase($this->run, SyncRunPhase::SeriesProbe);

    Bus::assertNotDispatched(ProbeStreams::class);
});

it('notifies that probing started', function () {
    ($this->progress)('vod', 'started', ['total' => 12]);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), 'Probing 12 VOD channel(s) and episode(s)'));
});

it('finishes a live probe with ProbeChannelStreamsComplete', function () {
    $start = now()->subMinute();
    Channel::factory()->for($this->playlist)->create(['user_id' => $this->user->id, 'is_vod' => false, 'stream_stats_probed_at' => now()]);
    $pipeline = Mockery::mock(SyncPipelineService::class);
    $pipeline->shouldReceive('completePhase')->once()->with($this->run->id, SyncRunPhase::LiveProbe);
    app()->instance(SyncPipelineService::class, $pipeline);

    ($this->progress)('live', 'completed', ['total' => 3, 'start' => $start->format('Y-m-d H:i:s')]);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), 'Probed 1 of 3 channel(s). (2 failed)'));
});

it('counts only the playlist\'s live channels as probed once a live probe finished', function () {
    $start = now()->subMinute();
    Channel::factory()->for($this->playlist)->create(['user_id' => $this->user->id, 'is_vod' => false, 'stream_stats_probed_at' => now()]);
    Channel::factory()->for($this->playlist)->create(['user_id' => $this->user->id, 'is_vod' => true, 'stream_stats_probed_at' => now()]);

    (new ProbeChannelStreamsComplete($this->playlist->id, null, 2, $start))->handle();

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), 'Probed 1 of 2 channel(s). (1 failed)'));
});

it('reports a tripped circuit breaker from the Rust worker\'s summary', function () {
    $pipeline = Mockery::mock(SyncPipelineService::class);
    $pipeline->shouldReceive('completePhase')->once()->with($this->run->id, SyncRunPhase::VodProbe);
    app()->instance(SyncPipelineService::class, $pipeline);

    ($this->progress)('vod', 'completed', [
        'total' => 40,
        'start' => now()->format('Y-m-d H:i:s'),
        'inferred' => 0,
        'breaker' => ['attempted' => 20, 'failed' => 11, 'tripped' => true],
    ]);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), 'Stopped after 11 of 20 probes failed'));
});

it('completes the phase when nothing was due', function () {
    $pipeline = Mockery::mock(SyncPipelineService::class);
    $pipeline->shouldReceive('completePhase')->once()->with($this->run->id, SyncRunPhase::SeriesProbe);
    app()->instance(SyncPipelineService::class, $pipeline);

    ($this->progress)('series', 'empty', ['inferred' => 4]);

    Notification::assertNothingSent();
});

it('notifies the failure and completes the phase when the probe run fails', function () {
    $pipeline = Mockery::mock(SyncPipelineService::class);
    $pipeline->shouldReceive('completePhase')->once()->with($this->run->id, SyncRunPhase::LiveProbe);
    app()->instance(SyncPipelineService::class, $pipeline);

    ($this->progress)('live', 'failed', ['message' => 'connection refused']);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), 'connection refused'));
});

it('hands named VOD channels to the Rust worker for the probe actions', function () {
    $worker = app(RustWorker::class);

    $worker->probeItems(channelIds: ['5', 7], notifyUserId: $this->user->id);

    expect($worker->pushed[0])
        ->job->toBe('playlist.probe-vod-streams')
        ->data->options->toMatchArray(['playlist_id' => 0, 'is_series_probe' => false, 'channel_ids' => [5, 7], 'episode_ids' => [], 'only_unprobed' => false, 'include_disabled' => true])
        ->data->context->toBe(['sync_run_id' => null, 'channel_ids' => [5, 7], 'episode_ids' => [], 'notify_user_id' => $this->user->id]);
});

it('hands named episodes over as a series probe', function () {
    $worker = app(RustWorker::class);

    $worker->probeItems(episodeIds: [9]);

    expect($worker->pushed[0]['data']['options'])->is_series_probe->toBeTrue()->episode_ids->toBe([9]);
});

it('notifies who asked once a probe of named items finished', function () {
    $channel = Channel::factory()->for($this->user)->create([
        'playlist_id' => $this->playlist->id,
        'is_vod' => true,
        'stream_stats' => [['stream' => ['codec_type' => 'video', 'codec_name' => 'h264']]],
        'stream_stats_probed_at' => now(),
    ]);

    (new StreamProbeProgress)->handle(($this->queueJob)(), [
        'playlist_id' => 0,
        'kind' => 'vod',
        'stage' => 'completed',
        'result' => ['total' => 1, 'start' => now()->subMinute()->toIso8601String()],
        'context' => ['sync_run_id' => null, 'channel_ids' => [$channel->id], 'episode_ids' => [], 'notify_user_id' => $this->user->id],
    ]);

    Notification::assertSentTo($this->user, DatabaseNotification::class);
});
