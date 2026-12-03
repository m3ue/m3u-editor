<?php

namespace App\Jobs;

use App\Models\Channel;
use App\Models\User;
use App\Services\RustWorker;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\DB;

class ChannelFindAndReplaceReset implements ShouldQueue
{
    use Queueable;

    /**
     * Create a new job instance.
     */
    public function __construct(
        public int $user_id, // The ID of the user who owns the playlist
        public string $column,
        public ?Collection $channels = null,
        public ?bool $all_playlists = false,
        public ?int $playlist_id = null,
        public ?array $channel_ids = null,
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
        if ($rustWorker->canHandOff($this)) {
            $rustWorker->findReplace(static::class, $this->rustOptions(), $this->user_id, true, $rustWorker->takeChain($this));

            return;
        }

        // Clock the time
        $start = now();

        // Need to treat some columns differently
        switch ($this->column) {
            case 'logo':
                // Resetting the logo column, `logo_internal` is the default, `logo` is the override
                $customColumn = 'logo';
                break;
            default:
                // Most will use the same name appended with `_custom`
                // e.g. `name_custom` for `name`
                // or `title_custom` for `title`
                $customColumn = $this->column.'_custom';
        }
        $totalUpdated = 0;

        // Process channels in chunks for better performance
        if ($this->channel_ids !== null) {
            // Selected IDs (e.g. from a bulk action): reset in ID chunks without
            // hydrating the selection. Not scoped to user_id: the IDs come from
            // the table's access-scoped selection, and admins may act on other
            // users' channels.
            foreach (array_chunk($this->channel_ids, 1000) as $channelIds) {
                $totalUpdated += DB::table('channels')
                    ->whereIn('id', $channelIds)
                    ->whereNotNull($customColumn)
                    ->update([
                        $customColumn => null,
                        'updated_at' => now(),
                    ]);
            }
        } elseif (! $this->channels) {
            // Use chunking to process large datasets efficiently
            Channel::query()
                ->where('user_id', $this->user_id)
                ->when(! $this->all_playlists && $this->playlist_id, fn ($query) => $query->where('playlist_id', $this->playlist_id))
                ->whereNotNull($customColumn) // Only get channels that have custom values to reset
                ->chunkById(1000, function ($channels) use ($customColumn, &$totalUpdated) {
                    // Get IDs of channels to update
                    $channelIds = $channels->pluck('id')->toArray();

                    if (count($channelIds) > 0) {
                        // Batch update all channels in this chunk
                        $updated = DB::table('channels')
                            ->whereIn('id', $channelIds)
                            ->update([
                                $customColumn => null,
                                'updated_at' => now(),
                            ]);

                        $totalUpdated += $updated;
                    }
                });
        } else {
            // Process the provided collection in chunks
            $this->channels
                ->filter(fn ($channel) => $channel->{$customColumn} !== null) // Only channels with custom values
                ->chunk(1000)
                ->each(function ($chunk) use ($customColumn, &$totalUpdated) {
                    $channelIds = $chunk->pluck('id')->toArray();

                    if (count($channelIds) > 0) {
                        // Batch update all channels in this chunk
                        $updated = DB::table('channels')
                            ->whereIn('id', $channelIds)
                            ->update([
                                $customColumn => null,
                                'updated_at' => now(),
                            ]);

                        $totalUpdated += $updated;
                    }
                });
        }

        // Notify the user we're done!
        $completedIn = $start->diffInSeconds(now());
        $completedInRounded = round($completedIn, 2);

        self::notifyCompleted($this->user_id, $totalUpdated, $completedInRounded);
    }

    /**
     * The job for the Rust worker's `find-replace` (see App\Services\RustWorker).
     *
     * @return array<string, mixed>
     */
    public function rustOptions(): array
    {
        return [
            'target' => 'channels',
            'reset' => true,
            'column' => $this->column,
            'scope' => [
                'ids' => $this->channel_ids ?? $this->channels?->modelKeys(),
                'user_id' => $this->user_id,
                'playlist_id' => ! $this->all_playlists && $this->playlist_id ? $this->playlist_id : null,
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
            ->body("Channel find & replace reset has completed successfully. {$updated} channels updated.")
            ->broadcast($user);
        Notification::make()
            ->success()
            ->title('Find & Replace reset completed')
            ->body("Channel find & replace reset has completed successfully. {$updated} channels updated in {$completedIn} seconds")
            ->sendToDatabase($user);
    }
}
