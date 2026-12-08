<?php

namespace App\Listeners;

use App\Events\SyncCompleted;
use App\Jobs\MergeChannels;
use App\Models\CustomPlaylist;
use App\Models\Epg;
use App\Models\Playlist;
use App\Services\PlaylistService;
use App\Services\RustWorker;
use Illuminate\Support\Collection;

class SyncListener
{
    /**
     * Hand the finished sync to the Rust worker's `sync.completed`, which runs what follows it
     * (rust-worker/src/playlist/sync_listener.rs): a playlist's name rules, merges, scrubbers,
     * probe and custom playlist rules, its Plex DVR sync, post processes and plugin hook; a
     * custom playlist's processing rules; an EPG's cache rebuild.
     */
    public function handle(SyncCompleted $event): void
    {
        $model = match (true) {
            $event->model instanceof Playlist => 'playlist',
            $event->model instanceof CustomPlaylist => 'custom_playlist',
            $event->model instanceof Epg => 'epg',
            default => null,
        };
        if ($model !== null) {
            app(RustWorker::class)->syncCompleted($model, (int) $event->model->getKey(), $event->syncRunId);
        }
    }

    public static function mergesVod(Playlist $playlist): bool
    {
        return (bool) ($playlist->auto_merge_config['merge_vod'] ?? false);
    }

    public static function mergesSeries(Playlist $playlist): bool
    {
        return (bool) ($playlist->auto_merge_config['merge_series'] ?? false);
    }

    /**
     * Build a MergeChannels job from playlist config for one content type. Live always
     * matches by stream ID; VOD uses the configured VOD Merge key.
     *
     * Public/static so SyncPipelineService and the channel scrubber can reuse this
     * builder. Callers decide whether that content type is enabled.
     */
    public static function getMergeJob(Playlist $playlist, string $contentType = 'live'): MergeChannels
    {
        $config = $playlist->auto_merge_config ?? [];
        $useResolution = $config['check_resolution'] ?? false;
        $forceCompleteRemerge = $config['force_complete_remerge'] ?? false;
        $preferCatchupAsPrimary = $config['prefer_catchup_as_primary'] ?? false;
        $newChannelsOnly = $config['new_channels_only'] ?? true;
        $deactivateFailover = (bool) ($playlist->auto_merge_deactivate_failover ?? false);
        $scrubberAwareMasterSelection = (bool) ($config['scrubber_aware_master_selection'] ?? false);

        ['playlists' => $playlists, 'playlistId' => $effectivePlaylistId] = self::mergeSources($playlist);

        return new MergeChannels(
            user: $playlist->user,
            playlists: $playlists,
            playlistId: $effectivePlaylistId,
            checkResolution: $useResolution,
            deactivateFailoverChannels: $deactivateFailover,
            forceCompleteRemerge: $forceCompleteRemerge,
            preferCatchupAsPrimary: $preferCatchupAsPrimary,
            weightedConfig: self::buildWeightedConfig($config),
            newChannelsOnly: $newChannelsOnly,
            regexPatterns: ! empty($config['regex_patterns'] ?? []) ? $config['regex_patterns'] : null,
            fallbackMergeConfig: PlaylistService::buildMergeFallbackConfig($config),
            contentType: $contentType,
            mergeKey: $contentType === 'vod' ? ($config['merge_key'] ?? 'stream_id') : 'stream_id',
            scrubberAwareMasterSelection: $scrubberAwareMasterSelection,
        );
    }

    /**
     * The playlists an auto-merge covers (this playlist plus its failover playlists)
     * and the playlist preferred as master.
     *
     * @return array{playlists: Collection<int, array{playlist_failover_id: int|string}>, playlistId: int}
     */
    private static function mergeSources(Playlist $playlist): array
    {
        $config = $playlist->auto_merge_config ?? [];
        $preferredPlaylistId = $config['preferred_playlist_id'] ?? null;

        $playlists = collect([['playlist_failover_id' => $playlist->id]]);

        foreach ($config['failover_playlists'] ?? [] as $failover) {
            $failoverId = is_array($failover) ? ($failover['playlist_failover_id'] ?? null) : $failover;
            if ($failoverId && $failoverId != $playlist->id) {
                $playlists->push(['playlist_failover_id' => $failoverId]);
            }
        }

        return [
            'playlists' => $playlists,
            'playlistId' => $preferredPlaylistId ? (int) $preferredPlaylistId : $playlist->id,
        ];
    }

    /**
     * Build weighted config array from playlist config if any weighted options are set
     */
    private static function buildWeightedConfig(array $config): ?array
    {
        $hasWeightedOptions = ! empty($config['priority_attributes'])
            || ! empty($config['group_priorities'])
            || ! empty($config['priority_keywords'])
            || isset($config['prefer_codec'])
            || ($config['exclude_disabled_groups'] ?? false);

        if (! $hasWeightedOptions) {
            return null; // Use legacy behavior
        }

        return [
            'priority_attributes' => $config['priority_attributes'] ?? null,
            'group_priorities' => $config['group_priorities'] ?? [],
            'priority_keywords' => $config['priority_keywords'] ?? [],
            'prefer_codec' => $config['prefer_codec'] ?? null,
            'exclude_disabled_groups' => $config['exclude_disabled_groups'] ?? false,
        ];
    }
}
