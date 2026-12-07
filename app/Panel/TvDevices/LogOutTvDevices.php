<?php

namespace App\Panel\TvDevices;

use App\Models\TvDevice;
use App\Models\User;
use App\Panel\PanelAction;

/**
 * Log out (admin only): each device's M3U TV app is signed out over its socket and its push
 * registration dropped. A revoked device, or one whose app is too old for the remote sign
 * out, is skipped.
 */
class LogOutTvDevices extends PanelAction
{
    public const PATH = 'tv-devices/logout';

    /**
     * @param  array<string, mixed>  $input
     * @return array{signed_out: list<int>, skipped: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $signedOut = [];
        $skipped = [];
        foreach ($this->administered($user, $input, TvDevice::class) as $device) {
            if ($device->isRevoked() || ! $device->supportsRemoteDeregister()) {
                $skipped[] = $device->id;

                continue;
            }
            $device->logOut();
            $signedOut[] = $device->id;
        }

        return ['signed_out' => $signedOut, 'skipped' => $skipped];
    }
}
