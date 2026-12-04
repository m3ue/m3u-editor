<?php

namespace App\Jobs;

use App\Enums\SyncRunPhase;
use App\Models\Channel;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\StreamFileSetting;
use App\Models\User;
use App\Services\PlaylistService;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use App\Settings\GeneralSettings;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Collection;

class SyncVodStrmFiles implements ShouldQueue
{
    use Queueable;

    /**
     * Do not retry on failure (e.g. upstream server unreachable).
     */
    public int $tries = 1;

    /**
     * Create a new job instance.
     *
     * @param  array<int>|null  $channel_ids  Optional list of explicit Channel IDs to sync.
     *                                        When provided, the sync, its cleanup and refresh are scoped to these IDs only.
     *                                        This avoids dispatching N independent jobs (and N media server refreshes)
     *                                        when bulk-syncing a user-selected subset of VOD channels.
     */
    public function __construct(
        public bool $notify = true,
        public ?Channel $channel = null,
        public ?Collection $channels = null,
        public ?Playlist $playlist = null,
        public bool $all_playlists = false,
        public ?int $playlist_id = null,
        public ?int $user_id = null,
        public ?array $channel_ids = null,
        public ?int $syncRunId = null,
        public ?SyncRunPhase $completionPhase = null,
    ) {
        // Run file synces on the dedicated queue
        $this->onQueue('file_sync');
    }

    /**
     * Hand the sync to the Rust worker: one run per playlist the channels belong to (a whole
     * playlist, or the selected channels of each). Its StrmFilesSynced finishes each run with
     * finishSync().
     */
    public function handle(): void
    {
        $rustWorker = app(RustWorker::class);
        foreach ($this->rustRuns() as $playlistId => $channelIds) {
            $run = new self(
                notify: $this->notify,
                playlist_id: $playlistId,
                user_id: $this->resolveUserId(),
                channel_ids: $channelIds,
                syncRunId: $this->syncRunId,
                completionPhase: $this->completionPhase,
            );
            $rustWorker->syncVodStrmFiles($run, [
                'sync_run_id' => $this->syncRunId,
                'completion_phase' => $this->completionPhase?->value,
                'notify' => $this->notify,
                'channel_ids' => $channelIds,
            ]);
        }
    }

    /**
     * The Rust runs this sync needs: playlist id => the channel ids to sync, or null for all of
     * the playlist's VOD channels.
     *
     * @return array<int, list<int>|null>
     */
    private function rustRuns(): array
    {
        $selected = match (true) {
            $this->channel !== null => [$this->channel->id],
            $this->channels !== null => $this->channels->pluck('id')->all(),
            default => $this->channel_ids,
        };

        if ($selected !== null) {
            $runs = [];
            foreach (array_chunk(array_map('intval', $selected), 10000) as $chunk) {
                Channel::query()
                    ->whereIntegerInRaw('id', $chunk)
                    ->whereNotNull('playlist_id')
                    ->when($this->resolveUserId(), fn ($query, int $userId) => $query->where('user_id', $userId))
                    ->toBase()
                    ->orderBy('id')
                    ->get(['id', 'playlist_id'])
                    ->each(function (object $row) use (&$runs): void {
                        $runs[(int) $row->playlist_id][] = (int) $row->id;
                    });
            }

            return $runs;
        }

        if ($this->all_playlists) {
            return Playlist::where('user_id', $this->resolveUserId())->orderBy('id')->pluck('id')
                ->mapWithKeys(fn (int $id): array => [$id => null])->all();
        }

        $playlistId = $this->resolvePlaylistId();

        return $playlistId === null ? [] : [$playlistId => null];
    }

    /**
     * The rest of the global cleanup once orphans are gone: refresh media servers, notify,
     * fire the playlist's post-processes and advance the pipeline. Also run by the Rust
     * worker's callback (StrmFilesSynced), which did the sync and cleanup.
     */
    public function finishSync(GeneralSettings $settings): void
    {
        $this->dispatchMediaServerRefreshForBulk($settings);

        if ($this->notify && $this->resolveUserId()) {
            $user = User::find($this->resolveUserId());
            if ($user) {
                Notification::make()
                    ->success()
                    ->title('STRM File Sync Completed')
                    ->body('All VOD STRM files have been synced.')
                    ->broadcast($user)
                    ->sendToDatabase($user);
            }
        }

        // Fire vod_stream_files_synced post-processes for the specific playlist
        $playlistId = $this->resolvePlaylistId();
        if (! $this->all_playlists && $playlistId) {
            $playlist = $this->playlist ?? Playlist::find($playlistId);
            if ($playlist) {
                dispatch(new FireStreamFilesSyncedEvent($playlist, 'vod_stream_files_synced'));
            }
        }

        // Advance the pipeline now that all cleanup work (orphan removal, media-server
        // refresh, post-process events) has completed.
        if ($this->syncRunId && $this->completionPhase) {
            app(SyncPipelineService::class)->completePhase($this->syncRunId, $this->completionPhase);
        }
    }

    /**
     * What the Rust worker needs to sync this playlist's VOD STRM files
     * (`strm_sync::VodOptions`): the settings and URLs that come from PHP services.
     *
     * @return array<string, mixed>
     */
    public function rustOptions(GeneralSettings $settings): array
    {
        $playlist = $this->playlist ?? Playlist::findOrFail($this->resolvePlaylistId());
        $owner = User::findOrFail($playlist->user_id);

        return [
            'playlist_id' => $playlist->id,
            'user_id' => $this->resolveUserId(),
            'global_setting_id' => $settings->default_vod_stream_file_setting_id,
            'stream_file_settings' => StreamFileSetting::all()
                ->mapWithKeys(fn (StreamFileSetting $setting): array => [(string) $setting->id => $setting->toSyncSettings()])
                ->all() ?: new \stdClass,
            // The naming services read these from the model, where null means the defaults
            'naming_settings' => StreamFileSetting::all()
                ->mapWithKeys(fn (StreamFileSetting $setting): array => [(string) $setting->id => [
                    'trash_movie_components' => $setting->trash_movie_components,
                    'trash_episode_components' => $setting->trash_episode_components,
                    'group_versions' => $setting->group_versions,
                ]])
                ->all() ?: new \stdClass,
            'legacy_settings' => [
                'enabled' => $settings->vod_stream_file_sync_enabled ?? false,
                'url_type' => 'proxy',
                'include_season' => $settings->vod_stream_file_sync_include_season ?? true,
                'path_structure' => $settings->vod_stream_file_sync_path_structure ?? ['group'],
                'filename_metadata' => $settings->vod_stream_file_sync_filename_metadata ?? [],
                'tmdb_id_format' => $settings->vod_stream_file_sync_tmdb_id_format ?? 'square',
                'clean_special_chars' => $settings->vod_stream_file_sync_clean_special_chars ?? false,
                'remove_consecutive_chars' => $settings->vod_stream_file_sync_remove_consecutive_chars ?? false,
                'replace_char' => $settings->vod_stream_file_sync_replace_char ?? 'space',
                'name_filter_enabled' => false,
                'name_filter_patterns' => [],
                'generate_nfo' => $settings->vod_stream_file_sync_generate_nfo ?? false,
            ],
            'legacy_sync_location' => $settings->vod_stream_file_sync_location ?? null,
            'proxy_url_prefix' => PlaylistService::getBaseUrl("/movie/{$owner->name}/{$playlist->getInternalAuthPassword()}/"),
            'prefer_media_server_sources' => (bool) $playlist->prefer_media_server_sources,
            'channel_ids' => $this->channel_ids,
        ];
    }

    /**
     * Dispatch media server refresh jobs for bulk VOD sync.
     */
    protected function dispatchMediaServerRefreshForBulk(GeneralSettings $settings): void
    {
        $integrationIds = collect();
        $playlistId = $this->resolvePlaylistId();
        $userId = $this->resolveUserId();

        if ($settings->default_vod_stream_file_setting_id) {
            $globalStreamFileSetting = StreamFileSetting::find($settings->default_vod_stream_file_setting_id);
            if ($globalStreamFileSetting?->refresh_media_server && $globalStreamFileSetting?->media_server_integration_id) {
                $integrationIds->push([
                    'id' => $globalStreamFileSetting->media_server_integration_id,
                    'delay' => $globalStreamFileSetting->refresh_delay_seconds ?? 5,
                ]);
            }
        }

        $channelStreamFileSettings = StreamFileSetting::query()
            ->forVod()
            ->where('refresh_media_server', true)
            ->whereNotNull('media_server_integration_id')
            ->whereHas('channels', function ($query) use ($playlistId, $userId) {
                $query->where('is_vod', true)->where('enabled', true);
                if ($userId) {
                    $query->where('user_id', $userId);
                }
                if (! $this->all_playlists && $playlistId) {
                    $query->where('playlist_id', $playlistId);
                }
                if ($this->channel_ids !== null) {
                    $query->whereIntegerInRaw('id', $this->channel_ids);
                }
            })
            ->get();

        foreach ($channelStreamFileSettings as $streamFileSetting) {
            if (! $integrationIds->contains('id', $streamFileSetting->media_server_integration_id)) {
                $integrationIds->push([
                    'id' => $streamFileSetting->media_server_integration_id,
                    'delay' => $streamFileSetting->refresh_delay_seconds ?? 5,
                ]);
            }
        }

        $groupStreamFileSettings = StreamFileSetting::query()
            ->forVod()
            ->where('refresh_media_server', true)
            ->whereNotNull('media_server_integration_id')
            ->whereHas('groups', function ($query) use ($playlistId, $userId) {
                if ($userId) {
                    $query->where('user_id', $userId);
                }
                if (! $this->all_playlists && $playlistId) {
                    $query->where('playlist_id', $playlistId);
                }
                if ($this->channel_ids !== null) {
                    $query->whereHas('channels', function ($q) {
                        $q->whereIntegerInRaw('id', $this->channel_ids);
                    });
                }
            })
            ->get();

        foreach ($groupStreamFileSettings as $streamFileSetting) {
            if (! $integrationIds->contains('id', $streamFileSetting->media_server_integration_id)) {
                $integrationIds->push([
                    'id' => $streamFileSetting->media_server_integration_id,
                    'delay' => $streamFileSetting->refresh_delay_seconds ?? 5,
                ]);
            }
        }

        foreach ($integrationIds as $integrationData) {
            $integration = MediaServerIntegration::find($integrationData['id']);
            if ($integration) {
                RefreshMediaServerLibraryJob::dispatch($integration, $this->notify)
                    ->delay(now()->addSeconds($integrationData['delay']));
            }
        }
    }

    private function resolvePlaylistId(): ?int
    {
        return $this->playlist_id ?? $this->playlist?->id;
    }

    private function resolveUserId(): ?int
    {
        return $this->user_id ?? $this->playlist?->user_id;
    }
}
