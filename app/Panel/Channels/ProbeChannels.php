<?php

namespace App\Panel\Channels;

use App\Jobs\ProbeChannelStreams;
use App\Models\Channel;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use App\Services\RustWorker;
use Illuminate\Support\Facades\Validator;

/**
 * Probe Streams: ffprobe the selected live channels, or VOD channels (`vod`), in the
 * background.
 */
class ProbeChannels extends QueuedPanelAction
{
    public const PATH = 'channels/probe';

    protected function validated(User $user, array $input): array
    {
        $options = Validator::make($input, ['vod' => ['sometimes', 'boolean']])->validate();

        return [...$options, 'ids' => $this->owned($user, $input, Channel::class)];
    }

    public function queue(User $user, array $input): void
    {
        $ids = array_map(intval(...), $input['ids']);
        if ($input['vod'] ?? false) {
            app(RustWorker::class)->probeItems(channelIds: $ids, notifyUserId: $user->id);
        } else {
            dispatch(new ProbeChannelStreams(channelIds: $ids));
        }
    }
}
