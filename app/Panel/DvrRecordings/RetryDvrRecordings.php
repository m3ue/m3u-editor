<?php

namespace App\Panel\DvrRecordings;

use App\Enums\DvrRecordingStatus;
use App\Models\DvrRecording;
use App\Models\User;
use App\Panel\PanelAction;

/**
 * Retry Post-Processing: each recording goes back into post-processing with its error
 * cleared, then its post-processing is queued again.
 */
class RetryDvrRecordings extends PanelAction
{
    use QueuesDvrJobs;

    public const PATH = 'dvr-recordings/retry';

    /**
     * @param  array<string, mixed>  $input
     * @return array{queued: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $ids = $this->owned($user, $input, DvrRecording::class);
        foreach ($ids as $id) {
            DvrRecording::query()->findOrFail($id)->update(['status' => DvrRecordingStatus::PostProcessing, 'error_message' => null]);
            self::queueDvrJob('retry', $id);
        }

        return ['queued' => $ids];
    }
}
