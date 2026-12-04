<?php

/**
 * The http suite's fixtures: the playlists its requests read, on the imported database copy.
 *
 * The imported Xtream playlist (`parity-standard`) gets channel variety (custom titles and
 * logos, EPG icons, catch-up, numbers, VLC and Kodi options, merged groups, a custom channel
 * resolved through its failover, linked catch-up channels, episodes), then small copies of it
 * take every playlist setting the outputs read, alongside a custom playlist, a merged playlist,
 * aliases of each kind, Playlist Auths and networks. Every uuid is fixed
 * (00000000-0000-4000-9000-0000000000NN, numbered as in http_requests.tsv), so the requests
 * can name them.
 *
 * Usage: DB_DATABASE=<copy> php http.php setup
 *        DB_DATABASE=<copy> php http.php sql <uuid>          (the channel query the M3U runs)
 *        DB_DATABASE=<copy> php http.php series-sql <uuid>   (its series pages' queries)
 */

use App\Http\Controllers\PlaylistGenerateController;
use App\Models\Playlist;
use App\Services\PlaylistService;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;

require __DIR__.'/bootstrap.php';

Bus::fake();
$mode = $argv[1];

if ($mode === 'sql') {
    $playlist = app(PlaylistService::class)->resolvePlaylistByUuid($argv[2]);
    $query = PlaylistGenerateController::getChannelQuery($playlist);
    echo $query->toSql(), "\n", json_encode($query->getBindings()), "\n";

    return;
}

if ($mode === 'series-sql') {
    // The queries the M3U series section runs (pages, episodes, categories, tags)
    $playlist = app(PlaylistService::class)->resolvePlaylistByUuid($argv[2]);
    DB::enableQueryLog();
    $type = $playlist instanceof App\Models\CustomPlaylist ? $playlist->uuid.'-category' : null;
    $query = $playlist->series()->where('series.enabled', true)->with(array_filter([
        'category.parent', $type !== null ? 'tags' : null, 'episodes' => fn ($q) => $q->where('episodes.enabled', true),
    ]));
    $count = 0;
    foreach (PlaylistGenerateController::seriesKeysetLazy($query, 50) as $series) {
        $count++;
    }
    foreach (array_filter(DB::getQueryLog(), fn ($entry) => str_contains($entry["query"], "limit 51")) as $entry) {
        echo $entry['query'], "\n  ", json_encode($entry['bindings']), "\n";
    }
    echo "series: {$count}\n";

    return;
}

if ($mode !== 'setup') {
    return;
}

$now = '2026-12-01 12:00:00';
$userId = 1;
$source = Playlist::findOrFail(1);

// Owners: the imported user (no proxy permission) and one who may use the proxy
DB::table('users')->where('id', $userId)->update(['permissions' => json_encode([])]);
$proxyUserId = DB::table('users')->insertGetId([
    'name' => 'proxy owner', 'email' => 'proxy@parity.test', 'password' => bcrypt('parity'),
    'permissions' => json_encode(['use_proxy']), 'is_admin' => false, 'created_at' => $now, 'updated_at' => $now,
]);

// Global settings the output reads: MediaFlow (raw URL rewriting) on
$settings = ['mediaflow_proxy_url' => '"http:\/\/mediaflow.test"', 'mediaflow_proxy_port' => '"8888"',
    'mediaflow_proxy_password' => '"mf pass"', 'mediaflow_proxy_rewrite_stream_urls' => 'true'];
foreach ($settings as $name => $payload) {
    DB::table('settings')->updateOrInsert(['group' => 'general', 'name' => $name], ['payload' => $payload, 'locked' => false]);
}

// An EPG whose channels give icons
$epgId = DB::table('epgs')->insertGetId(['name' => 'Parity EPG', 'user_id' => $userId, 'uuid' => '00000000-0000-4000-9000-000000000021', 'created_at' => $now, 'updated_at' => $now]);
$epgChannel = fn (int $n, ?string $icon, ?string $custom) => DB::table('epg_channels')->insertGetId([
    'name' => "epg {$n}", 'channel_id' => "epg.{$n}", 'epg_id' => $epgId, 'user_id' => $userId,
    'icon' => $icon, 'icon_custom' => $custom, 'created_at' => $now, 'updated_at' => $now,
]);

// Channel variety on the imported playlist, chosen by position in id order
$source->forceFill(['uuid' => '00000000-0000-4000-9000-000000000001', 'include_series_in_m3u' => true])->saveQuietly();
$live = DB::table('channels')->where('playlist_id', 1)->where('is_vod', false)->orderBy('id')->pluck('id')->all();
$vod = DB::table('channels')->where('playlist_id', 1)->where('is_vod', true)->orderBy('id')->pluck('id')->all();
$set = fn (int $id, array $values) => DB::table('channels')->where('id', $id)->update($values);
// Imported channels start disabled: enable the live ones but every 31st, and half the VOD
DB::table('channels')->where('playlist_id', 1)->update(['enabled' => false]);
foreach ($live as $index => $id) {
    if ($index % 31 !== 30) {
        DB::table('channels')->where('id', $id)->update(['enabled' => true]);
    }
}
foreach ($vod as $index => $id) {
    if ($index % 2 === 0) {
        DB::table('channels')->where('id', $id)->update(['enabled' => true]);
    }
}
foreach ($live as $index => $id) {
    match ($index % 23) {
        0 => $set($id, ['title_custom' => "Custom Title {$index} & \"Co\"", 'name_custom' => "custom-name-{$index}"]),
        1 => $set($id, ['logo' => "https://logos.test/override/{$index}.png"]),
        2 => $set($id, ['logo_type' => 'epg', 'epg_channel_id' => $epgChannel($index, "https://epg.test/{$index}.png", null)]),
        3 => $set($id, ['logo_type' => 'epg', 'epg_channel_id' => $epgChannel($index, 'https://epg.test/base.png', "https://epg.test/custom/{$index}.png")]),
        4 => $set($id, ['logo_type' => 'epg', 'epg_channel_id' => $epgChannel($index, null, null)]),
        5 => $set($id, ['logo' => null, 'logo_internal' => null]),
        6 => $set($id, ['catchup' => 'default', 'catchup_source' => '?utc={utc}&lutc={lutc}', 'shift' => 48]),
        7 => $set($id, ['catchup' => 'append', 'shift' => 5]),
        8 => $set($id, ['station_id' => "1000{$index}", 'tvg_shift' => '-2']),
        9 => $set($id, ['tmdb_id' => 9000 + $index, 'tvg_type' => 'Sports']),
        10 => $set($id, ['extvlcopt' => json_encode([['key' => 'http-user-agent', 'value' => 'VLC/3'], ['key' => 'http-referrer', 'value' => 'https://ref.test/']]), 'kodidrop' => json_encode([['key' => 'inputstream', 'value' => 'inputstream.adaptive']])]),
        11 => $set($id, ['url_custom' => "http://custom.test/stream/{$index}"]),
        12 => $set($id, ['channel' => 0, 'channel_minor' => null]),
        13 => $set($id, ['channel' => 7, 'channel_minor' => 2]),
        14 => $set($id, ['stream_id_custom' => "custom.{$index}", 'source_id' => null]),
        15 => $set($id, ['catchup_channel_id' => $live[$index - 9]]),
        16 => $set($id, ['stream_type' => '  Created_Live ', 'tvg_type' => null]),
        17 => $set($id, ['title_custom' => "Ünïcödé {$index} ✓"]),
        default => null,
    };
}
foreach ($vod as $index => $id) {
    match ($index % 9) {
        0 => $set($id, ['container_extension' => null]),
        1 => $set($id, ['info' => json_encode(['tmdb_id' => 7000 + $index])]),
        2 => $set($id, ['movie_data' => json_encode(['tmdb_id' => '8'.$index])]),
        default => null,
    };
}
// Linked catch-up: the 7th channel (index 6) has catch-up, so channels linked to it advertise it
// A custom channel with no URL plays its first failover
$customId = DB::table('channels')->insertGetId([
    'title' => 'Custom Failover Channel', 'name' => 'custom failover', 'url' => null, 'is_custom' => true, 'enabled' => true,
    'is_vod' => false, 'user_id' => $userId, 'playlist_id' => 1, 'group' => 'Parity Custom', 'channel' => 9999,
    'logo_type' => 'channel', 'created_at' => $now, 'updated_at' => $now, 'import_batch_no' => 'parity',
]);
DB::table('channel_failovers')->insert(['user_id' => $userId, 'channel_id' => $customId, 'channel_failover_id' => $live[40], 'sort' => 1, 'created_at' => $now, 'updated_at' => $now]);

// A merged group: the second group folds into the first, and sorts with it
$groups = DB::table('groups')->where('playlist_id', 1)->where('type', 'live')->orderBy('id')->pluck('id')->all();
DB::table('groups')->where('id', $groups[1])->update(['parent_id' => $groups[0]]);
DB::table('groups')->where('id', $groups[0])->update(['is_merged' => true, 'sort_order' => 3]);

// Episodes for four series (the import fetched none); one series in a merged category
$series = DB::table('series')->where('playlist_id', 1)->orderBy('id')->limit(4)->get();
foreach ($series as $seriesIndex => $row) {
    $seasonId = DB::table('seasons')->insertGetId(['name' => 'Season 1', 'season_number' => 1, 'import_batch_no' => 'parity', 'user_id' => $userId, 'playlist_id' => 1, 'series_id' => $row->id, 'created_at' => $now, 'updated_at' => $now]);
    for ($episode = 1; $episode <= 3; $episode++) {
        DB::table('episodes')->insert([
            'title' => "Episode {$episode} of {$row->name}", 'import_batch_no' => 'parity', 'user_id' => $userId, 'playlist_id' => 1,
            'series_id' => $row->id, 'season_id' => $seasonId, 'episode_num' => $episode, 'season' => $seriesIndex === 3 ? null : 1,
            'container_extension' => $episode === 2 ? null : 'mkv', 'url' => "http://127.0.0.1:18780/series/parity/base/{$row->id}{$episode}.mkv",
            'enabled' => $episode !== 3 || $seriesIndex !== 0,
            'info' => json_encode($episode === 1 ? ['duration_secs' => 1500 + $seriesIndex, 'movie_image' => "https://img.test/{$row->id}.jpg", 'tmdb_id' => 500 + $episode] : []),
            'created_at' => $now, 'updated_at' => $now,
        ]);
    }
}
// Series are imported disabled: enable a quarter of them and the four with episodes, over
// three pages of 50, some with tied or missing sort values
$seriesIds = DB::table('series')->where('playlist_id', 1)->orderBy('id')->pluck('id')->all();
foreach ($seriesIds as $index => $id) {
    if ($index % 4 === 0 || $index < 4) {
        DB::table('series')->where('id', $id)->update(['enabled' => true]);
    }
    if ($index % 4 === 0 && $index % 7 === 0) {
        DB::table('series')->where('id', $id)->update(['sort' => null]);
    } elseif ($index % 4 === 0 && $index % 5 === 0) {
        DB::table('series')->where('id', $id)->update(['sort' => 42]);
    }
}
DB::table('series')->where('id', $series[1]->id)->update(['tmdb_id' => 4242]);
DB::table('series')->where('id', $series[2]->id)->update(['metadata' => json_encode(['tvdb' => 'tv-77'])]);
$categoryIds = DB::table('categories')->where('playlist_id', 1)->orderBy('id')->pluck('id')->all();
DB::table('categories')->where('id', $series[0]->category_id)->update(['parent_id' => $categoryIds[count($categoryIds) - 1]]);

/**
 * A small copy of the imported playlist: its groups and every $nth channel (with its
 * group), owned by $owner, with $values set.
 */
$copy = function (string $uuid, array $values, int $nth, int $owner = 1) use ($source, $now): Playlist {
    $playlist = $source->replicate(['uuid']);
    $playlist->forceFill(['uuid' => $uuid, 'name' => 'Parity '.substr($uuid, -2), 'user_id' => $owner, ...$values]);
    $playlist->saveQuietly();
    $groupMap = [];
    foreach (DB::table('groups')->where('playlist_id', 1)->orderBy('id')->get() as $group) {
        $row = (array) $group;
        unset($row['id']);
        $groupMap[$group->id] = DB::table('groups')->insertGetId([...$row, 'playlist_id' => $playlist->id, 'user_id' => $owner, 'parent_id' => null]);
    }
    $channels = DB::table('channels')->where('playlist_id', 1)->orderBy('id')->get()
        ->filter(fn ($channel, $index) => $index % $nth === 0);
    foreach ($channels as $channel) {
        $row = (array) $channel;
        unset($row['id']);
        DB::table('channels')->insert([...$row, 'playlist_id' => $playlist->id, 'user_id' => $owner,
            'group_id' => $groupMap[$channel->group_id] ?? null, 'catchup_channel_id' => null]);
    }

    return $playlist;
};

$numbers = $copy('00000000-0000-4000-9000-000000000002', [
    'force_channel_numbering' => true, 'channel_start' => 100, 'id_channel_by' => 'number', 'include_vod_in_m3u' => true,
    'include_series_in_m3u' => false, 'output_tvg_type' => true, 'enable_logo_proxy' => true, 'sort_by_channel_number' => true,
], 37);
$raw = $copy('00000000-0000-4000-9000-000000000003', [
    'disable_m3u_xtream_format' => true, 'auto_channel_increment' => true, 'channel_start' => 5, 'id_channel_by' => 'name',
    'disable_catchup' => true, 'enable_proxy' => true, 'include_vod_in_m3u' => true,
], 41);
$byTitle = $copy('00000000-0000-4000-9000-000000000004', ['id_channel_by' => 'title', 'xtream_config' => ['url' => 'http://127.0.0.1:18780', 'username' => 'parity', 'password' => 'base', 'output' => 'hls']], 53);
$proxied = $copy('00000000-0000-4000-9000-000000000005', [
    'enable_proxy' => true, 'profiles_enabled' => true, 'profiles_redirect' => false, 'include_vod_in_m3u' => true,
    'xtream_config' => ['url' => 'http://127.0.0.1:18780', 'username' => 'parity', 'password' => 'base', 'output' => 'hls'],
], 59, $proxyUserId);
$redirect = $copy('00000000-0000-4000-9000-000000000006', [
    'disable_m3u_xtream_format' => true, 'profiles_enabled' => true, 'profiles_redirect' => true,
], 61);
$copy('00000000-0000-4000-9000-000000000007', ['m3u_enabled' => false, 'hdhr_enabled' => false], 400);
$authed = $copy('00000000-0000-4000-9000-000000000008', ['default_auth_mode' => 'custom', 'default_auth_password' => 'owner pass/1'], 67);
$withAuths = $copy('00000000-0000-4000-9000-000000000009', ['default_auth_mode' => 'uuid'], 71);
$expiredOnly = $copy('00000000-0000-4000-9000-000000000010', ['default_auth_mode' => 'uuid'], 73);
$copy('00000000-0000-4000-9000-000000000011', ['default_auth_mode' => 'disabled', 'streams' => 3], 79);

$auth = fn (string $name, string $username, string $password, ?string $expires, bool $enabled = true) => DB::table('playlist_auths')->insertGetId([
    'name' => $name, 'enabled' => $enabled, 'user_id' => $userId, 'username' => $username, 'password' => $password,
    'expires_at' => $expires, 'created_at' => $now, 'updated_at' => $now,
]);
$assign = fn (int $authId, string $type, int $id) => DB::table('authenticatables')->insert([
    'playlist_auth_id' => $authId, 'authenticatable_type' => $type, 'authenticatable_id' => $id, 'created_at' => $now, 'updated_at' => $now,
]);
$assign($auth('valid', 'viewer', 'secret & more', null), 'playlist', $withAuths->id);
$assign($auth('expired', 'old', 'gone', '2020-01-01 00:00:00'), 'playlist', $withAuths->id);
$assign($auth('disabled', 'off', 'off', null, false), 'playlist', $withAuths->id);
$assign($auth('expired only', 'late', 'late', '2020-01-01 00:00:00'), 'playlist', $expiredOnly->id);

// A network playlist with two networks (one broadcasting) and an empty one
$network = $copy('00000000-0000-4000-9000-000000000012', ['is_network_playlist' => true], 100000);
$copy('00000000-0000-4000-9000-000000000013', ['is_network_playlist' => true], 100000);
foreach ([['Parity Network One', 12, null, false], ['Parity Network Two', null, 'Movies', true]] as $index => [$name, $number, $group, $broadcasting]) {
    DB::table('networks')->insert([
        'name' => $name, 'channel_number' => $number, 'group_name' => $group, 'enabled' => true, 'user_id' => $userId,
        'uuid' => "00000000-0000-4000-9100-00000000000{$index}", 'network_playlist_id' => $network->id, 'broadcast_enabled' => $broadcasting,
        'broadcast_started_at' => $broadcasting ? $now : null, 'broadcast_pid' => $broadcasting ? 4242 : null,
        'logo' => $index === 0 ? 'https://logos.test/network.png' : null, 'created_at' => $now, 'updated_at' => $now,
    ]);
}

// A custom playlist: channels with and without pivot numbers, two group tags with an order,
// untagged channels, and series with a category tag
$customPlaylistId = DB::table('custom_playlists')->insertGetId([
    'name' => 'Parity Custom', 'uuid' => '00000000-0000-4000-9000-000000000014', 'user_id' => $userId, 'include_series_in_m3u' => true,
    'include_vod_in_m3u' => true, 'created_at' => $now, 'updated_at' => $now,
]);
$tag = fn (string $name, string $type, int $order) => DB::table('tags')->insertGetId([
    'name' => json_encode(['en' => $name]), 'slug' => json_encode(['en' => str($name)->slug()->value()]), 'type' => $type,
    'order_column' => $order, 'created_at' => $now, 'updated_at' => $now,
]);
$tagFirst = $tag('Custom First', '00000000-0000-4000-9000-000000000014', 2);
$tagSecond = $tag('Custom Second', '00000000-0000-4000-9000-000000000014', 1);
$tagCategory = $tag('Custom Shows', '00000000-0000-4000-9000-000000000014-category', 1);
$picked = array_merge(array_filter($live, fn ($index) => $index % 50 === 0, ARRAY_FILTER_USE_KEY), array_slice($vod, 0, 6));
foreach (array_values($picked) as $index => $channelId) {
    DB::table('channel_custom_playlist')->insert([
        'channel_id' => $channelId, 'custom_playlist_id' => $customPlaylistId,
        'channel_number' => $index % 4 === 0 ? 500 + $index : null, 'channel_minor' => $index % 8 === 0 ? 1 : null,
        'sort' => $index % 3 === 0 ? 100 - $index : null,
    ]);
    if ($index % 3 !== 2) {
        DB::table('taggables')->insert(['tag_id' => $index % 2 ? $tagFirst : $tagSecond, 'taggable_type' => App\Models\Channel::class, 'taggable_id' => $channelId]);
    }
}
foreach ($series as $index => $row) {
    DB::table('series_custom_playlist')->insert(['series_id' => $row->id, 'custom_playlist_id' => $customPlaylistId]);
    if ($index === 1) {
        DB::table('taggables')->insert(['tag_id' => $tagCategory, 'taggable_type' => App\Models\Series::class, 'taggable_id' => $row->id]);
    }
}
$customNumbers = DB::table('custom_playlists')->insertGetId([
    'name' => 'Parity Custom Numbers', 'uuid' => '00000000-0000-4000-9000-000000000015', 'user_id' => $userId, 'sort_by_channel_number' => true,
    'id_channel_by' => 'number', 'auto_channel_increment' => true, 'channel_start' => 20, 'created_at' => $now, 'updated_at' => $now,
]);
foreach (DB::table('channel_custom_playlist')->where('custom_playlist_id', $customPlaylistId)->get() as $pivot) {
    DB::table('channel_custom_playlist')->insert([...(array) $pivot, 'custom_playlist_id' => $customNumbers]);
}

// A merged playlist of the standard playlist (live only) and two copies (VOD; series)
$mergedId = DB::table('merged_playlists')->insertGetId([
    'name' => 'Parity Merged', 'uuid' => '00000000-0000-4000-9000-000000000016', 'user_id' => $userId, 'include_vod_in_m3u' => true, 'include_series_in_m3u' => true,
    'created_at' => $now, 'updated_at' => $now,
]);
DB::table('merged_playlist_playlist')->insert([
    ['merged_playlist_id' => $mergedId, 'playlist_id' => $numbers->id, 'include_live' => true, 'include_vod' => false, 'include_series' => false, 'only_unmatched' => false],
    ['merged_playlist_id' => $mergedId, 'playlist_id' => $raw->id, 'include_live' => false, 'include_vod' => true, 'include_series' => false, 'only_unmatched' => true],
    ['merged_playlist_id' => $mergedId, 'playlist_id' => 1, 'include_live' => false, 'include_vod' => false, 'include_series' => true, 'only_unmatched' => false],
]);

// Aliases: of the standard playlist (provider entry with its own credentials and URL
// replacement, a group filter with a custom order, a URL template, its own login), of the
// custom playlist (tag filter, a block bouquet) and of the merged playlist (source pairs)
$liveGroupNames = DB::table('groups')->where('playlist_id', 1)->where('type', 'live')->orderBy('id')->limit(6)->pluck('name_internal')->all();
$alias = fn (array $values) => DB::table('playlist_aliases')->insertGetId([
    'user_id' => $userId, 'created_at' => $now, 'updated_at' => $now, ...$values,
]);
$alias([
    'name' => 'Parity Alias', 'uuid' => '00000000-0000-4000-9000-000000000017', 'playlist_id' => 1, 'username' => 'alias user', 'password' => 'alias/pass',
    'xtream_config' => json_encode([['url' => 'http://127.0.0.1:18780', 'username' => 'other', 'password' => 'creds', 'replace_url_enabled' => true, 'replace_url' => 'https://cdn.alias.test/']]),
    'group_filter' => json_encode(['selected_groups' => array_slice($liveGroupNames, 0, 5), 'sort_live_groups_custom' => true, 'live_group_order' => [$liveGroupNames[3], $liveGroupNames[0]]]),
    'm3u_url_template' => "ffmpeg -i '{url}' -f {url_encoded}",
]);
$alias([
    'name' => 'Parity Alias Expired', 'uuid' => '00000000-0000-4000-9000-000000000018', 'playlist_id' => $byTitle->id, 'username' => 'late', 'password' => 'alias',
    'expires_at' => '2020-01-01 00:00:00', 'xtream_config' => json_encode([['url' => 'http://other.test', 'username' => 'x', 'password' => 'y']]),
]);
$customAlias = $alias([
    'name' => 'Parity Alias Custom', 'uuid' => '00000000-0000-4000-9000-000000000019', 'custom_playlist_id' => $customPlaylistId,
    'group_filter' => json_encode(['selected_groups' => ['Custom First'], 'selected_vod_groups' => []]),
]);
$bouquetId = DB::table('bouquets')->insertGetId([
    'user_id' => $userId, 'custom_playlist_id' => $customPlaylistId, 'name' => 'Parity Block', 'kind' => 'block',
    'group_selections' => json_encode(['selected_vod_groups' => DB::table('groups')->where('playlist_id', 1)->where('type', 'vod')->orderBy('id')->limit(1)->pluck('name')->all()]),
    'created_at' => $now, 'updated_at' => $now,
]);
DB::table('bouquet_playlist_alias')->insert(['bouquet_id' => $bouquetId, 'playlist_alias_id' => $customAlias]);
$alias([
    'name' => 'Parity Alias Merged', 'uuid' => '00000000-0000-4000-9000-000000000020', 'merged_playlist_id' => $mergedId,
    'group_filter' => json_encode(['selected_groups' => array_map(fn ($name) => ['playlist_id' => $numbers->id, 'name' => $name], array_slice($liveGroupNames, 0, 8)),
        'selected_categories' => [['playlist_id' => 1, 'name' => DB::table('source_categories')->where('playlist_id', 1)->orderBy('id')->value('name')]]]),
]);

echo "http fixtures ready\n";
