<?php

namespace App\Panel\Groups;

use App\Jobs\GroupFindAndReplace;
use App\Models\Group;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Validator;

/**
 * Find & Replace on group names: the selected groups (`ids`), or the `type` groups (live or
 * VOD) of one playlist (`playlist_id`) or all the user's (`all_playlists`), in the background.
 */
class FindReplaceGroups extends QueuedPanelAction
{
    public const PATH = 'groups/find-replace';

    protected function validated(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'type' => ['required', 'in:live,vod'],
            'use_regex' => ['sometimes', 'boolean'],
            'find_replace' => ['required', 'string'],
            'replace_with' => ['sometimes', 'nullable', 'string'],
        ])->validate();

        return [...$options, ...$this->scope($user, $input, Group::class)];
    }

    public function queue(User $user, array $input): void
    {
        Bus::dispatch(new GroupFindAndReplace(
            user_id: $user->id,
            use_regex: (bool) ($input['use_regex'] ?? true),
            find_replace: $input['find_replace'],
            replace_with: $input['replace_with'] ?? '',
            groups: isset($input['ids']) ? Group::query()->whereKey($input['ids'])->get() : null,
            playlist_id: isset($input['playlist_id']) ? (int) $input['playlist_id'] : null,
            group_type: isset($input['ids']) ? null : $input['type'],
        ));
    }
}
