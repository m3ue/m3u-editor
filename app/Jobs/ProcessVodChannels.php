<?php

namespace App\Jobs;

use App\Enums\Status;
use App\Models\Channel;
use App\Models\Playlist;
use App\Services\RustWorker;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\Log;

/**
 * Fetch VOD metadata from the Xtream provider on the Rust worker: a playlist's due movies
 * (`playlist.fetch-vod-metadata`, finished by ProcessVodChannelsComplete), or named channels
 * for the fetch actions (one run per playlist, which notifies who asked).
 */
class ProcessVodChannels implements ShouldQueue
{
    use Queueable;

    // Don't retry the job on failure
    public $tries = 1;

    // Timeout for initial setup (not for processing all channels)
    public $timeout = 60 * 5;

    // Number of channels to process per chunk
    public const CHUNK_SIZE = 100;

    /**
     * Create a new job instance.
     *
     * @param  array<int>|null  $channelIds  named channels (the fetch actions), in place of $channel
     */
    public function __construct(
        public ?Playlist $playlist = null,
        public ?Channel $channel = null,
        public bool $force = false,
        public ?int $syncRunId = null,
        public ?array $channelIds = null,
    ) {
        //
    }

    /**
     * Execute the job.
     */
    public function handle(RustWorker $rustWorker): void
    {
        $channelIds = $this->channelIds ?? ($this->channel ? [$this->channel->id] : null);
        if ($channelIds !== null) {
            $this->fetchNamedChannels($rustWorker, $channelIds);

            return;
        }

        if ($this->playlist === null) {
            Log::error('Unable to process VOD channels: Playlist is null');

            return;
        }

        $this->fetchPlaylist($rustWorker, $this->playlist);
    }

    /**
     * One Rust run per playlist of the named channels (each has its own provider).
     *
     * @param  array<int>  $channelIds
     */
    protected function fetchNamedChannels(RustWorker $rustWorker, array $channelIds): void
    {
        $byPlaylist = Channel::query()
            ->whereIn('id', $channelIds)
            ->whereNotNull('playlist_id')
            ->orderBy('id')
            ->get(['id', 'playlist_id'])
            ->groupBy('playlist_id');

        foreach ($byPlaylist as $playlistId => $channels) {
            $playlist = Playlist::find($playlistId);
            if ($playlist === null || ! $playlist->xtream) {
                Log::error('Xtream service initialization failed for playlist ID '.$playlistId);

                continue;
            }

            $rustWorker->fetchVodMetadataItems($playlist, $channels->pluck('id')->all(), $playlist->user_id, $this->force);
        }
    }

    /**
     * The playlist's due movies in CHUNK_SIZE chunks; with $force, every enabled one, each
     * fetched again.
     */
    protected function fetchPlaylist(RustWorker $rustWorker, Playlist $playlist): void
    {
        $query = $playlist->channels()
            ->where([
                ['is_vod', true],
                ['enabled', true],
                ['source_id', '!=', null],
            ])
            ->when(! $this->force, function ($query) {
                return $query->whereNull('last_metadata_fetch');
            });

        $total = $query->count();

        if ($total === 0) {
            Log::info('No VOD channels to process for playlist ID '.$playlist->id);
            $playlist->update([
                'processing' => [
                    ...$playlist->processing ?? [],
                    'vod_processing' => false,
                ],
                'status' => Status::Completed,
                'vod_progress' => 100,
            ]);

            // Still dispatch the completion job so TMDB fetch and stream file sync run
            // even when there are no new channels to fetch metadata for.
            dispatch(new ProcessVodChannelsComplete(playlist: $playlist, syncRunId: $this->syncRunId));

            return;
        }

        // Update the playlist status to processing
        $playlist->update([
            'processing' => [
                ...$playlist->processing ?? [],
                'vod_processing' => true,
            ],
            'status' => Status::Processing,
            'errors' => null,
            'vod_progress' => 0,
        ]);

        // Notify user that VOD processing is starting
        Notification::make()
            ->info()
            ->title('VOD Sync Started')
            ->body("Processing {$total} VOD channels for playlist: {$playlist->name}. This may take a while.")
            ->broadcast($playlist->user)
            ->sendToDatabase($playlist->user);

        Log::info("Starting chunked VOD processing for playlist ID {$playlist->id}: {$total} channels in ".(int) ceil($total / self::CHUNK_SIZE).' chunks');

        $chunks = [];
        $query->select('id')->orderBy('id')->chunk(self::CHUNK_SIZE, function ($channels) use (&$chunks): void {
            $chunks[] = $channels->pluck('id')->all();
        });

        $rustWorker->fetchVodMetadata($playlist, $chunks, ['sync_run_id' => $this->syncRunId], $this->force);
    }
}
