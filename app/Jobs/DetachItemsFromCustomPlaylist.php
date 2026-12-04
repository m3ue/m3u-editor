<?php

namespace App\Jobs;

use App\Models\CustomPlaylist;
use App\Models\User;
use App\Services\PlaylistService;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Throwable;

class DetachItemsFromCustomPlaylist implements ShouldQueue
{
    use Queueable;

    /**
     * The number of seconds the job can run before timing out.
     */
    public int $timeout = 900;

    /**
     * Create a new job instance.
     *
     * @param  array<int>  $itemIds  IDs of Channel or Series records to detach
     */
    public function __construct(
        public int $userId,
        public array $itemIds,
        public int $customPlaylistId,
        public string $type = 'channel',
    ) {
        $this->onQueue('import');
    }

    /**
     * Execute the job.
     *
     * Hands the pivot/tag deletes to the Rust worker in chunks it runs in parallel,
     * so detaching very large selections (100k+ items) finishes quickly.
     */
    public function handle(): void
    {
        User::findOrFail($this->userId);
        CustomPlaylist::findOrFail($this->customPlaylistId);

        $chunks = array_map(
            fn (array $chunk): array => PlaylistService::customPlaylistChunk('detach', $this->customPlaylistId, $chunk, null, $this->type),
            array_chunk($this->itemIds, PlaylistService::CUSTOM_PLAYLIST_CHUNK_SIZE),
        );

        PlaylistService::dispatchCustomPlaylistBatch(
            chunks: $chunks,
            userId: $this->userId,
            completedTitle: __('Items detached from custom playlist'),
            completedBody: __('The selected items have been detached from the custom playlist.'),
            failedTitle: __('Failed to detach items from custom playlist'),
        );
    }

    /**
     * Handle a job failure.
     */
    public function failed(Throwable $exception): void
    {
        PlaylistService::notifyCustomPlaylistOperation(
            userId: $this->userId,
            success: false,
            title: __('Failed to detach items from custom playlist'),
            body: __('Please view your notifications for details.'),
            databaseBody: $exception->getMessage(),
        );
    }
}
