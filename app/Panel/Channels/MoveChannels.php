<?php

namespace App\Panel\Channels;

use App\Models\Channel;
use App\Models\Group;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Support\Facades\Validator;
use Illuminate\Validation\ValidationException;

/**
 * Move to Group (live and VOD): the selected channels of one playlist join a group, 100 ids
 * at a time. Channels from other playlists are left where they are, and only channels not
 * already in the group change (as a model save only writes a real change).
 */
class MoveChannels extends PanelAction
{
    public const PATH = 'channels/move';

    /**
     * @param  array<string, mixed>  $input
     * @return array{moved: int}
     */
    public function handle(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'playlist_id' => ['required', 'integer'],
            'group_id' => ['required', 'integer'],
        ])->validate();
        $ids = $this->owned($user, $input, Channel::class);
        $group = $this->authorizedOne($user, $options['group_id'], Group::class);
        if ($group->is_merged) {
            // ChannelObserver::saving() refuses it for each channel
            throw ValidationException::withMessages([
                'group_id' => __('Channels cannot be assigned to a merged group; assign them to one of its child groups instead.'),
            ]);
        }

        $moved = 0;
        foreach (array_chunk($ids, 100) as $chunk) {
            $moved += Channel::query()
                ->whereKey($chunk)
                ->where('playlist_id', $options['playlist_id'])
                ->where(fn (Builder $query) => $query
                    ->where('group_id', '!=', $group->id)->orWhereNull('group_id')
                    ->orWhere('group', '!=', $group->name)->orWhereNull('group'))
                ->update(['group' => $group->name, 'group_id' => $group->id]);
        }

        return ['moved' => $moved];
    }
}
