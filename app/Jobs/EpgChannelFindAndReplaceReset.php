<?php

namespace App\Jobs;

use App\Models\User;
use App\Services\RustWorker;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Foundation\Queue\Queueable;

class EpgChannelFindAndReplaceReset implements ShouldQueue
{
    use Queueable;

    /**
     * Create a new job instance.
     */
    public function __construct(
        public int $user_id, // The ID of the user who owns the EPG
        public string $column,
        public ?Collection $channels = null,
        public ?bool $all_epgs = false,
        public ?int $epg_id = null,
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
            'target' => 'epg_channels',
            'reset' => true,
            'column' => $this->column,
            'scope' => [
                'ids' => $this->channels?->modelKeys(),
                'epg_id' => ! $this->all_epgs && $this->epg_id ? $this->epg_id : null,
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
            ->title('Find & Replace reset')
            ->body("Epg Channel find & replace reset has completed successfully. {$updated} epg channels updated.")
            ->broadcast($user);
        Notification::make()
            ->success()
            ->title('Find & Replace reset completed')
            ->body("Epg Channel find & replace reset has completed successfully. {$updated} epg channels updated in {$completedIn} seconds")
            ->sendToDatabase($user);
    }
}
