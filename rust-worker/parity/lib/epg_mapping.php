<?php

/**
 * The epg-mapping suite: an EPG map run (MapPlaylistChannelsToEpg's exact and similarity
 * matching) over channels named like real IPTV channels and EPG sources with the names, typos,
 * number decoys, callsigns and alternate names the matcher must tell apart, in PHP or as the
 * options the editor hands the Rust worker.
 *
 * Usage: DB_DATABASE=<copy> php epg_mapping.php setup <playlist_id>
 *        DB_DATABASE=<copy> php epg_mapping.php php <playlist_id> <variant>
 *        DB_DATABASE=<copy> php epg_mapping.php options <playlist_id> <variant> <out.json>
 *        DB_DATABASE=<copy> php epg_mapping.php callback <out.json> <worker_output>
 *        DB_DATABASE=<copy> php epg_mapping.php candidates-php
 *        DB_DATABASE=<copy> php epg_mapping.php candidates-options <out.json>
 *        DB_DATABASE=<copy> php epg_mapping.php candidates-callback <out.json> <worker_output>
 *
 * The candidates modes build the latest map's review candidates (BuildEpgMapCandidatesJob).
 *
 * Variants: default (one EPG, default settings), tuned (quality indicators removed, name
 * matches first, EPG icons, prefix cleanup, looser thresholds), merged (a merged EPG with a
 * preferred region, regex cleanup, trigram matching, overriding existing mappings), selected
 * (hand-picked channels: some of the playlist's, a movie, and a custom playlist's own channels), groups (three of the playlist's groups).
 */

use App\Jobs\BuildEpgMapCandidatesJob;
use App\Jobs\MapEpgToChannels;
use App\Jobs\MapEpgToChannelsBatch;
use App\Jobs\MapEpgToChannelsComplete;
use App\Jobs\MapPlaylistChannelsToEpg;
use App\Jobs\MapPlaylistChannelsToEpgChunk;
use App\Jobs\RustWorker\EpgChannelsMapped;
use App\Jobs\RustWorker\EpgMapCandidatesBuilt;
use App\Models\CustomPlaylist;
use App\Models\Playlist;
use App\Services\RustWorker;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;

require __DIR__.'/bootstrap.php';

Bus::fake();
$mode = $argv[1];

$networks = [
    'CNN', 'ESPN', 'ESPN 2', 'Sky Sports Main Event', 'Sky Sports Premier League', 'BBC One', 'BBC Two', 'ITV 1', 'ITV 2',
    'Discovery Science', 'National Geographic Wild', 'TSN 1', 'TSN 4', 'TSN 5', 'Fox News', 'Fox Sports 1', 'History Channel',
    'Comedy Central', 'Cartoon Network', 'Nickelodeon', 'MTV Hits', 'Animal Planet', 'Food Network', 'HGTV', 'TLC',
    'Investigation Discovery', 'Sportsnet One', 'Sportsnet 360', 'CBC News Network', 'Eurosport 1', 'Eurosport 2', 'Canal+',
    'Télé-Québec', 'Das Erste', 'ZDF', 'RTL', 'La 1', 'Antena 3', 'NHK World', 'Al Jazeera', 'France 24', 'DAZN 1',
    'beIN Sports 1', 'beIN Sports 2', 'Mysteries Channel', 'Sports Mysteries', 'NFL Network', 'NHL Network', 'MLB Network',
    'U&Alibi', 'U&Dave',
];
$prefixes = ['US: ', 'UK| ', '', 'CA - ', 'DE: ', 'FR| '];
$suffixes = [' HD', ' FHD', ' (East)', ' 4K', '', ' +1', ' HEVC HB', ' [Backup]'];
$slug = fn (string $name): string => strtolower(preg_replace('/[^A-Za-z0-9]+/', '', $name));

if ($mode === 'setup') {
    $playlist = Playlist::findOrFail((int) $argv[2]);
    $id = $playlist->id;

    // 1,200 live channels named like a provider's, some with callsigns or EPG-style stream ids
    $ids = DB::table('channels')->where('playlist_id', $id)->where('is_vod', false)->orderBy('id')->pluck('id');
    DB::table('channels')->where('playlist_id', $id)->update(['epg_map_enabled' => false, 'epg_channel_id' => null, 'logo_type' => 'channel']);
    foreach ($ids->take(1200)->values() as $index => $channelId) {
        $network = $networks[$index % count($networks)];
        $title = $prefixes[$index % count($prefixes)].$network.$suffixes[intdiv($index, count($networks)) % count($suffixes)];
        $updates = ['epg_map_enabled' => true, 'title_custom' => $title, 'name_custom' => $index % 9 === 0 ? null : $title];
        if ($index % 41 === 0) {
            $updates['title_custom'] = 'US: CBS '.($index % 50).' (K'.chr(65 + $index % 26).'O'.chr(65 + intdiv($index, 26) % 26).') Stockton HD';
        }
        if ($index % 23 === 0) {
            $updates['stream_id_custom'] = $slug($network).'.us';
        }
        if ($index % 31 === 0) {
            $updates['title_custom'] = '';
            $updates['name_custom'] = '';
        }
        DB::table('channels')->where('id', $channelId)->update($updates);
    }

    // For the selected variant: a custom playlist's own channels (no playlist or source id),
    // matched by stream id, by name and not at all, and a movie sharing a live channel's
    // source id (mapping the live channel must leave the movie alone)
    $custom = CustomPlaylist::withoutEvents(fn () => CustomPlaylist::create(['name' => 'Parity EPG Custom', 'uuid' => '00000000-0000-4000-8000-000000000401', 'user_id' => $playlist->user_id]));
    $now = now();
    foreach ([['cnn.us', 'My CNN'], [null, 'Fox News'], [null, 'Nothing Like It'], ['espn2.us', '']] as $index => [$streamId, $name]) {
        DB::table('channels')->insert([
            'title' => $name, 'name' => $name, 'url' => "http://mine.test/{$index}.ts", 'stream_id' => $streamId,
            'is_custom' => true, 'is_vod' => false, 'enabled' => true, 'epg_map_enabled' => true, 'logo_type' => 'channel',
            'user_id' => $playlist->user_id, 'custom_playlist_id' => $custom->id, 'created_at' => $now, 'updated_at' => $now,
        ]);
    }
    $live = DB::table('channels')->whereIn('id', $ids->take(1200))->where('title_custom', 'like', '%Fox News%')->orderBy('id')->first();
    DB::table('channels')->insert([
        'title' => 'Fox News Movie', 'name' => 'Fox News Movie', 'url' => 'http://mine.test/movie.mkv', 'source_id' => $live->source_id,
        'is_vod' => true, 'enabled' => true, 'epg_map_enabled' => true, 'logo_type' => 'channel',
        'user_id' => $playlist->user_id, 'playlist_id' => $id, 'created_at' => $now, 'updated_at' => $now,
    ]);

    // Two EPG sources and a merged EPG over them (the second source first)
    $epgIds = [];
    foreach (['Parity EPG A', 'Parity EPG B', 'Parity Merged EPG'] as $number => $name) {
        $epgIds[] = DB::table('epgs')->insertGetId([
            'name' => $name,
            'user_id' => $playlist->user_id,
            'uuid' => sprintf('00000000-0000-4000-8000-%012d', 100 + $number),
            'is_merged' => $number === 2,
            'preferred_local' => $number === 2 ? 'uk' : null,
        ]);
    }
    DB::table('merged_epg_epg')->insert([
        ['merged_epg_id' => $epgIds[2], 'epg_id' => $epgIds[1], 'sort_order' => 0],
        ['merged_epg_id' => $epgIds[2], 'epg_id' => $epgIds[0], 'sort_order' => 1],
    ]);

    $rows = [];
    $row = fn (int $epgId, ?string $channelId, string $name, ?string $displayName, ?array $additional = null): array => [
        'epg_id' => $epgId,
        'user_id' => $playlist->user_id,
        'channel_id' => $channelId,
        'name' => $name,
        'display_name' => $displayName,
        'additional_display_names' => $additional === null ? null : json_encode($additional),
    ];
    foreach ([$epgIds[0], $epgIds[1]] as $source => $epgId) {
        foreach ($networks as $index => $network) {
            $region = $index % 3 === 0 ? 'uk' : 'us';
            // The channel itself, its typo, a number decoy and a regional copy
            $rows[] = $row($epgId, $slug($network).'.'.$region, $network, $index % 4 === 0 ? $network.' HD' : null, $index % 5 === 0 ? [strtoupper($network), $network.' Channel'] : null);
            if ($index % 2 === $source) {
                // A typo ("Discovary Scianca")
                $rows[] = $row($epgId, $slug($network).'.ca', str_replace('e', 'a', $network), null);
            }
            if (preg_match('/\d+$/', $network)) {
                $rows[] = $row($epgId, $slug($network).'x.'.$region, preg_replace('/\d+$/', (string) ((int) substr($network, -1) + 1), $network), null);
            }
            if ($index % 6 === 0) {
                $rows[] = $row($epgId, $slug($network).'.uk', $network.' UK', $network, ['0', '']);
            }
        }
        // Callsign stations
        for ($letter = 0; $letter < 26; $letter++) {
            $rows[] = $row($epgId, 'K'.chr(65 + $letter).'O'.chr(65 + $letter % 3).'-DT', 'K'.chr(65 + $letter).'O'.chr(65 + $letter % 3), 'CBS Stockton');
        }
        // Noise that shares words with everything
        for ($i = 1; $i <= 400; $i++) {
            $rows[] = $row($epgId, "noise{$i}.us", "Sports News Channel {$i}", $i % 2 ? "Network {$i}" : null);
        }
    }
    foreach ($rows as $index => &$values) {
        $values['source_id'] = md5("parity-map-{$index}");
    }
    unset($values);
    foreach (array_chunk($rows, 500) as $chunk) {
        DB::table('epg_channels')->insert($chunk);
    }
    // Some channels mapped already (only the merged variant overrides them)
    DB::statement("update channels set epg_channel_id = (select min(id) from epg_channels) where id in (select id from channels where playlist_id = {$id} and epg_map_enabled order by id limit 30)");

    return;
}

/** @return list<int> 40 of the playlist's mapped channels, the movie, and the custom playlist's own channels */
$selected = function (): array {
    $movie = DB::table('channels')->where('name', 'Fox News Movie')->first();
    $live = DB::table('channels')->where('playlist_id', $movie->playlist_id)->where('is_vod', false)->where('epg_map_enabled', true)->orderBy('id')->limit(40)->pluck('id');
    $custom = DB::table('channels')->whereNotNull('custom_playlist_id')->whereNull('playlist_id')->orderBy('id')->pluck('id');

    return $live->push($movie->id)->merge($custom)->map(fn ($id): int => (int) $id)->sort()->values()->all();
};

/** @return list<int> three of the groups holding mappable channels */
$groups = fn (): array => DB::table('channels')->whereNotNull('playlist_id')->where('is_vod', false)->where('epg_map_enabled', true)
    ->distinct()->orderBy('group_id')->limit(3)->pluck('group_id')->map(fn ($id): int => (int) $id)->all();

/** @return array{epg: int, settings: array<string, mixed>, force: bool, channels?: list<int>, groups?: list<int>} */
$variant = function (string $name) use ($selected, $groups): array {
    $epgs = DB::table('epgs')->orderBy('id')->pluck('id', 'name');

    return match ($name) {
        'default' => ['epg' => $epgs['Parity EPG A'], 'settings' => [], 'force' => false],
        'tuned' => ['epg' => $epgs['Parity EPG A'], 'force' => false, 'settings' => [
            'remove_quality_indicators' => true,
            'quality_indicators' => ['HD', 'FHD', '4K'],
            'prioritize_name_match' => true,
            'set_epg_icon' => true,
            'exclude_prefixes' => ['US: ', 'UK| '],
            'similarity_threshold' => 60,
            'fuzzy_max_distance' => '30',
            'exact_match_distance' => 10,
        ]],
        'merged' => ['epg' => $epgs['Parity Merged EPG'], 'force' => true, 'settings' => [
            'use_regex' => true,
            'exclude_prefixes' => ['^[A-Z]{2}\s*[:|-]\s*'],
            'trigram_matching_enabled' => true,
            'skip_missing' => false,
        ]],
        'selected' => ['epg' => $epgs['Parity EPG A'], 'force' => true, 'settings' => [], 'channels' => $selected()],
        'groups' => ['epg' => $epgs['Parity EPG A'], 'force' => false, 'settings' => [], 'groups' => $groups()],
    };
};

$job = function (int $playlistId, string $name) use ($variant): MapPlaylistChannelsToEpg {
    $config = $variant($name);

    return new MapPlaylistChannelsToEpg(epg: $config['epg'], playlist: $playlistId, channels: $config['channels'] ?? null, groups: $config['groups'] ?? null, force: $config['force'], settings: $config['settings']);
};

if ($mode === 'php') {
    $job((int) $argv[2], $argv[3])->handle();
    // The chain it queued, run in order: the chunks, the gather job (which queues the updates
    // ahead of the completion), then the completion
    $first = collect(Bus::dispatched(MapPlaylistChannelsToEpgChunk::class))->first()
        ?? collect(Bus::dispatched(MapEpgToChannelsBatch::class))->first();
    $chain = $first ? [$first, ...array_map('unserialize', $first->chained)] : [];
    foreach ($chain as $queued) {
        if ($queued instanceof MapEpgToChannelsComplete) {
            foreach (Bus::dispatched(MapEpgToChannels::class) as $update) {
                $update->handle();
            }
        }
        $queued->handle();
    }
    echo '  PHP chain=', count($chain), ' mapped=', DB::table('epg_maps')->orderByDesc('id')->value('mapped_count'), "\n";
} elseif ($mode === 'options') {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $worker->shouldReceive('push')->once()->andReturnUsing(function (string $job, array $data) use ($argv): string {
        file_put_contents($argv[4], json_encode($data, JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));
        file_put_contents($argv[4].'.options', json_encode($data['options'], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));

        return 'parity';
    });
    app()->instance(RustWorker::class, $worker);
    $mapping = $job((int) $argv[2], $argv[3]);
    $mapping->setJob(Mockery::mock(Job::class));
    $mapping->handle();
} elseif ($mode === 'callback') {
    $data = json_decode(file_get_contents($argv[2]), true);
    $output = file_get_contents($argv[3]);
    $result = json_decode(substr($output, strrpos($output, '{"')), true);
    $queueJob = Mockery::mock(Job::class);
    $queueJob->shouldReceive('delete');
    (new EpgChannelsMapped)->handle($queueJob, ['result' => $result, 'context' => $data['context']]);
    collect(Bus::dispatched(MapEpgToChannelsComplete::class))->first()->handle();
    echo "  Rust mapped={$result['mapped']}\n";
} elseif ($mode === 'candidates-php') {
    (new BuildEpgMapCandidatesJob((int) DB::table('epg_maps')->max('id')))->handle();
    echo '  PHP candidates=', DB::table('epg_map_candidates')->count(), "\n";
} elseif ($mode === 'candidates-options') {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $worker->shouldReceive('push')->once()->andReturnUsing(function (string $job, array $data) use ($argv): string {
        file_put_contents($argv[2], json_encode($data, JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));
        file_put_contents($argv[2].'.options', json_encode($data['options'], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));

        return 'parity';
    });
    app()->instance(RustWorker::class, $worker);
    $build = new BuildEpgMapCandidatesJob((int) DB::table('epg_maps')->max('id'));
    $build->setJob(Mockery::mock(Job::class));
    $build->handle();
} elseif ($mode === 'candidates-callback') {
    $data = json_decode(file_get_contents($argv[2]), true);
    $output = file_get_contents($argv[3]);
    $result = json_decode(substr($output, strrpos($output, '{"')), true);
    $queueJob = Mockery::mock(Job::class);
    $queueJob->shouldReceive('delete');
    (new EpgMapCandidatesBuilt)->handle($queueJob, ['result' => $result, 'context' => $data['context']]);
    echo "  Rust candidates={$result['reviewed']}\n";
}
