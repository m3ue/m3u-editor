<?php

namespace App\Jobs\RustWorker;

use App\Jobs\EnrichDvrMetadata;
use App\Jobs\IntegrateDvrRecordingToVod;
use App\Jobs\ProcessComskipOnRecording;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `default` queue by the Rust app's Dispatcharr-style DVR API when a
 * request asks for a recording's post-processing job, which stays in PHP: the library
 * integration after a metadata update, metadata enrichment for an artwork refresh, or
 * commercial detection. Each job queues itself where DispatcharrDvrController put it.
 */
class DvrRecordingJobRequested
{
    /**
     * @param  array{job: string, recording_id: int}  $data  `job` is integrate, enrich or comskip
     */
    public function handle(Job $job, array $data): void
    {
        $recordingId = (int) $data['recording_id'];

        match ($data['job']) {
            'integrate' => IntegrateDvrRecordingToVod::dispatch($recordingId)->onQueue('dvr-post'),
            'enrich' => EnrichDvrMetadata::dispatch($recordingId)->onQueue('dvr-meta'),
            'comskip' => ProcessComskipOnRecording::dispatch($recordingId),
            default => null,
        };

        $job->delete();
    }
}
