<?php

namespace App\Jobs;

use App\Models\Playlist;
use App\Services\RustWorker;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;

class DuplicatePlaylist implements ShouldQueue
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
        // The Rust worker makes the copy; App\Jobs\RustWorker\PlaylistDuplicated notifies
        $rustWorker = app(RustWorker::class);
        $rustWorker->push('playlist.duplicate', [
            'options' => ['playlist_id' => $this->playlist->id, 'name' => $this->name ?? $this->playlist->name.' (Copy)'],
            'timezone' => date_default_timezone_get(),
            'context' => ['playlist_id' => $this->playlist->id],
        ]);
    }

    /**
     * The success notifications (also sent by App\Jobs\RustWorker\PlaylistDuplicated).
     */
    public static function notifyDuplicated(Playlist $playlist, string $newName): void
    {
        Notification::make()
            ->success()
            ->title('Playlist Duplicated')
            ->body("\"{$playlist->name}\" has been duplicated successfully.")
            ->broadcast($playlist->user);
        Notification::make()
            ->success()
            ->title('Playlist Duplicated')
            ->body("\"{$playlist->name}\" has been duplicated successfully, new playlist: \"{$newName}\"")
            ->sendToDatabase($playlist->user);
    }

    /**
     * The failure log and notifications (also sent by App\Jobs\RustWorker\PlaylistDuplicated).
     */
    public static function notifyFailed(Playlist $playlist, string $message): void
    {
        // Log the exception
        logger()->error("Error duplicating \"{$playlist->name}\": {$message}");

        // Send notification
        Notification::make()
            ->danger()
            ->title("Error duplicating \"{$playlist->name}\"")
            ->body('Please view your notifications for details.')
            ->broadcast($playlist->user);
        Notification::make()
            ->danger()
            ->title("Error duplicating \"{$playlist->name}\"")
            ->body($message)
            ->sendToDatabase($playlist->user);
    }
}
