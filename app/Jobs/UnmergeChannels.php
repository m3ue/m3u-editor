<?php

namespace App\Jobs;

use App\Models\User;
use App\Services\RustWorker;
use Illuminate\Bus\Queueable;
use Illuminate\Foundation\Bus\Dispatchable;
use Illuminate\Queue\InteractsWithQueue;
use Illuminate\Queue\SerializesModels;

class UnmergeChannels
{
    use Dispatchable, InteractsWithQueue, Queueable, SerializesModels;

    /**
     * Create a new job instance.
     */
    public function __construct(
        public readonly User $user,
        public $playlistId = null,
        public $groupId = null,
        public bool $reactivateChannels = false,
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
                'kind' => 'channels',
                'user_id' => $this->user->id,
                'playlist_id' => $this->playlistId ? (int) $this->playlistId : null,
                'group_id' => ! $this->playlistId && $this->groupId ? (int) $this->groupId : null,
                'reactivate' => $this->reactivateChannels,
            ],
            'timezone' => date_default_timezone_get(),
            'context' => ['job' => static::class, 'user_id' => $this->user->id, 'playlist_id' => $this->playlistId, 'group_id' => $this->groupId],
        ]);
    }
}
