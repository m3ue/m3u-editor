<?php

namespace App\Panel\TvDevices;

use App\Models\TvDevice;
use App\Models\User;
use App\Panel\PanelAction;

/**
 * Revoke access (admin only): each device is signed out and blocked from pairing again. A
 * device already revoked, or whose app is too old for the remote sign out, is skipped.
 */
class RevokeTvDevices extends PanelAction
{
    public const PATH = 'tv-devices/revoke';

    /**
     * @param  array<string, mixed>  $input
     * @return array{revoked: list<int>, skipped: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $revoked = [];
        $skipped = [];
        foreach ($this->administered($user, $input, TvDevice::class) as $device) {
            if ($device->isRevoked() || ! $device->supportsRemoteDeregister()) {
                $skipped[] = $device->id;

                continue;
            }
            $device->revokeAccess();
            $revoked[] = $device->id;
        }

        return ['revoked' => $revoked, 'skipped' => $skipped];
    }
}
