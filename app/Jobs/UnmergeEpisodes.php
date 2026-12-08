<?php

namespace App\Jobs;

use App\Models\User;
use App\Services\RustWorker;
use Illuminate\Bus\Queueable;
use Illuminate\Foundation\Bus\Dispatchable;
use Illuminate\Queue\InteractsWithQueue;
use Illuminate\Queue\SerializesModels;

class UnmergeEpisodes
{
    use Dispatchable, InteractsWithQueue, Queueable, SerializesModels;

    /**
     * Create a new job instance.
     */
    public function __construct(
        public readonly User $user,
        public ?int $playlistId = null,
        public bool $reactivateEpisodes = false,
    ) {}

    /**
     * Execute the job.
     */
    public function handle(): void
    {
        // The Rust worker unlinks the failovers and notifies
        $rustWorker = app(RustWorker::class);
        $rustWorker->push('unmerge', [
            'options' => [
                'kind' => 'episodes',
                'user_id' => $this->user->id,
                'playlist_id' => $this->playlistId ?: null,
                'reactivate' => $this->reactivateEpisodes,
            ],
            'timezone' => date_default_timezone_get(),
            'context' => ['job' => static::class, 'user_id' => $this->user->id, 'playlist_id' => $this->playlistId],
        ]);
    }
}
