<?php

namespace App\Panel\Networks;

use App\Jobs\RegenerateNetworkSchedule;
use App\Models\Network;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Validator;

/**
 * Generate Schedule: each network's schedule is regenerated in the background, and the user is
 * notified when it's ready. A fresh schedule (`reset`) starts over instead of continuing the
 * current one, and restarts a running broadcast once it's generated.
 */
class GenerateNetworkSchedules extends PanelAction
{
    public const PATH = 'networks/schedule';

    /**
     * @param  array<string, mixed>  $input
     * @return array{generating: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $reset = (bool) (Validator::make($input, ['reset' => ['sometimes', 'boolean']])->validate()['reset'] ?? false);
        $ids = $this->owned($user, $input, Network::class);
        foreach ($ids as $id) {
            self::queueRegeneration($id, $reset);
        }

        return ['generating' => $ids];
    }

    /**
     * Queue the network's regeneration, as the user asked for it (the Rust app's
     * GenerateNetworkSchedule::requested()).
     */
    private static function queueRegeneration(int $networkId, bool $reset): void
    {
        RegenerateNetworkSchedule::dispatch(
            $networkId,
            forceReset: $reset,
            requested: true,
            notify: true,
            restartBroadcast: $reset && (Network::find($networkId)?->isBroadcasting() ?? false),
        );
    }
}
