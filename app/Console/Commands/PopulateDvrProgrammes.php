<?php

namespace App\Console\Commands;

use App\Models\Epg;
use App\Services\EpgCacheService;
use App\Services\RustWorker;
use Illuminate\Console\Command;

class PopulateDvrProgrammes extends Command
{
    protected $signature = 'epg:populate-dvr {epg? : EPG ID to populate (omit for all cached EPGs)}';

    protected $description = 'Repopulate epg_programmes from the EPG cache for DVR-enabled playlists (on the Rust worker)';

    public function handle(EpgCacheService $cacheService, RustWorker $rustWorker): int
    {
        $epgId = $this->argument('epg');

        $query = Epg::query()->where('is_cached', true);
        if ($epgId) {
            $query->where('id', $epgId);
        }

        $epgs = $query->get();

        if ($epgs->isEmpty()) {
            $this->warn('No cached EPGs found'.($epgId ? " with ID {$epgId}" : '').'.');

            return self::FAILURE;
        }

        foreach ($epgs as $epg) {
            if (! $epg->hasDvrEnabled()) {
                $this->line("Skipping EPG #{$epg->id} \"{$epg->name}\": no DVR-enabled playlist uses it.");

                continue;
            }
            $storePath = $cacheService->getProgrammeStorePath($epg);
            if ($storePath === null) {
                $this->warn("Skipping EPG #{$epg->id} \"{$epg->name}\": it has no programme store. Regenerate its cache first.");

                continue;
            }
            $rustWorker->populateDvrProgrammes($epg, $storePath, (int) $epg->programme_count, [
                'has_dvr' => true,
                'notify' => false,
                'started_at' => microtime(true),
                'standalone' => true,
            ]);
            $this->info("Queued DVR programmes for EPG #{$epg->id} \"{$epg->name}\" on the Rust worker.");
        }

        return self::SUCCESS;
    }
}
