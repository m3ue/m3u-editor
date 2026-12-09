<?php

namespace App\Panel\DvrRecordings;

use App\Services\RustWorker;
use InvalidArgumentException;

/**
 * The DVR jobs the recordings' actions queue, by name: the Rust app's, which its own panel
 * routes queue directly.
 */
trait QueuesDvrJobs
{
    /**
     * Queue the recording's `retry`, `cancel`, `comskip` or `nfo` job.
     */
    public static function queueDvrJob(string $action, int $recordingId): void
    {
        match ($action) {
            'retry' => app(RustWorker::class)->postProcessDvrRecording($recordingId),
            'cancel' => app(RustWorker::class)->stopDvrRecording($recordingId),
            'comskip' => app(RustWorker::class)->reprocessDvrComskip($recordingId),
            'nfo' => app(RustWorker::class)->generateDvrNfo($recordingId),
            default => throw new InvalidArgumentException("Unknown DVR recording job [{$action}]."),
        };
    }
}
