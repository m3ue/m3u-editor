<?php

namespace App\Panel\Groups;

use App\Jobs\GroupFindAndReplaceReset;
use App\Models\Group;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Validator;

/**
 * Find & Replace reset on group names: the selected groups (`ids`), or the `type` groups
 * (live or VOD) of one playlist (`playlist_id`) or all the user's (`all_playlists`), back to
 * their imported names in the background.
 */
class ResetGroupFindReplace extends QueuedPanelAction
{
    public const PATH = 'groups/find-replace-reset';

    protected function validated(User $user, array $input): array
    {
        $options = Validator::make($input, ['type' => ['required', 'in:live,vod']])->validate();

        return [...$options, ...$this->scope($user, $input, Group::class)];
    }

    public function queue(User $user, array $input): void
    {
        Bus::dispatch(new GroupFindAndReplaceReset(
            user_id: $user->id,
            groups: isset($input['ids']) ? Group::query()->whereKey($input['ids'])->get() : null,
            playlist_id: isset($input['playlist_id']) ? (int) $input['playlist_id'] : null,
            group_type: isset($input['ids']) ? null : $input['type'],
        ));
    }
}
