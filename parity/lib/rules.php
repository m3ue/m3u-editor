<?php

/**
 * The rules suite: a playlist's saved rules, one kind after another on the same rows (each case
 * reads what the cases before it wrote): RunPlaylistFindReplaceRules, RunPlaylistSortAlpha and
 * RunPlaylistChannelEnableDisableRules in PHP, or the rules the editor hands the Rust worker.
 *
 * Usage: DB_DATABASE=<copy> php rules.php setup <playlist_id>
 *        DB_DATABASE=<copy> php rules.php cases
 *        DB_DATABASE=<copy> php rules.php php <playlist_id> <case>
 *        DB_DATABASE=<copy> php rules.php options <playlist_id> <case> <rules.json>
 *
 * The setup seeds what the rules read: VOD release dates and ratings in every form the sorts
 * accept (info, movie_data, the rating column, blanks, decimals, none), series release dates,
 * ratings and activity, custom titles, disabled channels and a custom channel.
 */

use App\Jobs\RunPlaylistChannelEnableDisableRules;
use App\Jobs\RunPlaylistFindReplaceRules;
use App\Jobs\RunPlaylistSortAlpha;
use App\Models\Playlist;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;

require __DIR__.'/bootstrap.php';

Bus::fake();
$mode = $argv[1];

$cases = [
    // Saved Find & Replace rules: every target, a literal "0", a blanked value, a disabled
    // rule and an empty Find (an invalid regex aborts PHP's run; the find-replace suite covers it)
    'find-replace' => ['find_replace_rules', [
        ['enabled' => true, 'target' => 'channels', 'column' => 'title', 'use_regex' => true, 'find_replace' => '^(CA|AU) \\| ', 'replace_with' => '$1: '],
        ['enabled' => true, 'target' => 'channels', 'column' => 'name', 'use_regex' => false, 'find_replace' => '0', 'replace_with' => 'O'],
        ['enabled' => true, 'target' => 'vod_channels', 'column' => 'title', 'use_regex' => true, 'find_replace' => '\\s*\\(\\d{4}\\)$', 'replace_with' => ''],
        ['enabled' => true, 'target' => 'series', 'column' => 'name', 'use_regex' => false, 'find_replace' => 'Series', 'replace_with' => 'Show'],
        ['enabled' => true, 'target' => 'groups', 'column' => 'name', 'use_regex' => true, 'find_replace' => ' \\d+$', 'replace_with' => ''],
        ['enabled' => true, 'target' => 'vod_groups', 'column' => 'name', 'use_regex' => true, 'find_replace' => '.*', 'replace_with' => ''],
        ['enabled' => true, 'target' => 'categories', 'column' => 'name', 'use_regex' => false, 'find_replace' => 'Comedy', 'replace_with' => 'Laughs'],
        ['enabled' => false, 'target' => 'channels', 'column' => 'title', 'use_regex' => false, 'find_replace' => 'Channel', 'replace_with' => 'Disabled'],
        ['enabled' => true, 'target' => 'channels', 'column' => 'title', 'use_regex' => false, 'find_replace' => '', 'replace_with' => 'Empty'],
    ]],
    // Sort rules: every target and column, all groups and a selection, both directions
    'sort-alpha' => ['sort_alpha_config', [
        ['enabled' => true, 'target' => 'live_groups', 'column' => 'title', 'sort' => 'DESC', 'group' => ['all']],
        ['enabled' => true, 'target' => 'live_groups', 'column' => 'name', 'sort' => 'ASC', 'group' => ['FR | Kids 04', 'DE | Music 05']],
        ['enabled' => true, 'target' => 'vod_groups', 'column' => 'release_date', 'sort' => 'DESC', 'group' => ['all']],
        ['enabled' => true, 'target' => 'vod_groups', 'column' => 'rating', 'sort' => 'ASC', 'group' => '__first_vod_group__'],
        ['enabled' => true, 'target' => 'vod_groups', 'column' => 'title', 'sort' => 'ASC', 'group' => '__second_vod_group__'],
        ['enabled' => true, 'target' => 'series_categories', 'column' => 'rating', 'sort' => 'DESC', 'group' => ['all']],
        ['enabled' => true, 'target' => 'series_categories', 'column' => 'release_date', 'sort' => 'ASC', 'group' => ['Series Drama 02']],
        ['enabled' => true, 'target' => 'series_categories', 'column' => 'recent_activity', 'sort' => 'DESC', 'group' => ['Series Horror 03']],
        ['enabled' => false, 'target' => 'live_groups', 'column' => 'title', 'sort' => 'ASC', 'group' => ['all']],
    ]],
    // Channel enable/disable rules in order (the last match wins), on titles (custom ones
    // first) and names, live and VOD, with a disabled rule and an invalid regex
    'enable-rules' => ['channel_enable_rules', [
        ['enabled' => true, 'name' => 'No event', 'pattern' => 'Channel \\d*1$', 'column' => 'title', 'target' => 'channels', 'action' => 'disable'],
        ['enabled' => true, 'name' => 'Keep 81', 'pattern' => '81$', 'column' => 'title', 'target' => 'channels', 'action' => 'enable'],
        ['enabled' => true, 'name' => 'Names', 'pattern' => '^JP ', 'column' => 'name', 'target' => 'channels', 'action' => 'disable'],
        ['enabled' => true, 'name' => 'Custom titles', 'pattern' => 'Renamed', 'column' => 'title', 'target' => 'channels', 'action' => 'enable'],
        ['enabled' => true, 'name' => 'Movies', 'pattern' => '7$', 'column' => 'title', 'target' => 'vod_channels', 'action' => 'disable'],
        ['enabled' => false, 'name' => 'Off', 'pattern' => '.', 'column' => 'title', 'target' => 'channels', 'action' => 'disable'],
        ['enabled' => true, 'name' => 'Broken', 'pattern' => '[', 'column' => 'title', 'target' => 'channels', 'action' => 'disable'],
    ]],
];

if ($mode === 'cases') {
    echo implode(' ', array_keys($cases)), "\n";

    return;
}

$playlist = Playlist::findOrFail((int) $argv[2]);
$id = $playlist->id;

if ($mode === 'setup') {
    $vod = DB::table('channels')->where('playlist_id', $id)->where('is_vod', true)->orderBy('id')->pluck('id')->all();
    foreach ($vod as $index => $channelId) {
        $year = 1990 + ($index * 7) % 35;
        $date = sprintf('%d-%02d-%02d', $year, $index % 12 + 1, $index % 28 + 1);
        $info = match ($index % 6) {
            0 => ['release_date' => $date, 'rating' => (string) (($index * 13) % 100 / 10)],
            1 => ['releasedate' => $date, 'rating' => ''],
            2 => ['release_date' => '', 'rating' => (string) (($index * 7) % 100 / 10 + 0.05)],
            3 => [],
            default => ['rating' => null],
        };
        $movieData = $index % 6 === 4 ? ['release_date' => $date] : ($index % 6 === 5 ? ['releasedate' => ''] : null);
        DB::table('channels')->where('id', $channelId)->update([
            'info' => json_encode($info),
            'movie_data' => $movieData === null ? null : json_encode($movieData),
            'rating' => $index % 5 === 0 ? null : (string) (($index * 3) % 10),
            'title' => $index % 9 === 0 ? DB::raw("title || ' (".(2000 + $index % 20).")'") : DB::raw('title'),
        ]);
    }

    $series = DB::table('series')->where('playlist_id', $id)->orderBy('id')->pluck('id')->all();
    foreach ($series as $index => $seriesId) {
        DB::table('series')->where('id', $seriesId)->update([
            'rating' => match ($index % 4) {
                0 => null,
                1 => '',
                default => (string) (($index * 11) % 100 / 10 + 0.25),
            },
            'release_date' => $index % 5 === 0 ? null : sprintf('%d-%02d-01', 1995 + $index % 30, $index % 12 + 1),
            'last_modified' => $index % 3 === 0 ? null : sprintf('2026-%02d-%02d 10:00:00', $index % 12 + 1, $index % 28 + 1),
        ]);
    }

    // Episodes for recent activity: each form of an episode's date, blanks, one after today
    // (ignored) and one far in the future, so the goldens don't depend on the run's date
    foreach (array_slice($series, 0, 120) as $index => $seriesId) {
        if ($index % 3 === 2) {
            continue;
        }
        $seasonId = DB::table('seasons')->insertGetId(['name' => 'Season 1', 'import_batch_no' => 'parity', 'user_id' => $playlist->user_id, 'playlist_id' => $id, 'series_id' => $seriesId, 'season_number' => 1]);
        foreach ([1, 2] as $number) {
            $date = sprintf('20%02d-%02d-%02d', ($index * 7 + $number) % 25, $index % 12 + 1, $number * 9);
            [$info, $airDate] = match (($index + $number) % 6) {
                0 => [['release_date' => $date], null],
                1 => [['releasedate' => $date.' 20:00:00'], null],
                2 => [['release_date' => ''], $date],
                3 => [['release_date' => '2099-01-01'], null],
                4 => [[], null],
                default => [['release_date' => '', 'releasedate' => ''], null],
            };
            DB::table('episodes')->insert([
                'title' => "Episode {$number}", 'import_batch_no' => 'parity', 'user_id' => $playlist->user_id, 'playlist_id' => $id,
                'series_id' => $seriesId, 'season_id' => $seasonId, 'season' => 1, 'episode_num' => $number, 'enabled' => true,
                'info' => json_encode($info), 'aio_air_date' => $airDate,
            ]);
        }
    }

    $live = DB::table('channels')->where('playlist_id', $id)->where('is_vod', false)->orderBy('id')->pluck('id')->all();
    foreach ($live as $index => $channelId) {
        DB::table('channels')->where('id', $channelId)->update([
            'title_custom' => $index % 50 === 0 ? "Renamed {$index}" : null,
            'enabled' => $index % 4 !== 0,
        ]);
    }
    $group = DB::table('groups')->where('playlist_id', $id)->where('type', 'live')->orderBy('id')->value('id');
    DB::table('channels')->insert([
        'title' => 'Custom Channel 1', 'name' => 'Custom Channel 1', 'url' => 'http://example.test/custom.ts', 'is_custom' => true,
        'enabled' => true, 'is_vod' => false, 'playlist_id' => $id, 'user_id' => $playlist->user_id, 'group_id' => $group, 'group' => 'custom',
        'created_at' => now(), 'updated_at' => now(),
    ]);

    return;
}

[$column, $rules] = $cases[$argv[3]];
// The VOD group selections name the playlist's first two VOD groups
$vodGroups = DB::table('groups')->where('playlist_id', $id)->where('type', 'vod')->orderBy('id')->limit(2)->pluck('name_internal')->all();
$rules = array_map(fn (array $rule): array => match ($rule['group'] ?? null) {
    '__first_vod_group__' => [...$rule, 'group' => [$vodGroups[0]]],
    '__second_vod_group__' => [...$rule, 'group' => [$vodGroups[1]]],
    default => $rule,
}, $rules);
$playlist->forceFill([$column => $rules])->saveQuietly();

if ($mode === 'php') {
    $job = match ($argv[3]) {
        'find-replace' => new RunPlaylistFindReplaceRules($playlist),
        'sort-alpha' => new RunPlaylistSortAlpha($playlist),
        'enable-rules' => new RunPlaylistChannelEnableDisableRules($playlist),
    };
    $job->handle();
} elseif ($mode === 'options') {
    file_put_contents($argv[4], json_encode(array_values($playlist->fresh()->{$column}), JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));
}
