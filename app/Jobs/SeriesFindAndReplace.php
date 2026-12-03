<?php

namespace App\Jobs;

use App\Models\Series;
use App\Models\User;
use App\Services\RustWorker;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Foundation\Queue\Queueable;

class SeriesFindAndReplace implements ShouldQueue
{
    use Queueable;

    /**
     * Create a new job instance.
     */
    public function __construct(
        public int $user_id, // The ID of the user who owns the series
        public bool $use_regex,
        public string $column,
        public string $find_replace,
        public string $replace_with,
        public ?Collection $series = null,
        public ?bool $all_series = false,
        public ?int $series_id = null,
        public ?int $playlist_id = null,
        public bool $silent = false,
        public ?array $series_ids = null,
    ) {
        //
    }

    /**
     * Execute the job.
     */
    public function handle(): void
    {
        // The Rust worker does the work; App\Jobs\RustWorker\FindReplaceRun sends the
        // notification and resumes the chain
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
            'target' => 'series',
            'column' => $this->column,
            'use_regex' => $this->use_regex,
            'find_replace' => $this->find_replace,
            'replace_with' => $this->replace_with,
            'scope' => [
                'ids' => $this->series_ids ?? $this->series?->modelKeys(),
                'user_id' => $this->user_id,
                'series_id' => ! $this->all_series && $this->series_id ? $this->series_id : null,
                'playlist_id' => ! $this->all_series && $this->playlist_id ? $this->playlist_id : null,
            ],
        ];
    }

    /**
     * The completion notifications, also sent by App\Jobs\RustWorker\FindReplaceRun.
     */
    public static function notifyCompleted(int $userId, int $updated, float $completedIn): void
    {
        $user = User::find($userId);

        Notification::make()
            ->success()
            ->title('Find & Replace completed')
            ->body("Series find & replace has completed successfully. {$updated} series updated.")
            ->broadcast($user);
        Notification::make()
            ->success()
            ->title('Find & Replace completed')
            ->body("Series find & replace has completed successfully. Operation completed in {$completedIn} seconds and updated {$updated} series.")
            ->sendToDatabase($user);
    }
}
