<?php

namespace App\Jobs;

use App\Services\RustWorker;
use Filament\Notifications\Notification;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Foundation\Queue\Queueable;

class CategoryFindAndReplaceReset
{
    use Queueable;

    /**
     * Create a new job instance.
     */
    public function __construct(
        public int $user_id,
        public ?Collection $categories = null,
        public ?int $playlist_id = null,
    ) {
        //
    }

    /**
     * Execute the job.
     */
    public function handle(): void
    {
        // The Rust worker does the work, sends the notification and resumes the chain
        $rustWorker = app(RustWorker::class);
        $rustWorker->findReplace(static::class, $this->rustOptions(), $this->user_id, true, $rustWorker->takeChain($this));
    }

    /**
     * The job for the Rust worker's `find-replace` (see App\Services\RustWorker).
     *
     * @return array<string, mixed>
     */
    public function rustOptions(): array
    {
        return [
            'target' => 'categories',
            'reset' => true,
            'scope' => [
                'ids' => $this->categories?->modelKeys(),
                'user_id' => $this->user_id,
                'playlist_id' => $this->playlist_id ?: null,
            ],
        ];
    }
}
