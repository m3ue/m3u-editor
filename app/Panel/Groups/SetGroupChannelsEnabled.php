<?php

namespace App\Panel\Groups;

use App\Jobs\SyncPlexDvrJob;
use App\Models\Group;
use App\Models\User;
use App\Panel\PanelAction;
use App\Services\GroupChannelStateService;
use Illuminate\Support\Facades\Validator;

/**
 * Enable or disable every channel of the selected groups (a merged group's through its
 * children): freshly enabled live channels are renumbered to the end of their playlist's
 * live lineup, and live groups resync the Plex DVR once.
 */
class SetGroupChannelsEnabled extends PanelAction
{
    public const PATH = 'groups/channels-enabled';

    /**
     * @param  array<string, mixed>  $input
     * @return array{groups: int}
     */
    public function handle(User $user, array $input): array
    {
        $enabled = (bool) Validator::make($input, ['enabled' => ['required', 'boolean']])->validate()['enabled'];
        $groups = $this->authorized($user, $input, Group::class);
        $service = app(GroupChannelStateService::class);

        foreach ($groups as $group) {
            $enabled ? $service->enable($group, dispatchSync: false) : $service->disable($group, dispatchSync: false);
        }

        if ($groups->contains(fn (Group $group): bool => $group->type === 'live')) {
            $trigger = $groups->count() === 1 ? 'group_' : 'group_bulk_';
            SyncPlexDvrJob::dispatchIfConfigured(trigger: $trigger.($enabled ? 'enable' : 'disable'));
        }

        return ['groups' => $groups->count()];
    }
}
