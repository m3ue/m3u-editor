<?php

namespace App\Panel\Cache;

use App\Models\Channel;
use App\Models\Episode;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use App\Services\CachedContentDispatchService;
use Illuminate\Support\Facades\Validator;
use Illuminate\Validation\Rule;

/**
 * Cache Now (one VOD channel or episode): queues its download, or sends it to Radarr/Sonarr,
 * in the background, then tells the user how it went.
 */
class CacheNow extends QueuedPanelAction
{
    public const PATH = 'cache/now';

    /**
     * The model each `type` names.
     */
    private const MODELS = ['vod' => Channel::class, 'episode' => Episode::class];

    protected function validated(User $user, array $input): array
    {
        $validated = Validator::make($input, [
            'type' => ['required', Rule::in(array_keys(self::MODELS))],
            'id' => ['required', 'integer'],
        ])->validate();
        $this->owned($user, ['ids' => [$validated['id']]], self::MODELS[$validated['type']]);

        return $validated;
    }

    public function queue(User $user, array $input): void
    {
        $item = self::MODELS[$input['type']]::query()->with('playlist')->find($input['id']);
        if (! $item instanceof Channel && ! $item instanceof Episode) {
            return;
        }

        $result = app(CachedContentDispatchService::class)->dispatch($item);
        CachedContentDispatchService::cacheNowNotification($item, $result)
            ->broadcast($user)
            ->sendToDatabase($user);
    }
}
