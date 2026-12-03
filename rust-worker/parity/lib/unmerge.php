<?php

/**
 * The unmerge suite: UnmergeChannels and UnmergeEpisodes over seeded failover links (some
 * failovers disabled by the merge, one a failover clone, one of another user's), in PHP or as
 * the options the editor hands the Rust worker.
 *
 * Usage: DB_DATABASE=<copy> php unmerge.php setup <playlist_id>
 *        DB_DATABASE=<copy> php unmerge.php php <playlist_id> <case>
 *        DB_DATABASE=<copy> php unmerge.php options <playlist_id> <case> <out.json>
 *        DB_DATABASE=<copy> php unmerge.php callback <out.json> <worker_output>
 *
 * Cases: channels-playlist, channels-group, channels-all, episodes-playlist, episodes-all (each
 * reactivating the failovers, but channels-group).
 */

use App\Jobs\RustWorker\Unmerged;
use App\Jobs\UnmergeChannels;
use App\Jobs\UnmergeEpisodes;
use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\DB;

require __DIR__.'/bootstrap.php';

$mode = $argv[1];

if ($mode === 'setup') {
    $playlist = Playlist::findOrFail((int) $argv[2]);
    $id = $playlist->id;
    $user = $playlist->user_id;
    $other = User::factory()->create()->id;

    // Channel links: each live channel of the first 600 is the master of the next one, whose
    // copy the merge disabled (every third), one link to a failover clone, one of another user
    $channels = DB::table('channels')->where('playlist_id', $id)->where('is_vod', false)->orderBy('id')->limit(600)->pluck('id')->all();
    DB::table('channels')->whereIn('id', $channels)->update(['enabled' => true]);
    for ($i = 0; $i + 1 < count($channels); $i += 2) {
        DB::table('channel_failovers')->insert(['user_id' => $i === 10 ? $other : $user, 'channel_id' => $channels[$i], 'channel_failover_id' => $channels[$i + 1], 'sort' => 1]);
        if ($i % 3 === 0) {
            DB::table('channels')->where('id', $channels[$i + 1])->update(['enabled' => false]);
        }
    }
    DB::table('channels')->where('id', $channels[21])->update(['is_aio_failover_clone' => true]);

    // Episode links: a season of five episodes for 40 series, each series the failover of the next
    $series = DB::table('series')->where('playlist_id', $id)->orderBy('id')->limit(40)->pluck('id')->all();
    $episodes = [];
    foreach ($series as $seriesId) {
        $seasonId = DB::table('seasons')->insertGetId(['name' => 'Season 1', 'import_batch_no' => 'parity', 'user_id' => $user, 'playlist_id' => $id, 'series_id' => $seriesId, 'season_number' => 1]);
        for ($number = 1; $number <= 5; $number++) {
            $episodes[$seriesId][] = DB::table('episodes')->insertGetId([
                'title' => "Episode {$number}", 'import_batch_no' => 'parity', 'user_id' => $user, 'playlist_id' => $id,
                'series_id' => $seriesId, 'season_id' => $seasonId, 'season' => 1, 'episode_num' => $number, 'enabled' => true,
            ]);
        }
    }
    for ($i = 0; $i + 1 < count($series); $i += 2) {
        DB::table('series_failovers')->insert(['user_id' => $user, 'series_id' => $series[$i], 'series_failover_id' => $series[$i + 1], 'sort' => 1]);
        foreach ($episodes[$series[$i]] as $number => $episodeId) {
            $failover = $episodes[$series[$i + 1]][$number];
            DB::table('episode_failovers')->insert(['user_id' => $i === 4 ? $other : $user, 'episode_id' => $episodeId, 'episode_failover_id' => $failover, 'sort' => 1]);
            if ($number % 2 === 0) {
                DB::table('episodes')->where('id', $failover)->update(['enabled' => false]);
            }
        }
    }

    return;
}

$job = function (Playlist $playlist, string $case): object {
    $user = User::findOrFail($playlist->user_id);
    $groupId = (int) DB::table('channels')->where('playlist_id', $playlist->id)->where('is_vod', false)->orderBy('id')->value('group_id');

    return match ($case) {
        'channels-playlist' => new UnmergeChannels($user, playlistId: $playlist->id, reactivateChannels: true),
        'channels-group' => new UnmergeChannels($user, groupId: $groupId),
        'channels-all' => new UnmergeChannels($user, reactivateChannels: true),
        'episodes-playlist' => new UnmergeEpisodes($user, playlistId: $playlist->id, reactivateEpisodes: true),
        'episodes-all' => new UnmergeEpisodes($user, reactivateEpisodes: true),
    };
};

if ($mode === 'php') {
    $job(Playlist::findOrFail((int) $argv[2]), $argv[3])->handle();
} elseif ($mode === 'options') {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $worker->shouldReceive('push')->once()->andReturnUsing(function (string $name, array $data) use ($argv): string {
        file_put_contents($argv[4], json_encode($data, JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));
        file_put_contents($argv[4].'.options', json_encode($data['options'], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));

        return 'parity';
    });
    app()->instance(RustWorker::class, $worker);
    $unmerge = $job(Playlist::findOrFail((int) $argv[2]), $argv[3]);
    $unmerge->setJob(Mockery::mock(Job::class));
    $unmerge->handle();
} elseif ($mode === 'callback') {
    $data = json_decode(file_get_contents($argv[2]), true);
    $output = file_get_contents($argv[3]);
    $result = json_decode(substr($output, strrpos($output, '{"')), true);
    $queueJob = Mockery::mock(Job::class);
    $queueJob->shouldReceive('delete');
    (new Unmerged)->handle($queueJob, ['result' => $result, 'context' => $data['context']]);
}
