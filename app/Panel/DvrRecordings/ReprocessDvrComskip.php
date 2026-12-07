<?php

namespace App\Panel\DvrRecordings;

use App\Models\DvrRecording;
use App\Models\User;
use App\Panel\PanelAction;

/**
 * Reprocess Comskip: commercial detection runs again on each recording file, overwriting its .edl.
 */
class ReprocessDvrComskip extends PanelAction
{
    use QueuesDvrJobs;

    public const PATH = 'dvr-recordings/comskip';

    /**
     * @param  array<string, mixed>  $input
     * @return array{queued: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $ids = $this->owned($user, $input, DvrRecording::class);
        foreach ($ids as $id) {
            self::queueDvrJob('comskip', $id);
        }

        return ['queued' => $ids];
    }
}
