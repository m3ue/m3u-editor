<?php

namespace App\Panel\DvrRecordings;

use App\Jobs\GenerateDvrNfo;
use App\Jobs\PostProcessDvrRecording;
use App\Jobs\ProcessComskipOnRecording;
use App\Jobs\StopDvrRecording;
use InvalidArgumentException;

/**
 * The DVR jobs the recordings' actions queue, by name, so the Rust app's actions can ask the
 * editor for the same ones (`PanelJobRequested`'s `dvr_recording`).
 */
trait QueuesDvrJobs
{
    /**
     * Queue the recording's `retry`, `cancel`, `comskip` or `nfo` job.
     */
    public static function queueDvrJob(string $action, int $recordingId): void
    {
        match ($action) {
            'retry' => PostProcessDvrRecording::dispatch($recordingId),
            'cancel' => StopDvrRecording::dispatch($recordingId),
            'comskip' => ProcessComskipOnRecording::dispatch($recordingId),
            'nfo' => GenerateDvrNfo::dispatch($recordingId)->onQueue('dvr-meta'),
            default => throw new InvalidArgumentException("Unknown DVR recording job [{$action}]."),
        };
    }
}
