<?php

namespace App\Panel\Channels;

use App\Jobs\MapPlaylistChannelsToEpg;
use App\Models\Channel;
use App\Models\Epg;
use App\Models\Playlist;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Validator;

/**
 * Map EPG: an EPG mapped to the selected channels (`ids`), or to a playlist's channels,
 * optionally only some groups' (`playlist_id`, `group_ids`), in the background.
 */
class MapChannelsToEpg extends QueuedPanelAction
{
    public const PATH = 'channels/map-epg';

    protected function validated(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'epg_id' => ['required', 'integer'],
            'playlist_id' => ['required_without:ids', 'nullable', 'integer'],
            'group_ids' => ['sometimes', 'nullable', 'array'],
            'group_ids.*' => ['integer'],
            'override' => ['sometimes', 'nullable', 'boolean'],
            'recurring' => ['sometimes', 'nullable', 'boolean'],
            'settings' => ['sometimes', 'nullable', 'array'],
        ])->validate();
        $this->authorizedOne($user, $options['epg_id'], Epg::class);
        if (array_key_exists('ids', $input)) {
            $options['ids'] = $this->owned($user, $input, Channel::class);
        } else {
            $this->authorizedOne($user, $options['playlist_id'], Playlist::class);
        }

        return $options;
    }

    public function queue(User $user, array $input): void
    {
        Bus::dispatch(new MapPlaylistChannelsToEpg(
            epg: (int) $input['epg_id'],
            playlist: isset($input['ids']) ? null : (int) $input['playlist_id'],
            channels: $input['ids'] ?? null,
            groups: $input['group_ids'] ?? null,
            force: (bool) ($input['override'] ?? false),
            recurring: (bool) ($input['recurring'] ?? false),
            settings: $input['settings'] ?? [],
        ));
    }
}
