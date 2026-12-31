<?php

namespace App\Traits;

use App\Models\Channel;
use App\Models\Series;
use App\Models\User;

/**
 * The Location Override of a movie or series: a folder on the server its files are written to,
 * so only one whose owner may use stream file sync counts.
 */
trait ResolvesLocationOverride
{
    /** @var array<int, bool> */
    private array $locationOverrideUsers = [];

    protected function locationOverride(Channel|Series $item): ?string
    {
        if ($item->sync_location === null) {
            return null;
        }

        $userId = (int) $item->user_id;
        $this->locationOverrideUsers[$userId] ??= (bool) User::find($userId)?->canUseStreamFileSync();

        return $this->locationOverrideUsers[$userId] ? $item->sync_location : null;
    }
}
