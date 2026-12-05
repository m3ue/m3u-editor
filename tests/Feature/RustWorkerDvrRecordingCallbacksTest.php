<?php

/**
 * The editor's side of recordings the Rust app cancels and deletes for Xtream clients:
 * DvrRecordingCancelled (the TV notification and the fallback post-processing) and
 * DvrRecordingDeleted (the rest of DvrRecording's deleting hook).
 */

declare(strict_types=1);

use App\Jobs\PostProcessDvrRecording;
use App\Jobs\RustWorker\DvrRecordingCancelled;
use App\Jobs\RustWorker\DvrRecordingDeleted;
use App\Models\DvrRecording;
use App\Models\DvrSetting;
use App\Models\Episode;
use App\Models\Season;
use App\Models\Series;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Queue;
use Illuminate\Support\Facades\Storage;

uses(RefreshDatabase::class);

beforeEach(function (): void {
    Queue::fake();
    Bus::fake();
    Storage::fake('dvr');
});

function rustWorkerDvrQueueJob(): Job
{
    $queueJob = Mockery::mock(Job::class);
    $queueJob->shouldReceive('delete')->once();

    return $queueJob;
}

it('queues the fallback post-processing for a cancelled recording that had footage', function (): void {
    (new DvrRecordingCancelled)->handle(rustWorkerDvrQueueJob(), ['recording_id' => 4242, 'post_process' => true]);

    Bus::assertDispatched(PostProcessDvrRecording::class, fn (PostProcessDvrRecording $job): bool => $job->recordingId === 4242
        && $job->queue === 'dvr-post'
        && $job->delay !== null);
});

it('queues nothing for a cancelled recording without footage', function (): void {
    (new DvrRecordingCancelled)->handle(rustWorkerDvrQueueJob(), ['recording_id' => 4242, 'post_process' => false]);

    Bus::assertNotDispatched(PostProcessDvrRecording::class);
});

it('deletes the file, its sidecars and the library items of a recording the Rust app deleted', function (): void {
    $setting = DvrSetting::factory()->create(['storage_disk' => 'dvr']);
    $series = Series::factory()->create();
    $season = Season::factory()->create(['series_id' => $series->id]);
    $episode = Episode::factory()->create(['series_id' => $series->id, 'season_id' => $season->id]);
    Storage::disk('dvr')->put('library/Show/episode.mkv', 'video');
    Storage::disk('dvr')->put('library/Show/episode.edl', 'edl');

    (new DvrRecordingDeleted)->handle(rustWorkerDvrQueueJob(), [
        'recording_id' => 999,
        'dvr_setting_id' => $setting->id,
        'file_path' => 'library/Show/episode.mkv',
        'vod_channel_id' => null,
        'vod_episode_id' => $episode->id,
    ]);

    Storage::disk('dvr')->assertMissing('library/Show/episode.mkv');
    Storage::disk('dvr')->assertMissing('library/Show/episode.edl');
    Storage::disk('dvr')->assertMissing('library/Show');
    expect(Episode::find($episode->id))->toBeNull()
        ->and(Series::find($series->id))->toBeNull();
});

it('keeps a file another recording still points at', function (): void {
    $setting = DvrSetting::factory()->create(['storage_disk' => 'dvr']);
    DvrRecording::factory()->create(['dvr_setting_id' => $setting->id, 'file_path' => 'library/Shared/file.mkv', 'status' => 'completed']);
    Storage::disk('dvr')->put('library/Shared/file.mkv', 'video');

    (new DvrRecordingDeleted)->handle(rustWorkerDvrQueueJob(), [
        'recording_id' => 999,
        'dvr_setting_id' => $setting->id,
        'file_path' => 'library/Shared/file.mkv',
        'vod_channel_id' => null,
        'vod_episode_id' => null,
    ]);

    Storage::disk('dvr')->assertExists('library/Shared/file.mkv');
});
