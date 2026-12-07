<?php

namespace App\Panel\Channels;

use App\Models\Channel;
use App\Models\User;
use App\Panel\PanelAction;
use App\Services\EpgCacheService;

/**
 * Undo EPG Map: clears the selected channels' EPG channel, 500 ids at a time, and the cached
 * EPG files of every playlist that outputs them, so Xtream clients see it at once.
 */
class UnmapChannelEpg extends PanelAction
{
    public const PATH = 'channels/unmap-epg';

    /**
     * @param  array<string, mixed>  $input
     * @return array{unmapped: int}
     */
    public function handle(User $user, array $input): array
    {
        $unmapped = 0;
        foreach (array_chunk($this->owned($user, $input, Channel::class), 500) as $ids) {
            $unmapped += Channel::whereKey($ids)->update(['epg_channel_id' => null]);
            EpgCacheService::clearForChannelIds($ids);
        }

        return ['unmapped' => $unmapped];
    }
}
