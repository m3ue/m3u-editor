<?php

namespace App\Panel\Epgs;

use App\Enums\Status;
use App\Jobs\ProcessEpgImport;
use App\Models\Epg;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Bus;

/**
 * Process EPGs: each starts a forced import, its progress and resync attempts back to 0. A
 * SchedulesDirect EPG is skipped while SchedulesDirect is turned off.
 */
class ProcessEpgs extends PanelAction
{
    public const PATH = 'epgs/process';

    /**
     * @param  array<string, mixed>  $input
     * @return array{processing: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $processing = [];
        foreach ($this->authorized($user, $input, Epg::class) as $epg) {
            if ($epg->isSchedulesDirectDisabled()) {
                continue;
            }
            self::startImport($epg);
            $processing[] = $epg->getKey();
        }

        return ['processing' => $processing];
    }

    /**
     * Set the EPG processing and queue its forced import.
     */
    public static function startImport(Epg $epg): void
    {
        $epg->update([
            'status' => Status::Processing,
            'progress' => 0,
            'sd_progress' => 0,
            'cache_progress' => 0,
            'resync_attempt' => 0,
        ]);
        Bus::dispatch(new ProcessEpgImport($epg, force: true));
    }
}
