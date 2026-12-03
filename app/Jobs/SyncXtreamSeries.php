<?php

namespace App\Jobs;

use App\Models\Playlist;
use App\Services\RustWorker;
use App\Services\XtreamService;
use App\Traits\ProviderRequestDelay;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Str;

class SyncXtreamSeries implements ShouldQueue
{
    use ProviderRequestDelay;
    use Queueable;

    /**
     * Create a new job instance.
     */
    public function __construct(
        public int $playlist,
        public int $catId,
        public string $catName,
        public array $series,
        public bool $importAll = false,
    ) {}

    /**
     * Execute the job.
     */
    public function handle(XtreamService $xtream): void
    {
        $playlist = Playlist::findOrFail($this->playlist);
        if (! $playlist->xtream) {
            return;
        }
        $xtream = $xtream->init($playlist);
        if (! $xtream) {
            return;
        }

        // Generate a unique batch number for this import
        $batchNo = Str::orderedUuid()->toString();

        // See if the category exists
        $playlistCategory = $playlist->categories()
            ->where('source_category_id', $this->catId)
            ->first();

        // Create the category if it doesn't exist
        if (! $playlistCategory) {
            $catName = $this->catName;
            $catName = Str::of($catName)->replace(' | ', ' - ')->trim();
            $playlistCategory = $playlist
                ->categories()->create([
                    'name' => $catName,
                    'name_internal' => $catName,
                    'user_id' => $playlist->user_id,
                    'playlist_id' => $playlist->id,
                    'source_category_id' => $this->catId,
                ]);
        }

        // The Rust worker makes the provider calls and writes the series;
        // App\Jobs\RustWorker\XtreamSeriesSynced queues the episodes
        $rustWorker = app(RustWorker::class);
        $rustWorker->syncXtreamSeries([
            'playlist_id' => $playlist->id,
            'user_id' => $playlist->user_id,
            'category_id' => $playlistCategory->getKey(),
            'source_category_id' => $this->catId,
            'series' => array_values($this->series),
            'import_all' => $this->importAll,
            'batch_no' => $batchNo,
            'xtream' => $xtream->rustConnection(),
            'rate_limited' => $xtream->isRateLimited(),
            'throttle' => RustWorker::providerThrottle(),
        ], ['playlist_id' => $playlist->id, 'category_id' => $this->catId]);
    }
}
