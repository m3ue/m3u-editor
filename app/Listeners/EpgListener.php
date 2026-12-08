<?php

namespace App\Listeners;

use App\Events\EpgCreated;
use App\Events\EpgDeleted;
use App\Events\EpgUpdated;
use App\Jobs\ProcessEpgImport;
use App\Services\RustWorker;

class EpgListener
{
    /**
     * Handle the event.
     */
    public function handle(EpgCreated|EpgUpdated|EpgDeleted $event): void
    {
        // Check if created, updated, or deleted
        if ($event instanceof EpgCreated) {
            $this->handleEpgCreated($event);
        } elseif ($event instanceof EpgUpdated) {
            $this->handleEpgUpdated($event);
        } elseif ($event instanceof EpgDeleted) {
            $this->handleEpgDeleted($event);
        }
    }

    private function handleEpgCreated(EpgCreated $event)
    {
        if ($event->epg->isMerged() && ! $event->epg->sourceEpgs()->exists()) {
            return;
        }

        dispatch(new ProcessEpgImport($event->epg));
        app(RustWorker::class)->runPostProcesses($event->epg, 'created');
    }

    private function handleEpgUpdated(EpgUpdated $event)
    {
        app(RustWorker::class)->runPostProcesses($event->epg, 'updated');
    }

    private function handleEpgDeleted(EpgDeleted $event)
    {
        $epg = $event->epg;

        app(RustWorker::class)->runPostProcesses($epg, 'deleted', deleted: true);

        // Remove all post-processes associated with the deleted EPG
        // Above, we run the post-processes for the "deleted" event, but we also want to remove all post-processes for this EPG to avoid orphaned records.
        $epg->postProcesses()->detach();

        // Remove all epg maps
        $epg->epgMaps()->delete();
    }
}
