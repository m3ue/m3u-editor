<?php

namespace App\Panel\Series;

use App\Models\Episode;
use App\Models\Series;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use App\Services\RustWorker;

/**
 * Probe Episode Streams: ffprobe the probe-enabled episodes of the selected series in the
 * background.
 */
class ProbeSeries extends QueuedPanelAction
{
    public const PATH = 'series/probe';

    protected function validated(User $user, array $input): array
    {
        return ['ids' => $this->owned($user, $input, Series::class)];
    }

    public function queue(User $user, array $input): void
    {
        $episodeIds = [];
        foreach (array_chunk(array_map(intval(...), $input['ids']), 1000) as $chunk) {
            array_push($episodeIds, ...Episode::query()->whereIn('series_id', $chunk)->eligibleForProbe()->pluck('id')->all());
        }
        if ($episodeIds !== []) {
            app(RustWorker::class)->probeItems(episodeIds: $episodeIds, notifyUserId: $user->id);
        }
    }
}
