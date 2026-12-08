<?php

namespace App\Jobs;

use App\Models\Playlist;
use App\Services\RustWorker;
use Illuminate\Foundation\Queue\Queueable;

class DuplicatePlaylist
{
    use Queueable;

    /**
     * Create a new job instance.
     */
    public function __construct(
        public Playlist $playlist,
        public ?string $name = null,
    ) {
        //
    }

    /**
     * Execute the job.
     */
    public function handle(): void
    {
        // The Rust worker makes the copy and notifies
        $rustWorker = app(RustWorker::class);
        $rustWorker->push('playlist.duplicate', [
            'options' => ['playlist_id' => $this->playlist->id, 'name' => $this->name ?? $this->playlist->name.' (Copy)'],
            'timezone' => date_default_timezone_get(),
            'context' => ['playlist_id' => $this->playlist->id],
        ]);
    }
}
