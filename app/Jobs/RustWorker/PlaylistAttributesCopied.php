<?php

namespace App\Jobs\RustWorker;

use App\Jobs\CopyAttributesToPlaylist;
use App\Models\Playlist;
use Exception;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `default` queue by the Rust worker once it wrote a CopyAttributesToPlaylist
 * run (`playlist.copy-attributes`): the job finishes it (custom playlist group tags, EPG cache
 * file, notification), or notifies the failure.
 */
class PlaylistAttributesCopied
{
    /**
     * @param  array{result: array{results: int, updated: int, created: int, duplicate_match_keys: int, report: array<string, int>|null, tag_candidates: array<int, array{source_channel_id: int, target_channel_id: int, custom_playlist_id: int}>}, context: array{source_id: int, target_id: int, migration_mode: bool}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $copy = self::job($data);
        $copy?->finishFromRust($data['result']);
        $job->delete();
    }

    /**
     * @param  array{result: array{message: string}, context: array{source_id: int, target_id: int, migration_mode: bool}}  $data
     */
    public function failed(Job $job, array $data): void
    {
        $copy = self::job($data);
        $target = $copy ? Playlist::find($copy->targetId) : null;
        if ($copy && $target) {
            $copy->notifyFailed($copy->source, $target, new Exception($data['result']['message']));
        }
        $job->delete();
    }

    /**
     * The job, as far as finishing it needs: its playlists and mode.
     *
     * @param  array{context: array{source_id: int, target_id: int, migration_mode: bool}}  $data
     */
    private static function job(array $data): ?CopyAttributesToPlaylist
    {
        $source = Playlist::find($data['context']['source_id']);

        return $source
            ? new CopyAttributesToPlaylist($source, (int) $data['context']['target_id'], [], [], migrationMode: (bool) $data['context']['migration_mode'])
            : null;
    }
}
