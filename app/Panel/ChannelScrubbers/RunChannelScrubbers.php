<?php

namespace App\Panel\ChannelScrubbers;

use App\Enums\Status;
use App\Jobs\ProcessChannelScrubber;
use App\Models\ChannelScrubber;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Validator;

/**
 * Run Now and Restart Now: each channel scrubber runs again. A run skips the scrubbers already
 * pending or processing; a restart (`restart`) abandons the run in flight and starts a new one.
 */
class RunChannelScrubbers extends PanelAction
{
    public const PATH = 'channel-scrubbers/run';

    /**
     * @param  array<string, mixed>  $input
     * @return array{started: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $restart = (bool) (Validator::make($input, ['restart' => ['sometimes', 'boolean']])->validate()['restart'] ?? false);
        $started = [];
        foreach ($this->owned($user, $input, ChannelScrubber::class) as $id) {
            $scrubber = ChannelScrubber::query()->findOrFail($id);
            if (! $restart && in_array($scrubber->status, [Status::Processing, Status::Pending], true)) {
                continue;
            }
            $scrubber->update([
                'status' => Status::Processing,
                'progress' => 0,
            ]);
            Bus::dispatch(new ProcessChannelScrubber($scrubber->id));
            $started[] = $scrubber->id;
        }

        return ['started' => $started];
    }
}
