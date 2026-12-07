<?php

namespace App\Panel\Vod;

use App\Jobs\ProcessVodChannels;
use App\Models\Channel;
use App\Models\Playlist;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Validator;

/**
 * Fetch Provider Metadata (VOD): the selected VOD channels (`ids`), or one playlist's
 * (`playlist_id`), in the background.
 */
class ProcessVod extends QueuedPanelAction
{
    public const PATH = 'vod/process';

    protected function validated(User $user, array $input): array
    {
        $options = Validator::make($input, ['overwrite_existing' => ['sometimes', 'boolean']])->validate();

        return [...$options, ...$this->scope($user, $input, Channel::class)];
    }

    public function queue(User $user, array $input): void
    {
        $force = (bool) ($input['overwrite_existing'] ?? false);
        if (array_key_exists('ids', $input)) {
            $channelIds = [];
            foreach (array_chunk(array_map(intval(...), $input['ids']), 1000) as $chunk) {
                array_push($channelIds, ...Channel::query()->whereKey($chunk)->where('is_vod', true)->pluck('id')->all());
            }
            if ($channelIds !== []) {
                Bus::dispatch(new ProcessVodChannels(force: $force, channelIds: $channelIds));
            }

            return;
        }

        Bus::dispatch(new ProcessVodChannels(playlist: Playlist::find($input['playlist_id']), force: $force));
    }
}
