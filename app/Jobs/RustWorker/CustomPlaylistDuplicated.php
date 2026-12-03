<?php

namespace App\Jobs\RustWorker;

use App\Jobs\DuplicateCustomPlaylist;
use App\Models\CustomPlaylist;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\DB;
use Spatie\Tags\Tag;

/**
 * Pushed onto the `default` queue by the Rust worker once it copied a custom playlist's
 * channel and series links and their tags to its duplicate (`custom-playlist.duplicate-items`):
 * sends DuplicateCustomPlaylist's notifications. When the copy failed, removes the duplicate
 * (its tags, bouquets and links), as the PHP job's rollback leaves nothing behind.
 */
class CustomPlaylistDuplicated
{
    /**
     * @param  array{result: array{channels: int, series: int}, context: array{source_id: int, copy_id: int, copy_name: string}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $source = CustomPlaylist::find($data['context']['source_id']);
        if ($source !== null) {
            DuplicateCustomPlaylist::notifyDuplicated($source, $data['context']['copy_name']);
        }

        $job->delete();
    }

    /**
     * @param  array{result: array{message: string}, context: array{source_id: int, copy_id: int}}  $data
     */
    public function failed(Job $job, array $data): void
    {
        $copy = CustomPlaylist::find($data['context']['copy_id']);
        if ($copy !== null) {
            DB::transaction(function () use ($copy): void {
                $tagIds = Tag::whereIn('type', [$copy->uuid, $copy->uuid.'-category'])->pluck('id');
                DB::table('taggables')->whereIn('tag_id', $tagIds)->delete();
                Tag::whereKey($tagIds)->delete();
                DB::table('bouquets')->where('custom_playlist_id', $copy->id)->delete();
                DB::table('channel_custom_playlist')->where('custom_playlist_id', $copy->id)->delete();
                DB::table('series_custom_playlist')->where('custom_playlist_id', $copy->id)->delete();
                $copy->deleteQuietly();
            });
        }

        $source = CustomPlaylist::find($data['context']['source_id']);
        if ($source !== null) {
            DuplicateCustomPlaylist::notifyFailed($source, $data['result']['message']);
        }

        $job->delete();
    }
}
