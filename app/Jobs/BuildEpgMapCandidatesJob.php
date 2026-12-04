<?php

namespace App\Jobs;

use App\Models\EpgMap;
use App\Services\RustWorker;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\Log;

/**
 * Build the explainable candidate rows for an EpgMap and store them in
 * epg_map_candidates. Replaces the on-the-fly computation previously done
 * inside the modal review action: for very large playlists the upfront
 * batch pass is dramatically cheaper than recomputing on every page view.
 */
class BuildEpgMapCandidatesJob implements ShouldQueue
{
    use Queueable;

    public $tries = 1;

    public $deleteWhenMissingModels = true;

    public $timeout = 60 * 10;

    public function __construct(public int $epgMapId) {}

    public function handle(): void
    {
        $map = EpgMap::with(['epg', 'playlist', 'user'])->find($this->epgMapId);
        if (! $map || ! $map->epg || ! $map->playlist_id) {
            Log::info("BuildEpgMapCandidatesJob skipped: map {$this->epgMapId} is no longer reviewable.");

            // Synchronous callers may have already set this flag before
            // dispatching, so clear it so the UI doesn't spin forever.
            $map?->update(['candidates_building' => false]);

            return;
        }

        $map->update(['candidates_building' => true, 'candidates_progress' => 0]);

        // The Rust worker builds the rows; App\Jobs\RustWorker\EpgMapCandidatesBuilt finishes
        app(RustWorker::class)->buildEpgMapCandidates($map);
    }

    /**
     * Mark the map's review ready and notify its owner (run by
     * App\Jobs\RustWorker\EpgMapCandidatesBuilt).
     */
    public static function completed(EpgMap $map): void
    {
        $map->update([
            'candidates_building' => false,
            'candidates_built_at' => now(),
            'candidates_progress' => 100,
        ]);

        $count = $map->candidates()->count();
        $user = $map->user;

        Notification::make()
            ->success()
            ->title(__('Candidate review ready'))
            ->body(trans_choice(':count candidate built.|:count candidates built.', $count, ['count' => $count]))
            ->broadcast($user)
            ->sendToDatabase($user);
    }
}
