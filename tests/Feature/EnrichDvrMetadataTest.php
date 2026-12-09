<?php

/**
 * EnrichDvrMetadata hands the recording on: the Rust `.nfo` generation (`dvr.nfo`) when its
 * DVR setting writes NFO files.
 */

use App\Jobs\EnrichDvrMetadata;
use App\Models\DvrRecording;
use App\Models\DvrSetting;
use App\Models\Playlist;
use App\Models\User;
use App\Services\DvrMetadataEnricherService;
use App\Services\RustWorker;
use Illuminate\Support\Facades\Event;
use Illuminate\Support\Facades\Queue;

function enrichDvrRecording(bool $generateNfoFiles): DvrRecording
{
    $user = User::factory()->create();
    $playlist = Playlist::factory()->for($user)->create();
    $setting = DvrSetting::factory()->enabled()->for($user)->for($playlist)->create([
        'generate_nfo_files' => $generateNfoFiles,
    ]);

    return DvrRecording::factory()->for($user)->for($setting)->completed()->create([
        'file_path' => 'library/2025/Test/Test.mp4',
    ]);
}

beforeEach(function () {
    Event::fake();
    Queue::fake();
    $this->mock(DvrMetadataEnricherService::class)->shouldReceive('enrich')->once();
});

it('queues the NFO generation after enrichment when the setting writes NFO files', function () {
    $recording = enrichDvrRecording(generateNfoFiles: true);

    (new EnrichDvrMetadata($recording->id))->handle(app(DvrMetadataEnricherService::class));

    expect(collect(app(RustWorker::class)->pushed)->where('job', 'dvr.nfo')->pluck('data')->all())
        ->toBe([['recording_id' => $recording->id]]);
});

it('skips the NFO generation after enrichment when the setting does not write NFO files', function () {
    $recording = enrichDvrRecording(generateNfoFiles: false);

    (new EnrichDvrMetadata($recording->id))->handle(app(DvrMetadataEnricherService::class));

    expect(collect(app(RustWorker::class)->pushed)->where('job', 'dvr.nfo')->all())->toBe([]);
});
