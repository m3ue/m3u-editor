<?php

namespace App\Jobs\RustWorker;

use App\Models\Channel;
use App\Models\DvrRecording;
use App\Models\Episode;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `default` queue by the Rust app after it deleted a recording for an
 * Xtream client: the rest of DvrRecording's deleting hook, which the Rust app leaves to
 * the editor (the file and its sidecars on the DVR disk, the library items made from the
 * recording with their own model hooks, then the empty library directories).
 */
class DvrRecordingDeleted
{
    /**
     * @param  array{recording_id: int, dvr_setting_id: int, file_path: ?string, vod_channel_id: ?int, vod_episode_id: ?int}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $recording = (new DvrRecording)->forceFill([
            'id' => (int) $data['recording_id'],
            'dvr_setting_id' => (int) $data['dvr_setting_id'],
            'file_path' => $data['file_path'],
        ]);

        $recording->deleteRecordedFiles();
        DvrRecording::deleteLibraryItems(
            $data['vod_channel_id'] !== null ? Channel::find($data['vod_channel_id']) : null,
            $data['vod_episode_id'] !== null ? Episode::find($data['vod_episode_id']) : null,
            $recording->id,
        );
        $recording->pruneRecordedDirs();

        $job->delete();
    }
}
