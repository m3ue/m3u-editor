<?php

namespace App\Jobs;

use App\Models\Playlist;
use App\Services\RustWorker;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;

class FireStreamFilesSyncedEvent implements ShouldQueue
{
    use Queueable;

    public $tries = 1;

    public function __construct(
        public Playlist $playlist,
        public string $event = 'stream_files_synced',
    ) {}

    public function handle(): void
    {
        app(RustWorker::class)->runPostProcesses($this->playlist, $this->event);
    }
}
