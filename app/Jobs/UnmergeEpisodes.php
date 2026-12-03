<?php

namespace App\Jobs;

use App\Models\User;
use App\Services\RustWorker;
use Filament\Notifications\Notification;
use Illuminate\Bus\Queueable;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Bus\Dispatchable;
use Illuminate\Queue\InteractsWithQueue;
use Illuminate\Queue\SerializesModels;

class UnmergeEpisodes implements ShouldQueue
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
        // The Rust worker unlinks the failovers; App\Jobs\RustWorker\Unmerged notifies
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

    public function sendCompletionNotification(int $reactivatedCount = 0): void
    {
        $message = $this->playlistId
            ? __('Episodes in the specified playlist have been unmerged successfully.')
            : __('All episodes have been unmerged successfully.');

        if ($reactivatedCount > 0) {
            $message .= ' '.__(':count episode(s) were reactivated.', ['count' => $reactivatedCount]);
        }

        Notification::make()
            ->title(__('Unmerge complete'))
            ->body($message)
            ->success()
            ->broadcast($this->user)
            ->sendToDatabase($this->user);
    }
}
