<?php

namespace App\Panel\DvrRecordings;

use App\Models\DvrRecording;
use App\Models\User;
use App\Panel\PanelAction;

/**
 * Generate NFO files: each recording's NFO sidecar is generated in the background. A
 * recording without a file is skipped.
 */
class GenerateDvrNfos extends PanelAction
{
    use QueuesDvrJobs;

    public const PATH = 'dvr-recordings/nfo';

    /**
     * @param  array<string, mixed>  $input
     * @return array{queued: list<int>, skipped: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $queued = [];
        $skipped = [];
        foreach ($this->owned($user, $input, DvrRecording::class) as $id) {
            if (empty(DvrRecording::query()->findOrFail($id)->file_path)) {
                $skipped[] = $id;

                continue;
            }
            self::queueDvrJob('nfo', $id);
            $queued[] = $id;
        }

        return ['queued' => $queued, 'skipped' => $skipped];
    }
}
