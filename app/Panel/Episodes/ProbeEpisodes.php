<?php

namespace App\Panel\Episodes;

use App\Models\Episode;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use App\Services\RustWorker;

/**
 * Probe Streams (episodes): ffprobe the selected episodes in the background.
 */
class ProbeEpisodes extends QueuedPanelAction
{
    public const PATH = 'episodes/probe';

    protected function validated(User $user, array $input): array
    {
        return ['ids' => $this->owned($user, $input, Episode::class)];
    }

    public function queue(User $user, array $input): void
    {
        app(RustWorker::class)->probeItems(episodeIds: array_map(intval(...), $input['ids']), notifyUserId: $user->id);
    }
}
