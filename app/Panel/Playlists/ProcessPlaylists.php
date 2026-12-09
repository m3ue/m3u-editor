<?php

namespace App\Panel\Playlists;

use App\Enums\PlaylistSourceType;
use App\Enums\Status;
use App\Jobs\ProcessM3uImport;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\User;
use App\Panel\PanelAction;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use Illuminate\Support\Facades\Bus;

/**
 * Sync and process playlists: a media server playlist with an integration syncs its
 * library, any other starts a forced import in a new sync run.
 */
class ProcessPlaylists extends PanelAction
{
    public const PATH = 'playlists/process';

    /** The source types a media server integration syncs. */
    public const MEDIA_SERVER_SOURCES = [
        PlaylistSourceType::Emby,
        PlaylistSourceType::Jellyfin,
        PlaylistSourceType::Plex,
        PlaylistSourceType::AIOStreams,
    ];

    public function __construct(private SyncPipelineService $syncPipeline) {}

    /**
     * @param  array<string, mixed>  $input
     * @return array{processing: list<int>, media_server: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $processing = [];
        $mediaServer = [];
        foreach ($this->authorized($user, $input, Playlist::class) as $playlist) {
            if (in_array($playlist->source_type, self::MEDIA_SERVER_SOURCES, true)) {
                $integration = MediaServerIntegration::where('playlist_id', $playlist->id)->first();
                if ($integration) {
                    app(RustWorker::class)->syncMediaServer($integration->id);
                    $mediaServer[] = $playlist->id;

                    continue;
                }
            }

            $playlist->update([
                'status' => Status::Processing,
                'progress' => 0,
                'vod_progress' => 0,
                'resync_attempt' => 0,
            ]);
            $syncRun = $this->syncPipeline->startImport($playlist, trigger: 'filament_refresh');
            Bus::dispatch(new ProcessM3uImport($playlist, force: true, syncRunId: $syncRun->id));
            $processing[] = $playlist->id;
        }

        return ['processing' => $processing, 'media_server' => $mediaServer];
    }
}
