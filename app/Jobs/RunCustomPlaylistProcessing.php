<?php

namespace App\Jobs;

use App\Models\CustomPlaylist;
use App\Services\RustWorker;
use Illuminate\Foundation\Queue\Queueable;

class RunCustomPlaylistProcessing
{
    use Queueable;

    public int $timeout = 900;

    public function __construct(
        public CustomPlaylist $customPlaylist,
    ) {}

    public function handle(): void
    {
        $rules = $this->customPlaylist->enabledProcessingRules();

        if ($rules->isEmpty()) {
            return;
        }

        // The Rust worker runs the rules and notifies
        $rustWorker = app(RustWorker::class);
        $rustWorker->push('custom-playlist.processing', [
            'options' => [
                'custom_playlist_id' => $this->customPlaylist->id,
                'uuid' => $this->customPlaylist->uuid,
                'rules' => $rules->all(),
            ],
            'context' => ['custom_playlist_id' => $this->customPlaylist->id],
        ]);
    }
}
