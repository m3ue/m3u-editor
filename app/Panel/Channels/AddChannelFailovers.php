<?php

namespace App\Panel\Channels;

use App\Models\Channel;
use App\Models\ChannelFailover;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Validator;

/**
 * Add as failover (live and VOD): the selected channels, except the master itself, become
 * failovers of the master channel. Existing links are kept as they are.
 */
class AddChannelFailovers extends PanelAction
{
    public const PATH = 'channels/add-failovers';

    /**
     * @param  array<string, mixed>  $input
     * @return array{added: int}
     */
    public function handle(User $user, array $input): array
    {
        $options = Validator::make($input, ['master_id' => ['required', 'integer']])->validate();
        $ids = $this->owned($user, $input, Channel::class);
        $master = $this->authorizedOne($user, $options['master_id'], Channel::class);

        $added = 0;
        foreach ($ids as $id) {
            if ($id === $master->id) {
                continue;
            }
            $failover = ChannelFailover::firstOrCreate(
                ['channel_id' => $master->id, 'channel_failover_id' => $id],
                ['user_id' => $master->user_id],
            );
            $added += (int) $failover->wasRecentlyCreated;
        }

        return ['added' => $added];
    }
}
