<?php

namespace App\Jobs;

use App\Enums\Status;
use App\Jobs\Middleware\SkipIfSyncReset;
use App\Models\Channel;
use App\Models\Epg;
use App\Models\EpgMap;
use App\Models\Playlist;
use App\Services\RustWorker;
use Exception;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Str;
use Throwable;

class MapPlaylistChannelsToEpg implements ShouldQueue
{
    use Queueable;

    // Don't retry the job on failure
    public $tries = 1;

    public $deleteWhenMissingModels = true;

    // Giving a timeout of 120 minutes to the Job to process the mapping
    public $timeout = 60 * 120;

    // Channels handed to each MapPlaylistChannelsToEpgChunk job
    public const CHUNK_SIZE = 50;

    // When the mapping was queued (microtime); null for jobs queued before this was tracked
    public ?float $queuedAt = null;

    /**
     * Create a new job instance.
     */
    public function __construct(
        public int $epg,
        public ?int $playlist = null,
        public ?array $channels = null,
        public ?array $groups = null,
        public ?bool $force = false,
        public ?bool $recurring = false,
        public ?int $epgMapId = null,
        public ?array $settings = null,
    ) {
        $this->queuedAt = microtime(true);
    }

    /**
     * Skip the mapping, and the chain it starts, once the user restarts the
     * EPG map after it was queued.
     *
     * @return array<int, object>
     */
    public function middleware(): array
    {
        return $this->queuedAt !== null && $this->epgMapId !== null
            ? [$this->syncResetGuard($this->epgMapId)]
            : [];
    }

    /**
     * Guard for this mapping's jobs. Mappings queued before queuedAt was
     * tracked only guard the chain they start, from now on.
     */
    private function syncResetGuard(int $epgMapId): SkipIfSyncReset
    {
        return new SkipIfSyncReset(EpgMap::class, $epgMapId, $this->queuedAt ?? microtime(true));
    }

    /**
     * Execute the job.
     */
    public function handle(): void
    {
        // Flag job start time
        $start = now();
        $batchNo = Str::orderedUuid()->toString();

        // Fetch the EPG
        $epg = Epg::find($this->epg);
        if (! $epg) {
            $error = 'Unable to map to the selected EPG, it no longer exists. Please select a different EPG and try again.';
            Log::error("Error processing EPG mapping: {$error}");

            return;
        }

        // Create the record
        $playlist = $this->playlist ? Playlist::find($this->playlist) : null;
        if ($this->epgMapId) {
            // Fetch and update existing map record
            $map = EpgMap::find($this->epgMapId);
            if (! $map) {
                Log::error("EPG Map not found for ID: {$this->epgMapId}");

                return;
            }

            // Atomically claim the map so two overlapping dispatches for the same
            // recurring map (e.g. a merged EPG rebuild firing while the scheduled
            // refresh is still processing it) can't both run at once and race on
            // its progress/status fields.
            $claimed = EpgMap::where('id', $map->id)
                ->where('processing', false)
                ->update([
                    'name' => EpgMap::buildName($epg->name, $playlist?->name),
                    'uuid' => $batchNo,
                    'progress' => 0,
                    'status' => Status::Processing,
                    'processing' => true,
                    'mapped_at' => now(),
                ]);

            if (! $claimed) {
                Log::info("Skipping EPG map \"{$map->name}\" (ID: {$map->id}) re-fire; a mapping run is already in progress.");

                return;
            }

            $map->refresh();

            // Set force to the existing map override setting if not explicitly set
            $this->force = $map->override;

            // Set channels, if set on mapping
            if ($map->channels) {
                $this->channels = $map->channels;
            }

            // Set groups, if set on mapping
            if ($map->group_ids) {
                $this->groups = $map->group_ids;
            }
        } else {
            $map = EpgMap::create([
                'name' => EpgMap::buildName($epg->name, $playlist?->name),
                'epg_id' => $epg->id,
                'playlist_id' => $playlist ? $playlist->id : null,
                'user_id' => $epg->user_id,
                'uuid' => $batchNo,
                'status' => Status::Processing,
                'processing' => true,
                'override' => $this->force,
                'recurring' => $this->recurring,
                'settings' => $this->settings,
                'channels' => $this->channels,
                'group_ids' => $this->groups,
                'mapped_at' => now(),
            ]);
        }

        $settings = $map->settings ?? [];
        try {
            // Fetch the playlist (if set)
            $channels = [];
            if ($this->channels) {
                $channels = Channel::whereIn('id', $this->channels);
                $totalChannelCount = $channels->eligibleForEpgMapping()->count();
                $mappedCount = $channels
                    ->eligibleForEpgMapping()
                    ->whereNotNull('epg_channel_id')
                    ->count();
                $channels = Channel::whereIn('id', $this->channels)
                    ->eligibleForEpgMapping()
                    ->when(! $this->force, function ($query) {
                        $query->where('epg_channel_id', null);
                    });
            } elseif ($playlist && $this->groups) {
                $totalChannelCount = $playlist->channels()->whereIn('group_id', $this->groups)->eligibleForEpgMapping()->count();
                $mappedCount = $playlist->channels()
                    ->whereIn('group_id', $this->groups)
                    ->eligibleForEpgMapping()
                    ->whereNotNull('epg_channel_id')
                    ->count();
                $channels = $playlist->channels()
                    ->whereIn('group_id', $this->groups)
                    ->eligibleForEpgMapping()
                    ->when(! $this->force, function ($query) {
                        $query->where('epg_channel_id', null);
                    });
            } elseif ($playlist) {
                $totalChannelCount = $playlist->channels()->eligibleForEpgMapping()->count();
                $mappedCount = $playlist->channels()
                    ->eligibleForEpgMapping()
                    ->whereNotNull('epg_channel_id')
                    ->count();
                $channels = $playlist->channels()
                    ->eligibleForEpgMapping()
                    ->when(! $this->force, function ($query) {
                        $query->where('epg_channel_id', null);
                    });
            } else {
                // Error, somehow ended up here without a playlist or channels
                $error = 'No channels or playlist specified for EPG mapping.';
                Log::error("Error processing EPG mapping: {$error}");
                $map->update([
                    'status' => Status::Failed,
                    'errors' => $error,
                    'total_channel_count' => 0,
                    'current_mapped_count' => 0,
                    'progress' => 100,
                    'processing' => false,
                ]);

                Notification::make()
                    ->danger()
                    ->title("Error processing \"{$map->name}\"")
                    ->body($error)
                    ->broadcast($epg->user)
                    ->sendToDatabase($epg->user);

                return;
            }

            // Update the progress
            $progress = 0;
            $map->update([
                'total_channel_count' => $totalChannelCount,
                'current_mapped_count' => $mappedCount,
                'progress' => $progress += 3, // start at 3%
            ]);

            // Get the total channel count for processing
            $channelCount = $channels->count();

            // Create jobs array for batch processing
            $jobs = [];

            // Process channels in chunks
            $channelIds = $channels->pluck('id')->toArray();

            // The Rust worker runs the chunks and their updates; App\Jobs\RustWorker\EpgChannelsMapped
            // queues the completion
            $rustWorker = app(RustWorker::class);
            if ($rustWorker->canHandOff($this)) {
                $rustWorker->mapEpgChannels($epg, $map, $channelIds, $settings, $batchNo, $channelCount, $start, $this->queuedAt ?? microtime(true));

                return;
            }
            $chunks = array_chunk($channelIds, self::CHUNK_SIZE);

            // Create a processing job for each chunk
            foreach ($chunks as $chunk) {
                $jobs[] = new MapPlaylistChannelsToEpgChunk(
                    channelIds: $chunk,
                    epgId: $epg->id,
                    epgMapId: $map->id,
                    settings: $settings,
                    batchNo: $batchNo,
                    totalChannels: $channelCount
                );
            }

            // After all chunks are processed, we need to process the Job records they created
            // Add a job that will gather and process those Job records
            $jobs[] = new MapEpgToChannelsBatch($batchNo, $epg->id);

            // Last job in the batch - completion
            $jobs[] = new MapEpgToChannelsComplete($epg, 0, $channelCount, 0, $batchNo, $start);

            // Dispatch the batch
            Bus::chain($this->syncResetGuard($map->id)->guard($jobs))
                ->onConnection('redis') // force to use redis connection
                ->onQueue('import')
                ->catch(fn (Throwable $e) => self::mappingFailed($epg, $map, $e))
                ->dispatch();
        } catch (Exception $e) {
            // Log the exception
            logger()->error("Error processing \"{$map->name}\": {$e->getMessage()}");

            // Send notification
            Notification::make()
                ->danger()
                ->title("Error processing \"{$map->name}\"")
                ->body('Please view your notifications for details.')
                ->broadcast($epg->user);
            Notification::make()
                ->danger()
                ->title("Error processing \"{$map->name}\"")
                ->body($e->getMessage())
                ->sendToDatabase($epg->user);

            // Update the playlist
            $map->update([
                'status' => Status::Failed,
                'errors' => $e->getMessage(),
                'progress' => 100,
                'processing' => false,
            ]);
        }
    }

    /**
     * Fail the map when a job of its chain (or the Rust worker's run) failed.
     */
    public static function mappingFailed(Epg $epg, EpgMap $map, Throwable $e): void
    {
        $error = "Error processing \"{$map->name}\": {$e->getMessage()}";
        Notification::make()
            ->danger()
            ->title("Error processing \"{$map->name}\"")
            ->body('Please view your notifications for details.')
            ->broadcast($epg->user);
        Notification::make()
            ->danger()
            ->title("Error processing \"{$map->name}\"")
            ->body($error)
            ->sendToDatabase($epg->user);
        $map->update([
            'status' => Status::Failed,
            'channels' => 0, // not using...
            'errors' => $error,
            'progress' => 100,
            'processing' => false,
        ]);
    }

    /**
     * Handle a job failure.
     */
    public function failed(Throwable $exception): void
    {
        Log::error("EPG mapping job failed: {$exception->getMessage()}");
    }
}
