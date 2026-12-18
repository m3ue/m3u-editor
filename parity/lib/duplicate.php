<?php

/**
 * The duplicate suite: DuplicatePlaylist over an imported playlist with what the copy must
 * carry over or leave (merged groups and categories, a trashed group, failover clones, failover
 * links, a group stream profile its channels inherit, seasons and episodes, bouquets), in PHP
 * or as the options the editor hands the Rust worker.
 *
 * Usage: DB_DATABASE=<copy> php duplicate.php setup <playlist_id>
 *        DB_DATABASE=<copy> php duplicate.php php <playlist_id>
 *        DB_DATABASE=<copy> php duplicate.php options <playlist_id> <out.json>
 *
 * The callback only sends notifications, so the suite compares the copy the worker made.
 */

use App\Jobs\DuplicatePlaylist;
use App\Models\Playlist;
use App\Services\RustWorker;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\DB;

require __DIR__.'/bootstrap.php';

$mode = $argv[1];

if ($mode === 'setup') {
    $playlist = Playlist::findOrFail((int) $argv[2]);
    $id = $playlist->id;
    $user = $playlist->user_id;

    // A merged live group folding two others, and a trashed one
    $live = DB::table('groups')->where('playlist_id', $id)->where('type', 'live')->orderBy('id')->limit(4)->pluck('id')->all();
    $merged = DB::table('groups')->insertGetId(['name' => 'Merged Live', 'name_internal' => 'Merged Live', 'user_id' => $user, 'playlist_id' => $id, 'type' => 'live', 'is_merged' => true, 'custom' => true, 'import_batch_no' => 'parity', 'created_at' => now(), 'updated_at' => now()]);
    DB::table('groups')->whereIn('id', [$live[0], $live[1]])->update(['parent_id' => $merged]);
    DB::table('groups')->where('id', $live[3])->update(['deleted_at' => now()]);

    // A group stream profile, which the group's channels without one inherit on copy
    $profile = DB::table('stream_profiles')->insertGetId(['user_id' => $user, 'name' => 'Parity profile', 'created_at' => now(), 'updated_at' => now()]);
    DB::table('groups')->where('id', $live[2])->update(['stream_profile_id' => $profile]);
    DB::statement("update channels set stream_profile_id = {$profile} where group_id = {$live[2]} and id % 3 = 0");

    // Failover clones (never copied) and failover links between live channels
    $channels = DB::table('channels')->where('playlist_id', $id)->where('is_vod', false)->orderBy('id')->limit(300)->pluck('id')->all();
    DB::table('channels')->whereIn('id', array_slice($channels, 290))->update(['is_aio_failover_clone' => true]);
    for ($i = 0; $i + 2 < 280; $i += 3) {
        DB::table('channel_failovers')->insert([
            ['user_id' => $user, 'channel_id' => $channels[$i], 'channel_failover_id' => $channels[$i + 1], 'sort' => 1],
            ['user_id' => $user, 'channel_id' => $channels[$i], 'channel_failover_id' => $channels[$i + 2], 'sort' => 2],
        ]);
    }

    // Bouquets
    DB::table('bouquets')->insert([
        ['user_id' => $user, 'playlist_id' => $id, 'name' => 'Parity bouquet', 'kind' => 'allow', 'created_at' => now(), 'updated_at' => now()],
        ['user_id' => $user, 'playlist_id' => $id, 'name' => 'Parity block list', 'kind' => 'block', 'created_at' => now(), 'updated_at' => now()],
    ]);

    // A merged category folding two others; seasons and episodes for 20 series (one a clone)
    $categories = DB::table('categories')->where('playlist_id', $id)->orderBy('id')->limit(2)->pluck('id')->all();
    $mergedCategory = DB::table('categories')->insertGetId(['name' => 'Merged Shows', 'name_internal' => 'Merged Shows', 'user_id' => $user, 'playlist_id' => $id, 'is_merged' => true, 'import_batch_no' => 'parity', 'created_at' => now(), 'updated_at' => now()]);
    DB::table('categories')->whereIn('id', $categories)->update(['parent_id' => $mergedCategory]);
    foreach (DB::table('series')->where('playlist_id', $id)->orderBy('id')->limit(20)->get(['id', 'category_id']) as $index => $series) {
        foreach ([2, 1] as $number) {
            $season = DB::table('seasons')->insertGetId(['name' => "Season {$number}", 'season_number' => $number, 'import_batch_no' => 'parity', 'user_id' => $user, 'playlist_id' => $id, 'series_id' => $series->id, 'category_id' => $series->category_id]);
            for ($episode = 1; $episode <= 3; $episode++) {
                DB::table('episodes')->insert([
                    'title' => "S{$number}E{$episode}", 'import_batch_no' => 'parity', 'user_id' => $user, 'playlist_id' => $id,
                    'series_id' => $series->id, 'season_id' => $season, 'season' => $number, 'episode_num' => $episode,
                    'info' => json_encode(['plot' => "Episode {$episode}", 'url' => 'https://img.parity.test/e.jpg']),
                    'is_aio_failover_clone' => $index === 3 && $episode === 2,
                ]);
            }
        }
    }

    return;
}

$playlist = Playlist::findOrFail((int) $argv[2]);

if ($mode === 'php') {
    (new DuplicatePlaylist($playlist))->handle();
} elseif ($mode === 'options') {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $worker->shouldReceive('push')->once()->andReturnUsing(function (string $name, array $data) use ($argv): string {
        file_put_contents($argv[3], json_encode($data, JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));
        file_put_contents($argv[3].'.options', json_encode($data['options'], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));

        return 'parity';
    });
    app()->instance(RustWorker::class, $worker);
    $duplicate = new DuplicatePlaylist($playlist);
    $duplicate->setJob(Mockery::mock(Job::class));
    $duplicate->handle();
}
