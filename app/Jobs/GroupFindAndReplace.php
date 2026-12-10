<?php

namespace App\Jobs;

use App\Services\RustWorker;
use Filament\Notifications\Notification;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Foundation\Queue\Queueable;

class GroupFindAndReplace
{
    use Queueable;

    /**
     * Create a new job instance.
     */
    public function __construct(
        public int $user_id,
        public bool $use_regex,
        public string $find_replace,
        public string $replace_with,
        public ?Collection $groups = null,
        public ?int $playlist_id = null,
        public bool $silent = false,
        public ?string $group_type = null,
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
        $rustWorker->findReplace(static::class, $this->rustOptions(), $this->user_id, ! $this->silent, $rustWorker->takeChain($this));
    }

    /**
     * The job for the Rust worker's `find-replace` (see App\Services\RustWorker).
     *
     * @return array<string, mixed>
     */
    public function rustOptions(): array
    {
        return [
            'target' => 'groups',
            'use_regex' => $this->use_regex,
            'find_replace' => $this->find_replace,
            'replace_with' => $this->replace_with,
            'scope' => [
                'ids' => $this->groups?->modelKeys(),
                'user_id' => $this->user_id,
                'playlist_id' => $this->playlist_id ?: null,
                'group_type' => $this->group_type ?: null,
            ],
        ];
    }
}
