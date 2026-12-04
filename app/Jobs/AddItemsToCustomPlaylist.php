<?php

namespace App\Jobs;

use App\Models\CustomPlaylist;
use App\Models\User;
use App\Services\PlaylistService;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\DB;
use Spatie\Tags\Tag;
use Throwable;

class AddItemsToCustomPlaylist implements ShouldQueue
{
    use Queueable;

    /**
     * The number of seconds the job can run before timing out.
     */
    public int $timeout = 900;

    /**
     * Create a new job instance.
     *
     * @param  array<int>  $itemIds  IDs of Channel or Series records to add
     * @param  array<string, mixed>  $data  Form data: mode, category, new_category
     */
    public function __construct(
        public int $userId,
        public array $itemIds,
        public int $customPlaylistId,
        public array $data,
        public string $type = 'channel',
    ) {
        $this->onQueue('import');
    }

    /**
     * Execute the job.
     *
     * Resolves (and pre-creates) the tags the items need, then hands the pivot/tag
     * writes to the Rust worker in chunks it runs in parallel, so very large
     * selections (100k+ items) finish quickly.
     */
    public function handle(): void
    {
        User::findOrFail($this->userId);
        $playlist = CustomPlaylist::findOrFail($this->customPlaylistId);

        $meta = PlaylistService::resolveCustomPlaylistRelationMeta($playlist, $this->type);
        $sharedTag = PlaylistService::resolveSharedTagForMode($playlist, $this->data, $meta['tagType']);
        $mode = $this->data['mode'] ?? 'select';

        $chunks = $mode === 'original'
            ? $this->buildOriginalNameChunks($meta, $playlist)
            : $this->buildChunks($this->itemIds, $sharedTag?->id);

        PlaylistService::dispatchCustomPlaylistBatch(
            chunks: $chunks,
            userId: $this->userId,
            completedTitle: __('Items added to custom playlist'),
            completedBody: __('The selected items have been added to the chosen custom playlist.'),
            failedTitle: __('Failed to add items to custom playlist'),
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
            title: __('Failed to add items to custom playlist'),
            body: __('Please view your notifications for details.'),
            databaseBody: $exception->getMessage(),
        );
    }

    /**
     * Split item IDs into chunks that all apply the same (optional) tag.
     *
     * @param  array<int>  $itemIds
     * @return list<array{kind: string, custom_playlist_id: int, item_ids: list<int>, tag_id: ?int, type: string}>
     */
    private function buildChunks(array $itemIds, ?int $tagId): array
    {
        return array_map(
            fn (array $chunk): array => PlaylistService::customPlaylistChunk('add', $this->customPlaylistId, $chunk, $tagId, $this->type),
            array_chunk($itemIds, PlaylistService::CUSTOM_PLAYLIST_CHUNK_SIZE),
        );
    }

    /**
     * Build chunks for mode 'original': bucket the items by their own group/
     * category name, resolved from each item's own row so the selection can span
     * many groups. Names are looked up in bounded slices but bucketed across the
     * whole selection, so interleaved group names do not fragment into many tiny
     * chunks. The tags are created and attached to the playlist here, before the
     * parallel chunks run, because Tag::findOrCreate is not race-safe.
     * Items without a group/category name are still added, just untagged.
     *
     * @param  array<string, mixed>  $meta
     * @return list<array{kind: string, custom_playlist_id: int, item_ids: list<int>, tag_id: ?int, type: string}>
     */
    private function buildOriginalNameChunks(array $meta, CustomPlaylist $playlist): array
    {
        $itemIdsByName = [];
        $untaggedItemIds = [];

        foreach (array_chunk($this->itemIds, PlaylistService::CUSTOM_PLAYLIST_CHUNK_SIZE) as $chunk) {
            $namesByItemId = $meta['isSeries']
                ? DB::table('series')
                    ->join('categories', 'series.category_id', '=', 'categories.id')
                    ->whereIn('series.id', $chunk)
                    ->pluck('categories.name', 'series.id')
                : DB::table('channels')
                    ->whereIn('id', $chunk)
                    ->pluck('group', 'id');

            foreach ($chunk as $itemId) {
                $name = $namesByItemId[$itemId] ?? null;
                if ($name === null || trim((string) $name) === '') {
                    $untaggedItemIds[] = $itemId;
                } else {
                    $itemIdsByName[$name][] = $itemId;
                }
            }
        }

        $chunks = [];
        foreach ($itemIdsByName as $name => $ids) {
            $tag = Tag::findOrCreate((string) $name, $meta['tagType']);
            $playlist->attachTag($tag);

            $chunks = [...$chunks, ...$this->buildChunks($ids, $tag->id)];
        }

        return [...$chunks, ...$this->buildChunks($untaggedItemIds, null)];
    }
}
