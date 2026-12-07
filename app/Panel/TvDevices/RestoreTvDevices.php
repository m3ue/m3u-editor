<?php

namespace App\Panel\TvDevices;

use App\Models\TvDevice;
use App\Models\User;
use App\Panel\PanelAction;

/**
 * Restore access (admin only): each revoked device may pair again. One not revoked is
 * skipped.
 */
class RestoreTvDevices extends PanelAction
{
    public const PATH = 'tv-devices/restore';

    /**
     * @param  array<string, mixed>  $input
     * @return array{restored: list<int>, skipped: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $restored = [];
        $skipped = [];
        foreach ($this->administered($user, $input, TvDevice::class) as $device) {
            if (! $device->isRevoked()) {
                $skipped[] = $device->id;

                continue;
            }
            $device->restoreAccess();
            $restored[] = $device->id;
        }

        return ['restored' => $restored, 'skipped' => $skipped];
    }
}
