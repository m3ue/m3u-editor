<?php

namespace App\Panel\Cache;

use App\Jobs\QueueCachedContentDownloads;
use App\Models\Channel;
use App\Models\Episode;
use App\Models\Series;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use Illuminate\Support\Facades\Validator;
use Illuminate\Validation\Rule;

/**
 * Cache Now (selected VOD channels or episodes) and Cache all episodes / Cache seasons
 * (series): queues the downloads in the background, then one summary notification.
 * `seasons` limits a series to those seasons.
 */
class QueueCacheDownloads extends QueuedPanelAction
{
    public const PATH = 'cache/queue';

    /**
     * The model each `type` names.
     */
    private const MODELS = ['vod' => Channel::class, 'episodes' => Episode::class, 'series' => Series::class];

    protected function validated(User $user, array $input): array
    {
        $validated = Validator::make($input, [
            'type' => ['required', Rule::in(array_keys(self::MODELS))],
            'seasons' => ['sometimes', 'prohibited_unless:type,series', 'array', 'min:1'],
            'seasons.*' => ['required', 'integer', 'distinct'],
        ])->validate();

        return [...$validated, 'ids' => $this->owned($user, $input, self::MODELS[$validated['type']])];
    }

    public function queue(User $user, array $input): void
    {
        QueueCachedContentDownloads::dispatch(
            $input['type'],
            array_map(intval(...), $input['ids']),
            $user->id,
            isset($input['seasons']) ? array_map(intval(...), $input['seasons']) : null,
        );
    }
}
