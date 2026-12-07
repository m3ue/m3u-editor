<?php

namespace App\Panel\Epgs;

use App\Enums\Status;
use App\Jobs\Middleware\SkipIfSyncReset;
use App\Models\Epg;
use App\Models\User;
use App\Panel\PanelAction;

/**
 * Reset EPGs' sync status so they can be processed again: the sync still in flight is
 * stopped, then the status, progress and errors go back to pending.
 */
class ResetEpgs extends PanelAction
{
    public const PATH = 'epgs/reset';

    /**
     * @param  array<string, mixed>  $input
     * @return array{reset: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $epgs = $this->authorized($user, $input, Epg::class);
        foreach ($epgs as $epg) {
            // Stop the sync still in flight, so a new one doesn't run beside it
            SkipIfSyncReset::recordReset($epg);
            $epg->update([
                'status' => Status::Pending,
                'processing' => false,
                'progress' => 0,
                'sd_progress' => 0,
                'cache_progress' => 0,
                'synced' => null,
                'errors' => null,
                'resync_attempt' => 0,
            ]);
        }

        return ['reset' => $epgs->modelKeys()];
    }
}
