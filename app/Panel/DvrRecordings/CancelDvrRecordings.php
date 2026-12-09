<?php

namespace App\Panel\DvrRecordings;

use App\Models\DvrRecording;
use App\Models\User;
use App\Panel\PanelAction;

/**
 * Cancel recordings: each is stopped in the background (the Rust app's `dvr.stop`).
 */
class CancelDvrRecordings extends PanelAction
{
    use QueuesDvrJobs;

    public const PATH = 'dvr-recordings/cancel';

    /**
     * @param  array<string, mixed>  $input
     * @return array{queued: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $ids = $this->owned($user, $input, DvrRecording::class);
        foreach ($ids as $id) {
            self::queueDvrJob('cancel', $id);
        }

        return ['queued' => $ids];
    }
}
