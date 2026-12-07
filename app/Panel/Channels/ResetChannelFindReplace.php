<?php

namespace App\Panel\Channels;

use App\Jobs\ChannelFindAndReplaceReset;
use App\Models\Channel;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Validator;

/**
 * Undo Find & Replace (live and VOD): a column's custom values cleared on the selected
 * channels (`ids`), one playlist's (`playlist_id`) or all the user's (`all_playlists`).
 */
class ResetChannelFindReplace extends QueuedPanelAction
{
    public const PATH = 'channels/find-replace-reset';

    protected function validated(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'column' => ['required', 'in:title,name,logo,url'],
        ])->validate();

        return [...$options, ...$this->scope($user, $input, Channel::class)];
    }

    public function queue(User $user, array $input): void
    {
        Bus::dispatch(new ChannelFindAndReplaceReset(
            user_id: $user->id,
            column: $input['column'],
            all_playlists: (bool) ($input['all_playlists'] ?? false),
            playlist_id: isset($input['playlist_id']) ? (int) $input['playlist_id'] : null,
            channel_ids: $input['ids'] ?? null,
        ));
    }
}
