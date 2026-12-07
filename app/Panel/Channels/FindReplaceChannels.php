<?php

namespace App\Panel\Channels;

use App\Jobs\ChannelFindAndReplace;
use App\Models\Channel;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Validator;

/**
 * Find & Replace (live and VOD) on the selected channels (`ids`), one playlist's
 * (`playlist_id`) or all the user's (`all_playlists`), in the background.
 */
class FindReplaceChannels extends QueuedPanelAction
{
    public const PATH = 'channels/find-replace';

    protected function validated(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'column' => ['required', 'in:title,name,info->description,info->genre'],
            'use_regex' => ['sometimes', 'boolean'],
            'find_replace' => ['required', 'string'],
            'replace_with' => ['sometimes', 'nullable', 'string'],
        ])->validate();

        return [...$options, ...$this->scope($user, $input, Channel::class)];
    }

    public function queue(User $user, array $input): void
    {
        Bus::dispatch(new ChannelFindAndReplace(
            user_id: $user->id,
            use_regex: (bool) ($input['use_regex'] ?? true),
            column: $input['column'],
            find_replace: $input['find_replace'],
            replace_with: $input['replace_with'] ?? '',
            all_playlists: (bool) ($input['all_playlists'] ?? false),
            playlist_id: isset($input['playlist_id']) ? (int) $input['playlist_id'] : null,
            channel_ids: $input['ids'] ?? null,
        ));
    }
}
