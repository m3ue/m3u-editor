<?php

namespace App\Panel\ChannelScrubbers;

use App\Enums\Status;
use App\Models\ChannelScrubber;
use App\Models\User;
use App\Panel\PanelAction;

/**
 * Cancel a channel scrubber's run: it's marked cancelled, so the run in flight stops once its
 * current checks finish. Channels it already disabled stay disabled.
 */
class CancelChannelScrubbers extends PanelAction
{
    public const PATH = 'channel-scrubbers/cancel';

    /**
     * @param  array<string, mixed>  $input
     * @return array{cancelled: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $ids = $this->owned($user, $input, ChannelScrubber::class);
        foreach ($ids as $id) {
            ChannelScrubber::query()->findOrFail($id)->update([
                'status' => Status::Cancelled,
                'progress' => 0,
                'processing' => false,
            ]);
        }

        return ['cancelled' => $ids];
    }
}
