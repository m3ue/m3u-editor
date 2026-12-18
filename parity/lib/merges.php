<?php

/**
 * The merges suite: MergeChannels and MergeEpisodes over three playlists seeded to overlap
 * (shared stream ids, exact duplicate URLs, catch-up, resolutions and codecs, scrubber results,
 * disabled channels and groups, channels without a stream id for the name and alias fallback,
 * regex candidates, VOD titles by stream id and TMDB id; series by TMDB and TVDB id with
 * episodes paired by TMDB id or season and number, an AIOStreams series), case after case on the
 * same database, in PHP or as the options the editor hands the Rust worker.
 *
 * Usage: DB_DATABASE=<copy> php merges.php setup
 *        DB_DATABASE=<copy> php merges.php cases
 *        DB_DATABASE=<copy> php merges.php php <case>
 *        DB_DATABASE=<copy> php merges.php options <case> <out.json>   (prints the worker command)
 */

use App\Jobs\MergeChannels;
use App\Jobs\MergeEpisodes;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\User;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;

require __DIR__.'/bootstrap.php';

Bus::fake();
$mode = $argv[1];
$playlistId = fn (string $name): int => (int) Playlist::where('name', $name)->value('id');

if ($mode === 'setup') {
    $user = (int) DB::table('users')->orderBy('id')->value('id');
    $playlists = [];
    foreach (['Main', 'Backup', 'Spare'] as $name) {
        $playlists[$name] = Playlist::withoutEvents(fn () => Playlist::factory()->create(['name' => "Parity Merge {$name}", 'user_id' => $user]))->id;
    }
    $group = function (int $playlist, string $name, string $type = 'live', bool $enabled = true) use ($user): int {
        return DB::table('groups')->insertGetId(['name' => $name, 'name_internal' => $name, 'user_id' => $user, 'playlist_id' => $playlist, 'type' => $type, 'enabled' => $enabled, 'import_batch_no' => 'parity', 'created_at' => now(), 'updated_at' => now()]);
    };
    $stats = fn (string $codec, int $width, int $height): string => json_encode([['stream' => ['codec_type' => 'video', 'codec_name' => $codec, 'width' => $width, 'height' => $height]]]);
    $channel = function (int $playlist, int $groupId, array $attributes) use ($user): int {
        return DB::table('channels')->insertGetId([
            'user_id' => $user, 'playlist_id' => $playlist, 'group_id' => $groupId, 'group' => DB::table('groups')->where('id', $groupId)->value('name'),
            'enabled' => true, 'is_vod' => false, 'can_merge' => true, 'probe_enabled' => true, 'created_at' => now(), 'updated_at' => now(),
            ...$attributes,
        ]);
    };

    // Live: stream ids s1..s40 spread over the three playlists, with the properties masters are picked by
    $news = [];
    foreach ($playlists as $name => $id) {
        $news[$name] = $group($id, 'News');
        $sports[$name] = $group($id, 'Sports', 'live', $name !== 'Backup');
    }
    foreach (range(1, 40) as $i) {
        $in = ['Main' => $i <= 30, 'Backup' => $i >= 5, 'Spare' => $i >= 10 && $i <= 35 && $i % 2 === 0];
        foreach ($in as $name => $present) {
            if (! $present) {
                continue;
            }
            $id = $playlists[$name];
            $channel($id, $i % 5 === 0 ? $sports[$name] : $news[$name], [
                'title' => "Channel {$i}".($name === 'Backup' && $i % 4 === 0 ? ' HD' : ''),
                'name' => "Channel {$i}",
                'stream_id' => "s{$i}",
                'url' => $name !== 'Main' && $i % 7 === 0 ? "http://parity.test/live/main/{$i}.ts" : "http://parity.test/live/".strtolower($name)."/{$i}.ts",
                'catchup' => $name === 'Spare' && $i % 4 === 0 ? 'default' : null,
                'stream_stats' => match ($name) {
                    'Main' => $stats('h264', 1280, 720),
                    'Backup' => $i % 3 === 0 ? $stats('h264', 1920, 1080) : $stats('h264', 854, 480),
                    default => $i % 5 === 0 ? $stats('hevc', 3840, 2160) : $stats('h264', 1280, 720),
                },
                'last_scrubber_live' => match (true) {
                    $name === 'Backup' && $i % 6 === 0, $name === 'Main' && $i % 8 === 0 => false,
                    $name === 'Backup' && $i % 6 === 1 => true,
                    default => null,
                },
                'enabled' => ! ($name === 'Main' && $i % 9 === 0),
                'sort' => ($i * 7) % 13,
            ]);
        }
    }

    // No stream id: matched by normalized name or alias rules (an ambiguous alias, a "0" name,
    // quality labels kept)
    foreach ([['Main', 'BBC One HD'], ['Backup', 'bbc one hd'], ['Main', 'Sky Sports 1'], ['Backup', 'Sky Sports One'], ['Main', '0'], ['Spare', '0'], ['Main', 'ITV'], ['Backup', 'ITV HD'], ['Spare', 'Channel Four'], ['Backup', 'Channel 4']] as $index => [$name, $title]) {
        $channel($playlists[$name], $news[$name], ['title' => $title, 'name' => $title, 'stream_id' => '', 'url' => "http://parity.test/nostream/{$index}.ts", 'stream_stats' => $stats('h264', 1280, 720), 'sort' => $index]);
    }

    // Regex candidates: the main playlist's "Sports Extra" channels and backups named like them
    $extras = $group($playlists['Main'], 'Extras');
    foreach ([['Main', 'Sports Extra 1', 'x1'], ['Main', 'Sports Extra 2', 'x2'], ['Backup', 'Sports Extra Backup', 'x3'], ['Spare', 'sports extra spare', 'x4']] as [$name, $title, $streamId]) {
        $channel($playlists[$name], $name === 'Main' ? $extras : $news[$name], ['title' => $title, 'name' => $title, 'stream_id' => $streamId, 'url' => "http://parity.test/extra/{$streamId}.ts", 'stream_stats' => $stats('h264', 1280, 720), 'new' => $streamId !== 'x4']);
    }

    // VOD: by stream id, and by TMDB id (backup stream ids differ)
    foreach ($playlists as $name => $id) {
        $movies = $group($id, 'Movies', 'vod');
        foreach (range(1, $name === 'Spare' ? 6 : 12) as $i) {
            $channel($id, $movies, [
                'title' => "Movie {$i}", 'name' => "Movie {$i}", 'is_vod' => true,
                'stream_id' => $name === 'Backup' && $i > 4 ? "m{$i}b" : "m{$i}",
                'tmdb_id' => $i <= 9 ? 50000 + $i : null,
                'url' => 'http://parity.test/movie/'.strtolower($name)."/{$i}.mkv",
                'stream_stats' => $stats('h264', 1920, 1080), 'sort' => $i,
            ]);
        }
    }

    // An existing link from another playlist's merge: a Backup master with a Main failover
    $backupMaster = DB::table('channels')->where('playlist_id', $playlists['Backup'])->where('stream_id', 's38')->value('id');
    $mainChannel = DB::table('channels')->where('playlist_id', $playlists['Main'])->where('stream_id', 's12')->value('id');
    DB::table('channel_failovers')->insert(['user_id' => $user, 'channel_id' => $backupMaster, 'channel_failover_id' => $mainChannel, 'sort' => 1]);

    // Series and episodes
    $integration = MediaServerIntegration::withoutEvents(fn () => MediaServerIntegration::create(['name' => 'Parity AIO', 'type' => 'aiostreams', 'user_id' => $user, 'enabled' => true, 'host' => '127.0.0.1', 'port' => 9, 'ssl' => false, 'api_key' => 'parity']))->id;
    $series = function (string $name, string $title, array $attributes, array $episodes) use ($playlists, $user): void {
        $playlist = $playlists[$name];
        $category = DB::table('categories')->where('playlist_id', $playlist)->value('id')
            ?? DB::table('categories')->insertGetId(['name' => 'Shows', 'name_internal' => 'Shows', 'user_id' => $user, 'playlist_id' => $playlist, 'created_at' => now(), 'updated_at' => now()]);
        $seriesId = DB::table('series')->insertGetId([
            'name' => $title, 'user_id' => $user, 'playlist_id' => $playlist, 'category_id' => $category, 'enabled' => true,
            'import_batch_no' => 'parity', 'created_at' => now(), 'updated_at' => now(), ...$attributes,
        ]);
        $seasons = [];
        foreach ($episodes as [$season, $number, $tmdb]) {
            $seasons[$season] ??= DB::table('seasons')->insertGetId(['name' => "Season {$season}", 'season_number' => $season, 'import_batch_no' => 'parity', 'user_id' => $user, 'playlist_id' => $playlist, 'series_id' => $seriesId]);
            DB::table('episodes')->insert([
                'title' => "{$title} S{$season}E{$number}", 'import_batch_no' => 'parity', 'user_id' => $user, 'playlist_id' => $playlist,
                'series_id' => $seriesId, 'season_id' => $seasons[$season], 'season' => $season, 'episode_num' => $number, 'tmdb_id' => $tmdb, 'enabled' => true,
            ]);
        }
    };
    // By TMDB id: episode TMDB ids on two sides, the third side by season and number
    $series('Main', 'Alpha', ['tmdb_id' => 9001], [[1, 1, 800001], [1, 2, 800002], [1, 3, 800003], [2, 1, 800004]]);
    $series('Backup', 'Alpha', ['tmdb_id' => 9001, 'enabled' => false], [[1, 1, 800001], [1, 3, 800002], [1, 4, 800003], [2, 1, null]]);
    $series('Spare', 'Alpha', ['tmdb_id' => 9001], [[1, 1, null], [1, 2, null], [2, 1, null]]);
    // By TVDB id when there's no TMDB id
    $series('Main', 'Bravo', ['tvdb_id' => '7001'], [[1, 1, null], [1, 2, null]]);
    $series('Backup', 'Bravo', ['tvdb_id' => '7001'], [[1, 1, null], [1, 2, null], [1, 3, null]]);
    // A wrong TMDB id on the backup, matched by its episodes' TMDB ids
    $series('Main', 'Charlie', ['tmdb_id' => 9002], [[1, 1, 810001], [1, 2, 810002]]);
    $series('Backup', 'Charlie (wrong)', ['tmdb_id' => 9999], [[1, 1, 810001], [1, 2, 810002]]);
    // A series TMDB id alone with no shared episodes, and an AIOStreams series
    $series('Spare', 'Delta', ['tmdb_id' => 9003], [[1, 1, 820001]]);
    $series('Backup', 'Delta AIO', ['tmdb_id' => 9001, 'aio_integration_id' => $integration], [[1, 1, 800001]]);

    return;
}

// [kind, main playlist, other playlists, settings]
$cases = [
    'live-basic' => ['channels', 'Main', ['Backup', 'Spare'], []],
    'live-again' => ['channels', 'Main', ['Backup', 'Spare'], []],
    'live-deactivate-catchup' => ['channels', 'Main', ['Backup', 'Spare'], ['deactivateFailoverChannels' => true, 'preferCatchupAsPrimary' => true, 'forceCompleteRemerge' => true]],
    'live-weighted' => ['channels', 'Main', ['Spare', 'Backup'], ['checkResolution' => true, 'forceCompleteRemerge' => true, 'weightedConfig' => [
        'priority_attributes' => ['resolution', 'codec', 'playlist_priority', 'keyword_match', 'catchup_support'],
        'prefer_codec' => 'hevc', 'priority_keywords' => ['HD'], 'exclude_disabled_groups' => true,
    ]]],
    'live-scrubber' => ['channels', 'Main', ['Backup', 'Spare'], ['scrubberAwareMasterSelection' => true, 'forceCompleteRemerge' => true]],
    'live-fallback' => ['channels', 'Main', ['Backup', 'Spare'], ['fallbackMergeConfig' => [
        'enabled' => true, 'mode' => 'normalized_name_and_alias_rules',
        'alias_rules' => [['label' => 'Sky Sports 1', 'aliases' => ['Sky Sports One']], ['label' => 'Four', 'aliases' => "Channel Four\nChannel 4"], ['label' => 'Ambiguous', 'aliases' => ['ITV']], ['label' => 'Other', 'aliases' => ['ITV']]],
    ]]],
    'live-regex-new-only' => ['channels', 'Main', ['Backup', 'Spare'], ['newChannelsOnly' => true, 'regexPatterns' => ['/^Sports Extra/', '/(unclosed/']]],
    'live-regex' => ['channels', 'Main', ['Backup', 'Spare'], ['regexPatterns' => ['/^sports extra/i', '/Channel 3\d$/']]],
    'live-group' => ['channels', 'Main', ['Backup'], ['forceCompleteRemerge' => true, 'groupId' => 'News']],
    'live-other-primary' => ['channels', 'Backup', ['Main', 'Spare'], ['forceCompleteRemerge' => true]],
    'vod-stream-id' => ['channels', 'Main', ['Backup', 'Spare'], ['contentType' => 'vod']],
    'vod-tmdb' => ['channels', 'Main', ['Backup', 'Spare'], ['contentType' => 'vod', 'mergeKey' => 'tmdb_id', 'forceCompleteRemerge' => true]],
    'series-basic' => ['episodes', 'Main', ['Backup', 'Spare'], []],
    'series-again' => ['episodes', 'Main', ['Backup', 'Spare'], []],
    'series-deactivate' => ['episodes', 'Main', ['Backup', 'Spare'], ['deactivateFailoverEpisodes' => true]],
    'series-other-primary' => ['episodes', 'Spare', ['Backup', 'Main'], ['forceCompleteRemerge' => true]],
];

if ($mode === 'cases') {
    echo implode(' ', array_keys($cases)), "\n";

    return;
}

[$kind, $main, $others, $settings] = $cases[$argv[2]];
$user = User::findOrFail((int) DB::table('users')->orderBy('id')->value('id'));
$playlists = collect($others)->map(fn (string $name): array => ['playlist_failover_id' => $playlistId("Parity Merge {$name}")]);
if (isset($settings['groupId'])) {
    $settings['groupId'] = (int) DB::table('groups')->where('playlist_id', $playlistId("Parity Merge {$main}"))->where('name', $settings['groupId'])->value('id');
}
$job = $kind === 'channels'
    ? new MergeChannels($user, $playlists, $playlistId("Parity Merge {$main}"), ...$settings)
    : new MergeEpisodes($user, $playlists, $playlistId("Parity Merge {$main}"), ...$settings);

if ($mode === 'php') {
    $job->handle();
} elseif ($mode === 'options') {
    file_put_contents($argv[3], json_encode($job->rustOptions(), JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));
    echo $kind === 'channels' ? 'playlist:merge' : 'playlist:series-merge', "\n";
}
