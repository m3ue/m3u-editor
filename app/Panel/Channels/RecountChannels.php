<?php

namespace App\Panel\Channels;

use App\Facades\SortFacade;
use App\Jobs\SyncPlexDvrJob;
use App\Models\Channel;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Validator;

/**
 * Renumber Channels (live and VOD): the selected channels numbered from `start` in their sort
 * order. A live renumber queues a Plex DVR sync.
 */
class RecountChannels extends PanelAction
{
    public const PATH = 'channels/recount';

    /**
     * @param  array<string, mixed>  $input
     * @return array{renumbered: int}
     */
    public function handle(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'start' => ['required', 'integer'],
            'vod' => ['sometimes', 'boolean'],
        ])->validate();
        $ids = $this->owned($user, $input, Channel::class);

        SortFacade::bulkRecountChannels(Channel::whereKey($ids)->get(['id', 'sort']), (int) $options['start']);
        if (! ($options['vod'] ?? false)) {
            SyncPlexDvrJob::dispatchIfConfigured(trigger: 'channel_recount');
        }

        return ['renumbered' => count($ids)];
    }
}
