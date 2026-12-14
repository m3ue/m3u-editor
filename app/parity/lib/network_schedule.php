<?php

/**
 * The network-schedule suite: RegenerateNetworkSchedule (NetworkScheduleService) over networks
 * built from the imported playlist's VOD channels and episodes, case after case on the same
 * database (so the continue cases build on the earlier schedules), in PHP or as the options
 * the editor hands the Rust worker. The clock is frozen at each case's time on both sides.
 *
 * Usage: DB_DATABASE=<copy> php network_schedule.php setup <playlist_id>
 *        DB_DATABASE=<copy> php network_schedule.php cases
 *        DB_DATABASE=<copy> php network_schedule.php php <case>
 *        DB_DATABASE=<copy> php network_schedule.php options <case> <out.json>
 *
 * Networks: "Parity Sequential" (pins, one colliding, sort_order ties, a missing item,
 * durations in every format the service reads), "Parity Shuffle" (weights, two chains, a missing item, a pin),
 * "Parity Short" (no loop), "Parity Pins" and "Parity Pins Shuffle" (pinned items only).
 */

use App\Jobs\RegenerateNetworkSchedule;
use App\Models\Network;
use App\Models\Playlist;
use App\Services\NetworkScheduleService;
use App\Services\RustWorker;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Carbon;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Str;

require __DIR__.'/bootstrap.php';

Bus::fake();
$mode = $argv[1];
$network = fn (string $name): Network => Network::where('name', $name)->firstOrFail();

if ($mode === 'setup') {
    $playlist = Playlist::findOrFail((int) $argv[2]);
    $user = $playlist->user_id;
    $make = fn (string $name, string $type, bool $loop, int $days): Network => Network::factory()->create([
        'name' => $name, 'uuid' => Str::uuid()->toString(), 'user_id' => $user, 'schedule_type' => $type,
        'loop_content' => $loop, 'schedule_window_days' => $days, 'channel_number' => null, 'description' => null,
    ]);
    $add = function (Network $network, string $type, int $id, int $sort, array $extra = []): void {
        DB::table('network_content')->insert(array_merge([
            'network_id' => $network->id, 'contentable_type' => $type, 'contentable_id' => $id, 'sort_order' => $sort,
            'weight' => 1, 'created_at' => now(), 'updated_at' => now(),
        ], $extra));
    };

    // VOD channels with a duration, title, description and image in each form the service reads
    $vod = DB::table('channels')->where('playlist_id', $playlist->id)->where('is_vod', true)->orderBy('id')->limit(40)->pluck('id')->all();
    $durations = [
        [['duration_secs' => 5400], null],
        [['duration' => '01:42:30'], null],
        [['duration' => '95:10'], null],
        [[], ['info' => ['duration_secs' => '3600']]],
        [[], ['info' => ['duration' => '00:52:00']]],
        [['duration_secs' => '0'], null],
        [['duration_secs' => 'abc', 'duration' => '1:00:00'], null],
        [[], null],
        [['duration' => 2700.9], null],
        [['duration_secs' => 1000.5], null],
        [[], ['info' => ['duration_secs' => '0']]],
        [['duration' => "45:00\n"], null],
    ];
    foreach ($vod as $index => $id) {
        [$info, $movieData] = $durations[$index % count($durations)];
        $info += match ($index % 3) {
            0 => ['o_name' => "Original {$index}", 'plot' => "Plot {$index}", 'cover_big' => "https://img.parity.test/{$index}.jpg"],
            1 => ['name' => "Named {$index}", 'description' => "About {$index}"],
            default => ['o_name' => ''],
        };
        if ($movieData !== null && $index % 2 === 0) {
            $movieData['info'] += ['description' => "Movie {$index}", 'movie_image' => "https://img.parity.test/m{$index}.jpg"];
        }
        DB::table('channels')->where('id', $id)->update([
            'info' => json_encode($info),
            'movie_data' => $movieData === null ? null : json_encode($movieData),
            'logo' => $index % 4 === 0 ? "https://img.parity.test/logo{$index}.png" : null,
        ]);
    }
    $live = DB::table('channels')->where('playlist_id', $playlist->id)->where('is_vod', false)->orderBy('id')->limit(2)->pluck('id')->all();

    // Episodes of two series, one without a cover of its own
    $episodes = [];
    foreach (DB::table('series')->where('playlist_id', $playlist->id)->orderBy('id')->limit(2)->get(['id', 'category_id']) as $seriesIndex => $series) {
        DB::table('series')->where('id', $series->id)->update(['cover' => "https://img.parity.test/series{$seriesIndex}.jpg"]);
        $season = DB::table('seasons')->insertGetId(['name' => 'Season 1', 'season_number' => 1, 'import_batch_no' => 'parity', 'user_id' => $user, 'playlist_id' => $playlist->id, 'series_id' => $series->id, 'category_id' => $series->category_id]);
        for ($number = 1; $number <= 5; $number++) {
            $episodes[] = DB::table('episodes')->insertGetId([
                'title' => "Episode {$number}", 'import_batch_no' => 'parity', 'user_id' => $user, 'playlist_id' => $playlist->id,
                'series_id' => $series->id, 'season_id' => $season, 'season' => $number === 5 ? null : 1, 'episode_num' => $number,
                'cover' => $number % 2 === 0 ? null : "https://img.parity.test/e{$number}.jpg",
                'info' => json_encode(match ($number) {
                    1 => ['duration_secs' => 2580, 'plot' => 'First'],
                    2 => ['duration' => '00:44:10'],
                    3 => ['duration_secs' => '-5', 'movie_image' => 'https://img.parity.test/still.jpg'],
                    4 => ['plot' => ''],
                    default => ['duration' => '21:30', 'cover_big' => ''],
                }),
            ]);
        }
    }

    // Sequential: VOD channels (two sort_order ties), episodes, a live channel and three pins
    // (the 20:30 one collides with the 20:00 one and loses)
    $sequential = $make('Parity Sequential', 'sequential', true, 3);
    foreach (array_slice($vod, 0, 14) as $index => $id) {
        $add($sequential, 'App\Models\Channel', $id, $index === 6 ? 5 : $index + 1);
    }
    foreach (array_slice($episodes, 0, 6) as $index => $id) {
        $add($sequential, 'App\Models\Episode', $id, 20 + $index);
    }
    $add($sequential, 'App\Models\Channel', $live[0], 30);
    // An item whose channel no longer exists, mid-rotation
    $add($sequential, 'App\Models\Channel', 999999998, 3);
    $add($sequential, 'App\Models\Channel', $vod[14], 31, ['pin_day_of_week' => 'tuesday', 'pin_time_of_day' => '20:00']);
    $add($sequential, 'App\Models\Channel', $vod[15], 32, ['pin_day_of_week' => 'Tuesday', 'pin_time_of_day' => '20:30']);
    $add($sequential, 'App\Models\Episode', $episodes[6], 33, ['pin_day_of_week' => 'WEDNESDAY', 'pin_time_of_day' => '7:05']);

    // Shuffle: weights, a three-item chain (its lead weighted), a two-item chain, a missing item
    $shuffle = $make('Parity Shuffle', 'shuffle', true, 3);
    foreach (array_slice($vod, 16, 16) as $index => $id) {
        $chain = match (true) {
            in_array($index, [3, 4, 5], true) => 9001,
            in_array($index, [10, 11], true) => 9002,
            default => null,
        };
        $add($shuffle, 'App\Models\Channel', $id, $index + 1, ['weight' => $index % 3 + 1, 'chain_id' => $chain]);
    }
    $add($shuffle, 'App\Models\Channel', 999999999, 40);
    foreach (array_slice($episodes, 6, 3) as $index => $id) {
        $add($shuffle, 'App\Models\Episode', $id, 50 + $index, ['weight' => 2]);
    }
    $add($shuffle, 'App\Models\Channel', $vod[32], 60, ['pin_day_of_week' => 'thursday', 'pin_time_of_day' => '18:00']);

    // No loop: the rotation runs out
    $short = $make('Parity Short', 'sequential', false, 1);
    foreach (array_slice($vod, 33, 4) as $index => $id) {
        $add($short, 'App\Models\Channel', $id, $index);
    }

    // Pinned items only
    $pins = $make('Parity Pins', 'sequential', true, 7);
    $add($pins, 'App\Models\Channel', $vod[37], 1, ['pin_day_of_week' => 'monday', 'pin_time_of_day' => '21:00']);
    $add($pins, 'App\Models\Episode', $episodes[9], 2, ['pin_day_of_week' => 'saturday', 'pin_time_of_day' => '08:15']);

    // Pinned items only, in shuffle mode
    $pinsShuffle = $make('Parity Pins Shuffle', 'shuffle', true, 7);
    $add($pinsShuffle, 'App\Models\Channel', $vod[38], 1, ['pin_day_of_week' => 'tuesday', 'pin_time_of_day' => '06:00']);
    $add($pinsShuffle, 'App\Models\Channel', $vod[39], 2, ['pin_day_of_week' => 'friday', 'pin_time_of_day' => '23:30']);

    return;
}

// [network, seconds after the first case's time, fresh schedule]
$cases = [
    'sequential' => ['Parity Sequential', 0, false],
    'sequential-continue' => ['Parity Sequential', 5 * 3600 + 7 * 60, false],
    'sequential-between' => ['Parity Sequential', 9 * 3600, false],
    'sequential-reset' => ['Parity Sequential', 10 * 3600 + 0.25, true],
    // Continued on Tuesday at 19:50, while a programme airs into the 20:00 pin's slot
    'sequential-pin-airing' => ['Parity Sequential', 29 * 3600 + 26 * 60 + 14.321099, false],
    'shuffle' => ['Parity Shuffle', 0, false],
    'shuffle-continue' => ['Parity Shuffle', 27 * 3600, false],
    'shuffle-reset' => ['Parity Shuffle', 48 * 3600, true],
    // The shuffle continued in later weeks (each week shuffles with its own seed)
    'shuffle-week-2' => ['Parity Shuffle', 8 * 86400, false],
    'shuffle-week-3' => ['Parity Shuffle', 15 * 86400 + 3600, false],
    'short' => ['Parity Short', 0, false],
    'short-continue' => ['Parity Short', 40 * 60, false],
    // Continued later, during and after the rotation's last item (#1686)
    'short-later' => ['Parity Short', 3 * 3600, false],
    'short-end' => ['Parity Short', 6 * 3600, false],
    'pins' => ['Parity Pins', 0, false],
    'pins-shuffle' => ['Parity Pins Shuffle', 0, false],
];

if ($mode === 'cases') {
    echo implode(' ', array_keys($cases)), "\n";

    return;
}

[$name, $offset, $reset] = $cases[$argv[2]];
// A Monday afternoon, with microseconds as Carbon::now() has them
$now = Carbon::parse('2026-12-07 14:23:45.678901')->addMicroseconds((int) round($offset * 1_000_000));
Carbon::setTestNow($now);
$subject = $network($name);

// Between programmes: the programme airing now is gone, so the service continues after the
// last one to end
if ($argv[2] === 'sequential-between') {
    $subject->programmes()->where('start_time', '<=', $now)->where('end_time', '>', $now)->delete();
}

$job = new RegenerateNetworkSchedule($subject->id, forceReset: $reset, requested: true);

if ($mode === 'php') {
    $job->handle(app(NetworkScheduleService::class));
} elseif ($mode === 'options') {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $worker->shouldReceive('push')->once()->andReturnUsing(function (string $job, array $data) use ($argv, $now): string {
        $options = $data['options'] + ['now' => $now->format('Y-m-d\TH:i:s.uP')];
        file_put_contents($argv[3], json_encode($options, JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));

        return 'parity';
    });
    app()->instance(RustWorker::class, $worker);
    $job->setJob(Mockery::mock(Job::class));
    $job->handle();
}
