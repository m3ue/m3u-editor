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
 * The EPG outputs read programme caches (`epg-cache/{uuid}/v2`) written here under
 * PARITY_HTTP_DISK, relative to the pinned PARITY_NOW the servers also run at.
 *
 * Usage: DB_DATABASE=<copy> PARITY_HTTP_DISK=<dir> PARITY_NOW=<instant> php http.php setup
 *        DB_DATABASE=<copy> php http.php sql <uuid>          (the channel query the M3U runs)
 *        DB_DATABASE=<copy> php http.php series-sql <uuid>   (its series pages' queries)
 */

use App\Http\Controllers\PlaylistGenerateController;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\Playlist;
use App\Models\Series;
use App\Services\EpgProgrammeStore;
use App\Services\PlaylistService;
use App\Services\ProviderMigrationPlanner;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Crypt;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Str;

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
    $type = $playlist instanceof CustomPlaylist ? $playlist->uuid.'-category' : null;
    $query = $playlist->series()->where('series.enabled', true)->with(array_filter([
        'category.parent', $type !== null ? 'tags' : null, 'episodes' => fn ($q) => $q->where('episodes.enabled', true),
    ]));
    $count = 0;
    foreach (PlaylistGenerateController::seriesKeysetLazy($query, 50) as $series) {
        $count++;
    }
    foreach (array_filter(DB::getQueryLog(), fn ($entry) => str_contains($entry['query'], 'limit 51')) as $entry) {
        echo $entry['query'], "\n  ", json_encode($entry['bindings']), "\n";
    }
    echo "series: {$count}\n";

    return;
}

if ($mode !== 'setup') {
    return;
}

$now = '2026-12-01 12:00:00';
$provider = $argv[2];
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
$copy = function (string $uuid, array $values, int $nth, int $owner = 1) use ($source): Playlist {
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
        DB::table('taggables')->insert(['tag_id' => $index % 2 ? $tagFirst : $tagSecond, 'taggable_type' => Channel::class, 'taggable_id' => $channelId]);
    }
}
foreach ($series as $index => $row) {
    DB::table('series_custom_playlist')->insert(['series_id' => $row->id, 'custom_playlist_id' => $customPlaylistId]);
    if ($index === 1) {
        DB::table('taggables')->insert(['tag_id' => $tagCategory, 'taggable_type' => Series::class, 'taggable_id' => $row->id]);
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

// Short URLs for the HDHomeRun overview: the alias with its own login (no zipped EPG one), the
// custom alias (an M3U one only) and the merged alias (a key PHP can't print)
$shortUrls = fn (string $uuid, array $urls) => DB::table('playlist_aliases')->where('uuid', $uuid)
    ->update(['short_urls_enabled' => true, 'short_urls' => json_encode($urls)]);
$shortUrls('00000000-0000-4000-9000-000000000017', [['type' => 'm3u', 'key' => 'am3u'], ['type' => 'hdhr', 'key' => 'old'], ['type' => 'hdhr', 'key' => 'ahdhr'], ['type' => 'epg', 'key' => 'aepg']]);
$shortUrls('00000000-0000-4000-9000-000000000019', [['type' => 'm3u', 'key' => 'cm3u'], 'stray']);
$shortUrls('00000000-0000-4000-9000-000000000020', [['type' => 'epg_zip', 'key' => ['nested']]]);

// EPG outputs. The clock is pinned (PARITY_NOW) and the programme caches go to PARITY_HTTP_DISK,
// which the harness copies to each server's local disk.
$tz = config('app.timezone');
$pinned = Carbon\Carbon::parse(getenv('PARITY_NOW') ?: '2026-12-01T14:23:45Z')->setTimezone($tz);
Carbon\Carbon::setTestNow($pinned);
$disk = getenv('PARITY_HTTP_DISK') ?: sys_get_temp_dir().'/parity-http-disk';
$writeStore = function (string $uuid, array $rows) use ($disk, $pinned, $tz): void {
    $directory = "{$disk}/epg-cache/{$uuid}/v2";
    $store = new EpgProgrammeStore;
    $store->beginWrite("{$directory}/programmes.sqlite");
    foreach ($rows as [$channel, $start, $stop, $programme]) {
        $store->insert($channel, Carbon\Carbon::createFromTimestamp($start, $tz)->format('Y-m-d'), $start, $stop, $programme);
    }
    $store->finish();
    file_put_contents("{$directory}/metadata.json", json_encode(['cache_created' => $pinned->getTimestamp()]));
};
$cachedEpg = ['is_cached' => true, 'status' => 'completed', 'processing_phase' => null];
DB::table('epgs')->where('id', $epgId)->update($cachedEpg);

// Programmes a day either side of the window, two a day, with every field the output reads
$programmes = function (string $channel, int $k) use ($pinned): array {
    $rows = [];
    $day = $pinned->copy()->startOfDay();
    for ($offset = -3; $offset <= 9; $offset++) {
        foreach ([6, 18] as $slot => $hour) {
            $start = $day->copy()->addDays($offset)->addHours($hour)->addMinutes(($k * 7) % 50)->getTimestamp();
            $stop = $start + 5400;
            $art = "https://art.test/{$k}";
            $programme = match (($k + $offset + $slot + 3) % 8) {
                0 => ['title' => "Show {$k} & <Friends>", 'subtitle' => 'Part "1"', 'desc' => "It's on", 'category' => 'News', 'rating' => 'TV-14', 'new' => true,
                    'episode_nums' => [['system' => 'xmltv_ns', 'value' => '1.2.0/1'], ['system' => 'onscreen', 'value' => 'S02E03']]],
                1 => ['title' => '0', 'category' => '0', 'episode_nums' => [['system' => 'xmltv_ns', 'value' => 'x.y'], ['system' => null, 'value' => ' 7 '], ['system' => 5, 'value' => '1'], 'loose']],
                2 => ['title' => "Poster {$k}", 'icon' => "{$art}/poster.jpg", 'images' => [
                    ['url' => "{$art}/poster.jpg", 'type' => 'poster', 'width' => 600, 'height' => 900],
                    ['url' => "{$art}/wide.jpg", 'type' => '', 'width' => 1920, 'height' => 1080],
                    ['url' => "{$art}/still.jpg", 'type' => 'still', 'width' => 1280, 'height' => 720],
                    ['url' => "{$art}/person.jpg", 'type' => 'person'],
                ]],
                3 => ['title' => "Icons {$k}", 'icon' => "{$art}/icon.png", 'images' => [
                    ['url' => "{$art}/icon.png", 'width' => 100, 'height' => 100],
                    ['url' => "{$art}/icon.png", 'width' => 200, 'height' => 200],
                    ['url' => 'ftp://art.test/x.jpg', 'type' => 'poster', 'width' => 2, 'height' => 3],
                    ['url' => 'not a url', 'type' => 'backdrop'],
                ]],
                4 => ['title' => "Open ended {$k}"],
                5 => ['title' => "Map {$k}", 'images' => ['a' => ['url' => "{$art}/back.jpg", 'type' => 'backdrop', 'orient' => 'l'],
                    'b' => ['url' => "{$art}/tall.jpg", 'type' => 'poster', 'orient' => 'p', 'size' => 2]]],
                6 => ['title' => "Tie A {$k}", 'desc' => '0'],
                default => ['title' => "Plain {$k}"],
            };
            $rows[] = [$channel, $start, $programme['title'] === "Open ended {$k}" ? null : $stop, $programme];
            if ($programme['title'] === "Tie A {$k}") {
                $rows[] = [$channel, $start, $stop, ['title' => "Tie B {$k}"]];
            }
        }
    }

    return $rows;
};

// The EPG's channels: every fourth gets programmes, a numeric id and an unnamed one too, and
// two shifted channels share mapped EPG channels
$numericEpgChannel = DB::table('epg_channels')->insertGetId(['name' => 'numeric', 'channel_id' => '100', 'epg_id' => $epgId, 'user_id' => $userId, 'lang' => 'fr', 'created_at' => $now, 'updated_at' => $now]);
$unnamedEpgChannel = DB::table('epg_channels')->insertGetId(['name' => 'unnamed', 'channel_id' => null, 'epg_id' => $epgId, 'user_id' => $userId, 'created_at' => $now, 'updated_at' => $now]);
$set($live[100], ['epg_channel_id' => $numericEpgChannel, 'logo_type' => 'channel', 'logo' => '']);
$set($live[101], ['epg_channel_id' => $unnamedEpgChannel]);
$epgChannelRows = DB::table('epg_channels')->where('epg_id', $epgId)->orderBy('id')->get();
$set($live[8], ['epg_channel_id' => $epgChannelRows[0]->id]);
$set($live[31], ['epg_channel_id' => $epgChannelRows[4]->id, 'tvg_shift' => '+3']);
$rows = [];
foreach ($epgChannelRows as $position => $row) {
    if ($position % 4 === 0 || $row->channel_id === '100') {
        array_push($rows, ...$programmes((string) $row->channel_id, $position));
    }
}
$writeStore('00000000-0000-4000-9000-000000000021', $rows);

// A Schedules Direct EPG on the logo-proxied playlist: its own image route stays unproxied
$sdUuid = '00000000-0000-4000-9200-000000000001';
$sdEpgId = DB::table('epgs')->insertGetId(['name' => 'Parity SD', 'user_id' => $userId, 'uuid' => $sdUuid, 'source_type' => 'schedules_direct', ...$cachedEpg, 'created_at' => $now, 'updated_at' => $now]);
$sdChannel = DB::table('epg_channels')->insertGetId(['name' => 'sd', 'channel_id' => 'sd.1', 'epg_id' => $sdEpgId, 'user_id' => $userId, 'lang' => 'en', 'created_at' => $now, 'updated_at' => $now]);
$numbersChannels = DB::table('channels')->where('playlist_id', $numbers->id)->where('is_vod', false)->orderBy('id')->pluck('id')->all();
DB::table('channels')->where('id', $numbersChannels[1])->update(['epg_channel_id' => $sdChannel]);
$sdImage = "http://editor.test:36400/schedules-direct/{$sdUuid}/image";
$writeStore($sdUuid, array_map(fn (int $index) => ['sd.1', $pinned->getTimestamp() + $index * 3600, $pinned->getTimestamp() + ($index + 1) * 3600, [
    'title' => "SD {$index}",
    'icon' => [$sdImage.'/abc_1.jpg?v=5', 'https://img.sd.test/x.jpg', $sdImage.'/abc.jpg?v=x', $sdImage.'/..', 'https://u:p@editor.test/schedules-direct/'.$sdUuid.'/image/a.jpg'][$index],
]], range(0, 4)));

// Guides the editor makes itself: an uncached EPG, and a channel with an AED profile
$uncachedEpgId = DB::table('epgs')->insertGetId(['name' => 'Parity Uncached', 'user_id' => $userId, 'uuid' => '00000000-0000-4000-9200-000000000002', 'is_cached' => false, 'created_at' => $now, 'updated_at' => $now]);
$uncached = $copy('00000000-0000-4000-9000-000000000022', [], 400);
DB::table('channels')->where('playlist_id', $uncached->id)->orderBy('id')->limit(1)->update(['epg_channel_id' => DB::table('epg_channels')->insertGetId(['name' => 'u', 'channel_id' => 'u.1', 'epg_id' => $uncachedEpgId, 'user_id' => $userId, 'created_at' => $now, 'updated_at' => $now])]);
$aed = $copy('00000000-0000-4000-9000-000000000023', [], 400);
$aedProfile = DB::table('aed_profiles')->insertGetId(['name' => 'Parity AED', 'user_id' => $userId, 'created_at' => $now, 'updated_at' => $now]);
DB::table('channels')->where('playlist_id', $aed->id)->orderBy('id')->limit(1)->update(['aed_profile_id' => $aedProfile]);

// Dummy guides: by number then name (90 minute slots, categories), and by stream id then an
// unknown method; the second's channels carry networks
$dummy = $copy('00000000-0000-4000-9000-000000000024', ['dummy_epg' => true, 'dummy_epg_length' => '90', 'dummy_epg_days' => 2, 'dummy_epg_category' => true,
    'dummy_epg_fallback_order' => [['method' => 'number'], ['method' => 'name']], 'auto_channel_increment' => true, 'channel_start' => 3], 97);
DB::table('channels')->where('playlist_id', $dummy->id)->orderBy('id')->limit(2)->update(['channel' => 0, 'name_custom' => 'Named & Co']);
$dummyStream = $copy('00000000-0000-4000-9000-000000000025', ['dummy_epg' => true, 'dummy_epg_length' => '600', 'dummy_epg_days' => 1, 'enable_logo_proxy' => true,
    'dummy_epg_fallback_order' => [['method' => 'stream_id'], ['method' => 'nope'], ['other' => 'title']]], 113);
$networkIds = DB::table('networks')->where('network_playlist_id', $network->id)->orderBy('id')->pluck('id')->all();
$dummyChannels = DB::table('channels')->where('playlist_id', $dummyStream->id)->orderBy('id')->pluck('id')->all();
DB::table('channels')->where('id', $dummyChannels[0])->update(['network_id' => $networkIds[0], 'stream_id' => null]);
DB::table('channels')->where('id', $dummyChannels[1])->update(['network_id' => $networkIds[1], 'stream_id' => 'net.custom']);
$episodeId = DB::table('episodes')->orderBy('id')->value('id');
$local = fn (int $hours) => $pinned->copy()->addHours($hours)->format('Y-m-d H:i:s');
foreach ([[-60, -48, 'Long gone', null, null], [-30, -20, 'Yesterday & more', 'Seen it', 'https://img.test/net.jpg'], [-1, 2, 'On now', '0', null], [2, 4, 'Later <tonight>', null, 'http://127.0.0.1/n.png']] as $index => [$from, $to, $title, $description, $image]) {
    DB::table('network_programmes')->insert([
        'network_id' => $networkIds[$index % 2], 'title' => $title, 'description' => $description, 'image' => $image,
        'start_time' => $local($from), 'end_time' => $local($to), 'duration_seconds' => ($to - $from) * 3600,
        'contentable_type' => $index % 2 ? 'App\Models\Episode' : 'App\Models\Channel', 'contentable_id' => $index % 2 ? $episodeId : $vod[0],
        'created_at' => $now, 'updated_at' => $now,
    ]);
}

// Network guides: a network found by id (with credits, a missing item and a series cover
// to fall back on), and a disabled one
$richEpisode = DB::table('episodes')->insertGetId([
    'title' => 'Rich episode', 'import_batch_no' => 'parity', 'user_id' => $userId, 'playlist_id' => 1, 'series_id' => $series[1]->id,
    'season_id' => DB::table('seasons')->where('series_id', $series[1]->id)->value('id'), 'episode_num' => 4, 'season' => null, 'enabled' => false,
    'url' => 'http://127.0.0.1:18780/series/parity/base/rich.mkv', 'cover' => null,
    'info' => json_encode(['plot' => 'A plot & more', 'director' => 'Ann, , Bo, 0', 'cast' => implode(', ', array_map(fn ($n) => "Actor {$n}", range(1, 12))),
        'genre' => 'Drama <Prime>', 'country' => 'US', 'release_date' => '2019-05-01']),
    'created_at' => $now, 'updated_at' => $now,
]);
DB::table('series')->where('id', $series[1]->id)->update(['cover' => 'http://localhost:36400/series-cover.jpg']);
foreach ([[777, 'Réseau & Co', true, 5], [778, 'Parity Off Network', false, null]] as [$id, $name, $enabled, $number]) {
    DB::table('networks')->insert([
        'id' => $id, 'name' => $name, 'channel_number' => $number, 'enabled' => $enabled, 'user_id' => $userId,
        'uuid' => "00000000-0000-4000-9100-000000000{$id}", 'logo' => 'http://LOCALHOST/logo.png', 'created_at' => $now, 'updated_at' => $now,
    ]);
}
foreach ([[-3, -1, 'Rich', null, null, 'App\Models\Episode', $richEpisode], [-1, 1, 'Missing item', null, '', 'App\Models\Channel', 999999], [1, 3, 'Show <3>', 'Its own', 'https://127.0.0.1:8443/a.png', 'App\Models\Channel', $vod[2]]] as [$from, $to, $title, $description, $image, $type, $contentId]) {
    DB::table('network_programmes')->insert([
        'network_id' => 777, 'title' => $title, 'description' => $description, 'image' => $image,
        'start_time' => $local($from), 'end_time' => $local($to), 'duration_seconds' => ($to - $from) * 3600,
        'contentable_type' => $type, 'contentable_id' => $contentId, 'created_at' => $now, 'updated_at' => $now,
    ]);
}

// Guides already on disk: a fresh one the servers send as it is, and one past its six hours
$planted = "{$disk}/playlist-epg-files";
@mkdir($planted, 0755, true);
file_put_contents("{$planted}/playlist_aliases-{$customAlias}-epg.xml.gz", gzencode('<planted/>'));
file_put_contents("{$planted}/playlists-{$raw->id}-epg.xml.gz", gzencode('<stale/>'));
touch("{$planted}/playlists-{$raw->id}-epg.xml.gz", $pinned->getTimestamp() - 7 * 3600);

// No guide for a playlist with the XMLTV output off
DB::table('playlists')->where('uuid', '00000000-0000-4000-9000-000000000007')->update(['xmltv_enabled' => false]);

// Xtream API: a provider account status, the panel's message and ports, a Playlist Auth with
// its own connection limit and expiry, and a playlist with the Xtream output off
DB::table('playlists')->where('uuid', '00000000-0000-4000-9000-000000000004')->update([
    'streams' => 0, 'xtream_status' => json_encode(['user_info' => ['exp_date' => '1893456000', 'max_connections' => '2', 'active_cons' => '1']]),
]);
foreach (['xtream_api_message' => '"Welcome & enjoy \/ \u00e9t\u00e9"', 'xtream_api_details' => '{"http_port":"8080","https_port":null}'] as $name => $payload) {
    DB::table('settings')->updateOrInsert(['group' => 'general', 'name' => $name], ['payload' => $payload, 'locked' => false]);
}
$xtreamAuth = $auth('xtream', 'xtream', 'x pass', '2027-06-01 08:30:00');
DB::table('playlist_auths')->where('id', $xtreamAuth)->update(['max_connections' => 4]);
$assign($xtreamAuth, 'playlist', $withAuths->id);
DB::table('playlists')->where('uuid', '00000000-0000-4000-9000-000000000007')->update(['xapi_enabled' => false]);

// The M3U TV features of the Playlist Auth login above (on playlist 09): DVR, requests,
// AIOStreams, library publishing (the owner may use integrations), watch history pushes, a
// client profile, and a Home screen; stream profiles for the proxy owner's playlist and a
// Playlist Auth there limited to some of them
DB::table('users')->where('id', $userId)->update(['permissions' => json_encode(['use_integrations'])]);
DB::table('playlist_auths')->where('id', $xtreamAuth)->update([
    'dvr_enabled' => true, 'request_enabled' => true, 'auto_approve_requests' => true, 'aiostreams_enabled' => true,
    'proxy_enabled' => true, 'library_publishing_enabled' => true,
]);
DB::table('dvr_settings')->insert(['user_id' => $userId, 'playlist_id' => $withAuths->id, 'enabled' => true, 'created_at' => $now, 'updated_at' => $now]);
DB::table('playlist_request_settings')->insert(['user_id' => $userId, 'playlist_id' => $withAuths->id, 'enabled' => true, 'created_at' => $now, 'updated_at' => $now]);
// Content requests: the owner's Radarr and Sonarr servers are the api-tester's parity Arr
// (app/arr.py), with the key it expects stored encrypted; Zed has no quality profile, so an
// auto-approved add to it fails before reaching the Arr, and Hidden isn't offered to guests
$arrKey = Crypt::encryptString('parity-arr-key');
foreach ([['Zed Radarr', 'radarr', true, 'radarr-b', null], ['Alpha Sonarr', 'sonarr', true, 'sonarr', 2], ['Beta Radarr', 'radarr', true, 'radarr/', 1],
    ['Hidden Radarr', 'radarr', false, 'radarr', 1]] as [$name, $type, $guest, $scenario, $profile]) {
    $arr[$name] = DB::table('arr_integrations')->insertGetId(['name' => $name, 'type' => $type, 'url' => "{$provider}/arr/{$scenario}", 'api_key' => $arrKey,
        'quality_profile_id' => $profile, 'root_folder_path' => $type === 'radarr' ? '/movies' : '/tv', 'user_id' => $userId,
        'enabled' => true, 'guest_enabled' => $guest, 'created_at' => $now, 'updated_at' => $now]);
}
// Two more requesters on the playlist: one whose requests wait for approval, and another that
// is approved at once (the Rust app rate-limits submissions to five a minute per login)
$requester = $auth('requester', 'requester', 'r pass', null);
$approver = $auth('approver', 'approver', 'a pass', null);
DB::table('playlist_auths')->where('id', $requester)->update(['request_enabled' => true, 'auto_approve_requests' => false]);
DB::table('playlist_auths')->where('id', $approver)->update(['request_enabled' => true, 'auto_approve_requests' => true]);
$assign($requester, 'playlist', $withAuths->id);
$assign($approver, 'playlist', $withAuths->id);
// Requests (ids 1 to 10, in this order): queued, imported, finished by a webhook event, not
// started, a series with monitored seasons (all with files, then one without), pending,
// rejected, one without an external id (matched by title), one on an integration guests can't
// use, and another login's
$mediaRequest = fn (int $authId, string $integration, string $type, ?string $externalId, string $title, string $status, string $requestedAt, array $payload = []) => DB::table('media_requests')->insertGetId([
    'playlist_auth_id' => $authId, 'arr_integration_id' => $arr[$integration], 'title' => $title, 'external_id' => $externalId, 'request_type' => $type,
    'payload' => json_encode($payload), 'status' => $status, 'requested_at' => $requestedAt, 'created_at' => $requestedAt, 'updated_at' => $requestedAt,
]);
$mediaRequest($xtreamAuth, 'Beta Radarr', 'movie', '2001', 'Queued Movie', 'approved', '2026-11-20 10:00:00');
$mediaRequest($xtreamAuth, 'Beta Radarr', 'movie', '2002', 'Imported Movie', 'approved', '2026-11-21 10:00:00');
$mediaRequest($xtreamAuth, 'Beta Radarr', 'movie', '2003', 'Webhook Movie', 'approved', '2026-11-22 10:00:00');
$mediaRequest($xtreamAuth, 'Beta Radarr', 'movie', '2004', 'Waiting Movie', 'approved', '2026-11-23 10:00:00');
$mediaRequest($xtreamAuth, 'Alpha Sonarr', 'series', '4001', 'Season Show', 'approved', '2026-11-24 10:00:00',
    ['tvdbId' => 4001, 'seasons' => [['seasonNumber' => 1, 'monitored' => true], ['seasonNumber' => 2, 'monitored' => false]]]);
$mediaRequest($xtreamAuth, 'Alpha Sonarr', 'series', '4002', 'Partial Show', 'approved', '2026-11-25 10:00:00',
    ['tvdbId' => 4002, 'seasons' => [['seasonNumber' => 1, 'monitored' => true], ['seasonNumber' => 2, 'monitored' => '1']]]);
$mediaRequest($xtreamAuth, 'Beta Radarr', 'movie', '2007', 'Pending Movie', 'pending', '2026-11-26 10:00:00');
$mediaRequest($xtreamAuth, 'Zed Radarr', 'movie', '2008', 'Rejected Movie', 'rejected', '2026-11-27 10:00:00');
$mediaRequest($xtreamAuth, 'Beta Radarr', 'movie', null, 'Loose Title', 'approved', '2026-11-28 10:00:00');
$mediaRequest($xtreamAuth, 'Hidden Radarr', 'movie', '2010', 'Hidden Movie', 'approved', '2026-11-29 10:00:00');
$mediaRequest($requester, 'Beta Radarr', 'movie', '2011', 'Not Yours', 'approved', '2026-11-29 11:00:00');
// Webhook events: one before request 3 was made (ignored), the later one completing it
foreach ([['grabbing', '2026-11-22 09:00:00', 10], ['completed', '2026-11-23 08:00:00', 100]] as [$status, $at, $progress]) {
    DB::table('arr_queue_events')->insert(['arr_integration_id' => $arr['Beta Radarr'], 'user_id' => $userId, 'download_id' => "dl-{$status}", 'external_id' => '2003',
        'title' => 'Webhook Movie', 'event_type' => 'Download', 'status' => $status, 'quality' => 'WEBDL-1080p', 'size' => 5000, 'progress' => $progress,
        'last_event_at' => $at, 'created_at' => $at, 'updated_at' => $at]);
}
DB::table('media_server_integrations')->insert(['name' => 'Parity Emby', 'type' => 'emby', 'user_id' => $userId, 'enabled' => true, 'created_at' => $now, 'updated_at' => $now]);
$aioId = DB::table('media_server_integrations')->insertGetId([
    'name' => 'Parity AIO', 'type' => 'aiostreams', 'user_id' => $userId, 'enabled' => true, 'manifest_url' => "{$provider}/aio/Manifest.JSON", 'aiostreams_meta_id_prefixes' => json_encode(['tt', 5, '']),
    'aiostreams_logo' => 'http://aio.test/logo.png', 'aiostreams_enable_all_catalogs' => false,
    'aiostreams_catalogs' => json_encode([['id' => 'top', 'type' => 'movie', 'name' => 'Top / Movies'], ['id' => 'top', 'type' => 'series', 'name' => 'Top Series'], ['id' => 'new', 'type' => 'movie', 'name' => 'New']]),
    'aiostreams_selected_catalog_ids' => json_encode(['top_series', 'new_movie']), 'created_at' => $now, 'updated_at' => $now,
]);
DB::table('playlists')->where('id', $withAuths->id)->update(['aiostreams_integration_id' => $aioId]);
// The same integration on the logo-proxied playlist 02 (its meta images go through the proxy),
// and a disabled one the login can't reach
DB::table('playlists')->where('id', $numbers->id)->update(['aiostreams_integration_id' => $aioId]);
DB::table('media_server_integrations')->insert(['name' => 'Parity AIO off', 'type' => 'aiostreams', 'user_id' => $userId, 'enabled' => false,
    'manifest_url' => "{$provider}/aio/manifest.json", 'created_at' => $now, 'updated_at' => $now]);
$pushing = DB::table('watch_history_integrations')->insertGetId(['user_id' => $userId, 'name' => 'Trakt', 'provider' => 'trakt', 'enabled' => true,
    'push_progress' => true, 'account_name' => 'parity-trakt', 'access_token' => 'token', 'created_at' => $now, 'updated_at' => $now]);
$idle = DB::table('watch_history_integrations')->insertGetId(['user_id' => $userId, 'name' => 'SIMKL', 'provider' => 'simkl', 'enabled' => true,
    'push_progress' => false, 'account_name' => 'parity-simkl', 'access_token' => 'token', 'created_at' => $now, 'updated_at' => $now]);
foreach ([$pushing, $idle] as $integrationId) {
    DB::table('playlist_auth_watch_history_integration')->insert(['playlist_auth_id' => $xtreamAuth, 'watch_history_integration_id' => $integrationId]);
}
DB::table('tv_client_profiles')->insert(['user_id' => $userId, 'name' => 'Parity Default', 'is_default' => true, 'created_at' => $now, 'updated_at' => $now,
    'settings' => json_encode(['color_palette' => ['mode' => 'enforced', 'value' => 'oled'], 'epg_preview_delay_seconds' => ['mode' => 'default', 'value' => '8'],
        'hdr_enabled' => ['mode' => 'default', 'value' => 'off'], 'live_tv_layout' => ['mode' => 'bogus', 'value' => 'grid'], 'unknown' => ['mode' => 'default', 'value' => 1],
        'vod_player' => ['mode' => 'enforced', 'value' => 'vlc']])]);
$guestProfile = DB::table('tv_client_profiles')->insertGetId(['user_id' => $userId, 'name' => 'Guests / Kids', 'is_default' => false, 'created_at' => $now, 'updated_at' => $now,
    'settings' => json_encode(['default_start_page' => ['mode' => 'enforced', 'value' => 'liveTv'], 'background_audio' => ['mode' => 'default', 'value' => true]])]);
DB::table('playlist_auths')->where('id', $xtreamAuth)->update(['tv_client_profile_id' => $guestProfile]);
DB::table('tv_home_screens')->insert(['user_id' => $userId, 'playlist_id' => $withAuths->id, 'name' => 'Parity Home', 'mode' => 'enforced', 'created_at' => $now, 'updated_at' => $now,
    'sections' => json_encode([
        ['section' => 'movies', 'nav' => 'false', 'rows' => [['id' => 'row-1', 'kind' => 'category', 'title' => '  Picks é  ', 'params' => ['category_id' => 12], 'window' => ['from' => '2026-12-01', 'to' => '01-06']], ['kind' => 'default'], ['kind' => 'default']]],
        ['section' => 'sports', 'home' => 0, 'rows' => [['id' => 'row-2', 'kind' => 'sports_fixtures', 'title' => 'Games', 'params' => ['leagues' => ['nfl', 'nfl', 'nba', ''], 'range' => 'week', 'limit' => '99']]]],
        ['section' => 'live_tv', 'rows' => [['id' => 'row-3', 'kind' => 'category', 'title' => '', 'params' => ['category_id' => 1]], ['id' => 'row-4', 'kind' => 'sports_fixtures', 'title' => 'Wrong kind', 'params' => []]]],
        ['section' => 'movies', 'rows' => []],
        ['section' => 'nope'],
    ])]);
foreach (['Zeta HD', 'Alpha Transcode', 'Mid'] as $index => $name) {
    $profileIds[] = DB::table('stream_profiles')->insertGetId(['user_id' => $proxyUserId, 'name' => $name, 'description' => $index === 1 ? null : "{$name} profile",
        'format' => $index === 2 ? 'mkv' : 'ts', 'args' => '-c copy', 'created_at' => $now, 'updated_at' => $now]);
}
// TMDB dynamic groups on the standard playlist: two VOD groups (one with only a disabled
// member, so it isn't listed), a series group, and a disabled group
$vodIds = DB::table('channels')->where('playlist_id', 1)->where('is_vod', true)->orderBy('id')->limit(4)->pluck('id')->all();
$seriesIds = DB::table('series')->where('playlist_id', 1)->where('enabled', true)->orderBy('id')->limit(2)->pluck('id')->all();
$dynamic = fn (string $type, string $name, int $sort, bool $enabled = true) => DB::table('dynamic_groups')->insertGetId([
    'playlist_id' => 1, 'user_id' => $userId, 'type' => $type, 'source' => 'tmdb', 'name' => $name, 'sort_order' => $sort, 'enabled' => $enabled,
    'created_at' => $now, 'updated_at' => $now,
]);
$member = fn (int $groupId, string $type, int $itemId, int $position) => DB::table('dynamic_group_items')->insert([
    'dynamic_group_id' => $groupId, 'item_type' => $type, 'item_id' => $itemId, 'position' => $position,
]);
$popular = $dynamic('vod', 'Popular / Now', 2);
$member($popular, Channel::class, $vodIds[1], 1);
$member($popular, Channel::class, $vodIds[0], 0);
DB::table('channels')->where('id', $vodIds[3])->update(['enabled' => false]);
$member($dynamic('vod', 'Hidden', 1), Channel::class, $vodIds[3], 0);
$member($dynamic('series', 'Trending', 0), Series::class, $seriesIds[0], 0);
$member($dynamic('series', 'Off', 0, false), Series::class, $seriesIds[1], 0);

// Probe results on two live channels: a full TS probe (video bit rate derived from the
// container's) and an audio-only one
$liveIds = DB::table('channels')->where('playlist_id', 1)->where('is_vod', false)->where('enabled', true)->orderBy('id')->limit(2)->pluck('id')->all();
DB::table('channels')->where('id', $liveIds[0])->update(['stream_stats' => json_encode([
    ['stream' => ['codec_type' => 'video', 'codec_name' => 'h264', 'profile' => 'High', 'level' => 40, 'width' => 1920, 'height' => 1080,
        'bits_per_raw_sample' => '8', 'refs' => 1, 'avg_frame_rate' => '30000/1001']],
    ['stream' => ['codec_type' => 'audio', 'codec_name' => 'aac', 'channels' => 6, 'sample_rate' => '48000', 'bit_rate' => '192000', 'tags' => ['language' => 'eng']]],
    ['format' => ['bit_rate' => '5192000']],
])]);
DB::table('channels')->where('id', $liveIds[1])->update(['stream_stats' => json_encode([
    ['codec_type' => 'audio', 'codec_name' => 'mp3', 'channel_layout' => 'stereo', 'bit_rate' => 0],
])]);

$proxyAuth = $auth('proxied guest', 'proxied', 'guest', null);
DB::table('playlist_auths')->where('id', $proxyAuth)->update(['proxy_enabled' => true, 'proxy_profile_access' => 'selected', 'proxy_stream_profile_ids' => json_encode([(string) $profileIds[0], $profileIds[2]])]);
$assign($proxyAuth, 'playlist', $proxied->id);

// Xtream guide actions. Catch-up on a mapped channel and a linked one; channels at fixed ids
// (990001+): on the AED playlist, one per kind of AED profile (timed with padding and teams,
// dated with year snapping, past and far-off events, untimed through a group, the no-event
// fallback, none at all, ignored for a mapped channel without Override, an invalid pattern);
// on the standard playlist, one on the uncached EPG; on the logo-proxied playlist, a mapped
// one. A network on the network playlist with a day's schedule, and a disabled one.
$set($live[2], ['catchup' => 'default']);
$set($live[100], ['catchup_channel_id' => $live[6]]);
$template = (array) DB::table('channels')->where('id', $live[2])->first();
$fixed = function (int $id, int $playlistId, string $title, array $values = []) use ($template): void {
    DB::table('channels')->insert(array_merge($template, [
        'id' => $id, 'uuid' => "00000000-0000-4000-9300-000000{$id}", 'playlist_id' => $playlistId, 'source_id' => "fixed-{$id}",
        'enabled' => true, 'title' => $title, 'title_custom' => null, 'name' => "fixed {$id}", 'epg_channel_id' => null,
        'aed_profile_id' => null, 'catchup' => null, 'catchup_channel_id' => null, 'tvg_shift' => null,
    ], $values));
};
$profile = fn (array $values) => DB::table('aed_profiles')->insertGetId(array_merge(['name' => 'Parity AED '.count($values), 'user_id' => $userId, 'created_at' => $now, 'updated_at' => $now], $values));
$timed = $profile(['override' => true, 'title_regex' => '^(.+?) vs (.+?) @', 'team_delimiter' => ' vs ', 'time_regex' => '@ (\d{1,2}:\d{2}(?: [AP]M)?)',
    'time_format' => 'g:i A|H:i', 'source_timezone' => 'America/New_York', 'output_timezone' => 'UTC', 'title_format' => '{team1} at {team2} ({time})',
    'description_format' => 'Live: {title} on {channel}, {date}', 'pre_event_format' => 'Starts in {time_until}', 'post_event_format' => 'Ended: {title} {time}',
    'event_duration_minutes' => 150, 'logo_url' => 'https://logos.test/aed.png', 'category' => 'Sports']);
$dated = $profile(['title_regex' => '^Final', 'date_regex' => '(\d{2}/\d{2})', 'date_format' => 'd/m|m/d', 'time_regex' => '(\d{1,2}[:.]\d{2})', 'time_format' => 'H:i|H.i',
    'source_timezone' => 'Europe/London', 'output_timezone' => 'America/Chicago', 'title_format' => '{title} {date} {time}', 'pre_event_format' => 'In {time_until}: {title}',
    'event_duration_minutes' => 90]);
$untimed = $profile(['title_regex' => '^(\w+)', 'title_format' => '{title} Live', 'event_duration_minutes' => 240]);
$fallback = $profile(['title_regex' => '^ZZZ', 'no_event_format' => 'Nothing on {channel}', 'category' => 'Filler', 'logo_url' => '']);
$noEvent = $profile(['title_regex' => '^ZZZ']);
$invalid = $profile(['title_regex' => 'a/b(', 'no_event_format' => 'Broken {channel}']);
$aedGroup = (array) DB::table('groups')->where('id', $template['group_id'])->first();
unset($aedGroup['id']);
$aedGroupId = DB::table('groups')->insertGetId(array_merge($aedGroup, ['name' => 'AED Group', 'name_internal' => 'AED Group', 'playlist_id' => $aed->id, 'aed_profile_id' => $untimed]));
$fixed(990001, $aed->id, 'Bears vs Packers @ 8:30 PM', ['aed_profile_id' => $timed, 'epg_channel_id' => $epgChannelRows[0]->id]);
$fixed(990002, $aed->id, 'Final 02/12 18.00', ['aed_profile_id' => $dated]);
$fixed(990003, $aed->id, 'Final 30/11 09:00', ['aed_profile_id' => $dated, 'catchup' => 'default']);
$fixed(990004, $aed->id, 'Rugby Weekly', ['group_id' => $aedGroupId]);
$fixed(990005, $aed->id, 'Quiet One', ['aed_profile_id' => $fallback]);
$fixed(990006, $aed->id, 'Quiet Two', ['aed_profile_id' => $noEvent]);
$fixed(990007, $aed->id, 'Final 01/12 16:00', ['aed_profile_id' => $dated, 'epg_channel_id' => $epgChannelRows[0]->id]);
$fixed(990008, $aed->id, 'Broken Feed', ['aed_profile_id' => $invalid]);
$fixed(990009, $aed->id, 'Final 25/12 18:00', ['aed_profile_id' => $dated]);
$fixed(990010, 1, 'Uncached guide', ['epg_channel_id' => DB::table('epg_channels')->where('epg_id', $uncachedEpgId)->value('id')]);
$fixed(990011, $numbers->id, 'Proxied art', ['epg_channel_id' => $epgChannelRows[0]->id]);
$set($vod[5], ['movie_data' => json_encode(['info' => ['plot' => 'Movie plot']])]);
foreach ([[779, true], [780, false]] as [$id, $enabled]) {
    DB::table('networks')->insert([
        'id' => $id, 'name' => "Guide Network {$id}", 'enabled' => $enabled, 'user_id' => $userId, 'network_playlist_id' => $network->id,
        'uuid' => "00000000-0000-4000-9100-000000000{$id}", 'created_at' => $now, 'updated_at' => $now,
    ]);
}
foreach ([[-15, -13, 'Earlier today', 'Seen'], [-5, -3, 'Ended', null], [-1, 1, 'On now', ''], [1, 2, 'Next', 'Its own'], [2, 3, 'Movie', null, 'App\Models\Channel', $vod[5]],
    [3, 4, 'Missing', null, 'App\Models\Channel', 999999], [4, 5, 'Later', '0'], [5, 6, 'Late', null], [30, 31, 'Tomorrow', null]] as $slot) {
    [$from, $to, $title, $description] = $slot;
    DB::table('network_programmes')->insert([
        'network_id' => 779, 'title' => $title, 'description' => $description, 'start_time' => $local($from), 'end_time' => $local($to),
        'duration_seconds' => ($to - $from) * 3600, 'contentable_type' => $slot[4] ?? 'App\Models\Episode', 'contentable_id' => $slot[5] ?? $richEpisode,
        'created_at' => $now, 'updated_at' => $now,
    ]);
}

// Xtream viewers, progress and favorites. On the standard playlist: the owner's admin viewer,
// a profile and another login's viewer; the progress rows recently watched reads (a movie,
// one to relink by TMDB id, an orphan, a finished episode with an unstarted next one, one to
// relink by its series and numbers, live, AIOStreams, a recording); favorites.
$viewer = fn (string $ulid, string $name, bool $admin, ?int $authId = null) => DB::table('playlist_viewers')->insertGetId([
    'ulid' => $ulid, 'name' => $name, 'is_admin' => $admin, 'playlist_auth_id' => $authId, 'viewerable_type' => 'playlist', 'viewerable_id' => 1,
    'created_at' => $now, 'updated_at' => $now,
]);
$adminViewer = $viewer('01JQ0000000000000000000ADM', 'Owner', true);
$kidsViewer = $viewer('01JQ00000000000000000000KD', 'Kids', false);
$viewer('01JQ00000000000000000000GS', 'Guest Login', false, $xtreamAuth);
$set($vod[4], ['tmdb_id' => '4242', 'user_id' => $userId]);
$firstEpisodes = DB::table('episodes')->where('series_id', $series[0]->id)->orderBy('episode_num')->pluck('id')->all();
$progressRow = fn (int $viewerId, string $type, ?int $streamId, int $minutesAgo, array $values = []) => DB::table('viewer_watch_progress')->insert(array_merge([
    'playlist_viewer_id' => $viewerId, 'content_type' => $type, 'stream_id' => $streamId, 'position_seconds' => 0, 'completed' => false, 'watch_count' => 1,
    'last_watched_at' => $pinned->copy()->subMinutes($minutesAgo)->format('Y-m-d H:i:s'), 'created_at' => $now, 'updated_at' => $now,
], $values));
$progressRow($adminViewer, 'vod', $vod[0], 60, ['position_seconds' => 600, 'duration_seconds' => 3600]);
$progressRow($adminViewer, 'vod', 888888, 120, ['tmdb_id' => 4242, 'position_seconds' => 100]);
$progressRow($adminViewer, 'vod', 777777, 30);
$progressRow($adminViewer, 'episode', $firstEpisodes[0], 180, ['series_id' => $series[0]->id, 'season_number' => 1, 'episode_number' => 1, 'completed' => true, 'position_seconds' => 1500, 'duration_seconds' => 1500]);
$progressRow($adminViewer, 'episode', 666666, 240, ['series_id' => $series[1]->id, 'season_number' => 1, 'episode_number' => 2, 'position_seconds' => 50]);
$progressRow($adminViewer, 'live', $live[0], 300, ['watch_count' => 3]);
$progressRow($adminViewer, 'aiostreams', null, 360, ['aio_item_id' => 'tt1234567', 'title' => 'Addon Movie', 'duration_seconds' => 5400, 'year' => '2020', 'plot' => 'From an addon']);
$progressRow($adminViewer, 'dvr_recording', 1, 10, ['position_seconds' => 30]);
$progressRow($kidsViewer, 'vod', $vod[2], 15, ['position_seconds' => 5]);
foreach ([['live', $live[0], null, null], ['vod', $vod[0], 'tt0000001', '7000'], ['series', $series[0]->id, null, null]] as $index => [$type, $streamId, $imdb, $tmdb]) {
    DB::table('viewer_favorites')->insert([
        'playlist_viewer_id' => $adminViewer, 'content_type' => $type, 'stream_id' => $streamId, 'imdb_id' => $imdb, 'tmdb_id' => $tmdb,
        'favorited_at' => $pinned->copy()->subDays($index + 1)->format('Y-m-d H:i:s'), 'created_at' => $now, 'updated_at' => $now,
    ]);
}

// Managed library publishing on the Parity Emby integration: a managed root, a mapping of
// each source kind (all VOD, a VOD group, a custom playlist group by tag and by group name, a
// dynamic group, a series category, a series custom playlist group, a series dynamic group,
// an unknown kind), a managed one without its library yet, one cleaning up, a disabled one,
// one on a Jellyfin server, and two with revisions planned for the sync results (one asking
// for a refresh, one not). VOD failovers (enabled, disabled, live, another owner's), a TMDB id
// two channels share, two untitled-by-id channels with one folder, probes, an edition, and
// an episode failover.
$emby = DB::table('media_server_integrations')->where('name', 'Parity Emby')->value('id');
DB::table('media_server_integrations')->where('id', $emby)->update(['emby_managed_setup_root' => '/managed/root']);
$jellyfin = DB::table('media_server_integrations')->insertGetId(['name' => 'Parity Jellyfin', 'type' => 'jellyfin', 'user_id' => $userId, 'enabled' => true,
    'created_at' => $now, 'updated_at' => $now]);
DB::table('dynamic_groups')->whereIn('name', ['Popular / Now', 'Trending'])->update(['last_synced_at' => $now]);
$trending = DB::table('dynamic_groups')->where('name', 'Trending')->value('id');
$libraryMapping = fn (string $suffix, string $kind, string $identifier, string $label, string $collection, array $values = []) => DB::table('emby_library_mappings')->insert(array_merge([
    'uuid' => "0190f2c1-0000-7000-8000-0000000000{$suffix}", 'media_server_integration_id' => $emby, 'user_id' => $userId, 'enabled' => true,
    'source_kind' => $kind, 'source_identifier' => $identifier, 'source_label' => $label, 'target_library_id' => "lib-{$suffix}",
    'target_library_name' => "Parity {$label}", 'collection_type' => $collection, 'output_path' => "/managed/root/{$suffix}", 'is_managed' => false,
    'options' => json_encode(['naming' => ['style' => 'plain/v1'], 'refresh' => true]), 'status' => 'idle', 'created_at' => $now, 'updated_at' => $now,
], $values));
$libraryMapping('01', 'all', '*', 'All Movies', 'movies', ['options' => '[]']);
$libraryMapping('02', 'vod_group', (string) DB::table('channels')->where('id', $vod[0])->value('group_id'), 'Group Movies', 'movies');
$libraryMapping('03', 'custom_playlist_group', (string) $customPlaylistId, 'Custom First', 'movies');
$libraryMapping('04', 'custom_playlist_group', (string) $customPlaylistId, (string) DB::table('channels')->where('id', $vod[2])->value('group'), 'movies');
$libraryMapping('05', 'dynamic_group', (string) $popular, 'Popular', 'movies', ['status' => 'synced', 'status_summary' => 'Old']);
$libraryMapping('06', 'series_category', (string) $series[0]->category_id, 'Category Shows', 'tvshows');
$libraryMapping('07', 'custom_playlist_group', (string) $customPlaylistId, 'Custom Shows', 'tvshows');
$libraryMapping('08', 'dynamic_group', (string) $trending, 'Trending', 'tvshows', ['status' => 'drifted']);
$libraryMapping('09', 'channels', '1', 'Unknown Kind', 'movies');
$libraryMapping('10', 'all', '*', 'Managed Pending', 'tvshows', ['is_managed' => true, 'target_library_id' => null, 'last_planned_revision' => str_repeat('d', 64)]);
$libraryMapping('11', 'vod_group', '1', 'Cleaning Up', 'movies', ['status' => 'cleanup_pending']);
$libraryMapping('12', 'vod_group', '2', 'Disabled', 'movies', ['enabled' => false]);
$libraryMapping('13', 'vod_group', '3', 'On Jellyfin', 'movies', ['media_server_integration_id' => $jellyfin]);
$libraryMapping('14', 'vod_group', '999999', 'Sync Target', 'movies', ['last_planned_revision' => str_repeat('a', 64), 'options' => json_encode(['naming' => 'x'])]);
$libraryMapping('15', 'vod_group', '999998', 'Quiet Target', 'movies', ['last_planned_revision' => str_repeat('c', 64), 'options' => json_encode(['refresh' => false])]);
$failover = fn (int $channelId, int $failoverId, ?int $sort, int $owner = 1) => DB::table('channel_failovers')->insert([
    'user_id' => $owner, 'channel_id' => $channelId, 'channel_failover_id' => $failoverId, 'sort' => $sort, 'created_at' => $now, 'updated_at' => $now,
]);
$failover($vod[0], $vodIds[3], 0);
$failover($vod[0], $vod[1], 1);
$failover($vod[0], $liveIds[0], 2);
$failover($vod[1], $vod[0], 0);
if ($othersChannel = DB::table('channels')->where('user_id', '!=', $userId)->where('is_vod', true)->orderBy('id')->value('id')) {
    $failover($vod[0], $othersChannel, 3);
}
$probe = fn (int $height, string $transfer, string $codec, string $language) => json_encode([
    ['stream' => ['codec_type' => 'audio', 'codec_name' => 'eac3', 'tags' => ['language' => $language]]],
    ['stream' => ['codec_type' => 'video', 'codec_name' => $codec, 'height' => $height, 'color_transfer' => $transfer, 'r_frame_rate' => '24000/1001', 'duration' => 25.0]],
]);
$set($vod[10], ['tmdb_id' => '777001', 'stream_stats' => $probe(2160, 'smpte2084', 'hevc', 'eng')]);
$set($vod[11], ['tmdb_id' => null, 'info' => json_encode(['tmdb' => '777001', 'genre' => 'Drama, Uncategorized, Drama', 'original_title' => 'Lé Original']), 'stream_stats' => $probe(1080, 'bt709', 'h264', 'fra')]);
$set($vod[12], ['tmdb_id' => null, 'imdb_id' => null, 'title_custom' => 'Twin Title', 'year' => '2001', 'edition' => "Director's Cut"]);
$set($vod[13], ['tmdb_id' => null, 'imdb_id' => null, 'title_custom' => 'Twin Title', 'year' => '2001-05-01']);
DB::table('episode_failovers')->insert(['user_id' => $userId, 'episode_id' => $firstEpisodes[0], 'episode_failover_id' => $firstEpisodes[1], 'sort' => 0,
    'created_at' => $now, 'updated_at' => $now]);
DB::table('episodes')->where('id', $firstEpisodes[1])->update(['stream_stats' => $probe(720, '', 'h264', 'eng'), 'info' => json_encode(['tvdb_id' => 9001, 'plot' => 'Second'])]);

// Sports from the parity ESPN (api-tester app/espn.py): turned on, a guide naming the day's
// game on a mapped channel (a pre-game show, the game in a subtitle, an open-ended show),
// channels naming games in their titles (one through a sports AED profile), and the owner's
// admin viewer's follows (one of a league no provider offers)
foreach (['sports_espn_enabled' => 'true', 'sports_espn_api_url' => json_encode("{$provider}/espn")] as $name => $payload) {
    DB::table('settings')->updateOrInsert(['group' => 'general', 'name' => $name], ['payload' => $payload, 'locked' => false]);
}
$sportsEpgUuid = '00000000-0000-4000-9200-000000000003';
$sportsEpgId = DB::table('epgs')->insertGetId(['name' => 'Parity Sports', 'user_id' => $userId, 'uuid' => $sportsEpgUuid, ...$cachedEpg, 'created_at' => $now, 'updated_at' => $now]);
$sportsGuide = DB::table('epg_channels')->insertGetId(['name' => 'sports', 'channel_id' => 'sports.1', 'epg_id' => $sportsEpgId, 'user_id' => $userId,
    'created_at' => $now, 'updated_at' => $now]);
$kickoff = Carbon\Carbon::parse('2026-12-01T21:00:00Z')->getTimestamp();
$writeStore($sportsEpgUuid, [
    ['sports.1', $kickoff - 3600, $kickoff, ['title' => 'Pregame: Broncos at Chiefs']],
    ['sports.1', $kickoff, $kickoff + 10800, ['title' => 'NFL Football', 'subtitle' => 'Denver Broncos at Kansas City Chiefs']],
    ['sports.1', $kickoff + 10800, null, ['title' => 'Postgame']],
]);
$fixed(990201, 1, 'Sports One', ['epg_channel_id' => $sportsGuide]);
$fixed(990202, 1, 'NFL: Raiders @ Chargers');
$fixed(990203, 1, 'Premier League: Arsenal v Chelsea');
$sportsAed = $profile(['sports_matching' => true, 'sports_league_ids' => json_encode(['football/nfl']), 'output_timezone' => 'America/Denver',
    'title_regex' => '^ZZZ', 'event_duration_minutes' => 60]);
$fixed(990204, 1, 'NFL 12/01: Denver Broncos vs Kansas City Chiefs', ['aed_profile_id' => $sportsAed]);
foreach ([['football/nfl:12', 'football/nfl', '12', 'Chiefs', '2026-11-20 10:00:00'], ['baseball/nope:1', 'baseball/nope', '1', 'Gone', '2026-11-21 10:00:00']] as [$key, $league, $team, $name, $at]) {
    DB::table('viewer_sports_follows')->insert(['playlist_viewer_id' => $adminViewer, 'team_key' => $key, 'league_id' => $league, 'team_id' => $team,
        'name' => $name, 'followed_at' => $at, 'created_at' => $now, 'updated_at' => $now]);
}

// DVR on playlist 09 (its setting from above): series rules (the Playlist Auth's, one
// disabled, the owner's any-channel one), recordings in every status (the guest's and the
// owner's; two sharing a file and a missing file for the storage count; one with the same
// start as another for the paging tie-break), library items made from them, quotas, and guide
// programmes on the playlist's mapped channels (EPG 1) for the show search
$dvrSettingId = DB::table('dvr_settings')->where('playlist_id', $withAuths->id)->value('id');
DB::table('dvr_settings')->where('id', $dvrSettingId)->update(['dvr_output_format' => 'mkv', 'global_disk_quota_gb' => 10, 'max_concurrent_recordings' => 10]);
DB::table('playlist_auths')->where('id', $xtreamAuth)->update(['dvr_storage_quota_gb' => 5]);
$at = fn (float $hours): string => $pinned->copy()->addMinutes((int) round($hours * 60))->utc()->format('Y-m-d H:i:sP');
$wall = fn (float $hours): string => $pinned->copy()->addMinutes((int) round($hours * 60))->format('Y-m-d H:i:s');
$dvrRule = fn (array $row): int => DB::table('dvr_recording_rules')->insertGetId([
    'user_id' => $userId, 'dvr_setting_id' => $dvrSettingId, 'type' => 'series', 'enabled' => true, 'created_at' => $wall(-200), 'updated_at' => $wall(-100), ...$row,
]);
$newsRule = $dvrRule(['playlist_auth_id' => $xtreamAuth, 'series_title' => 'The News Hour (2019)', 'normalized_title' => 'news hour', 'channel_id' => 6059,
    'match_mode' => 'exact', 'series_mode' => 'new_flag', 'keep_last' => 3, 'priority' => 60, 'enable_comskip' => true, 'start_early_seconds' => -30, 'end_late_seconds' => 120]);
$dvrRule(['playlist_auth_id' => $xtreamAuth, 'series_title' => 'Old Show', 'normalized_title' => 'old show', 'enabled' => false, 'created_at' => $wall(-50)]);
$dvrRule(['playlist_auth_id' => $xtreamAuth, 'series_title' => 'News at Ten', 'normalized_title' => 'news at ten', 'channel_id' => 6082, 'enable_comskip' => false, 'created_at' => $wall(-300)]);
$cookingRule = $dvrRule(['series_title' => 'Cooking & Co', 'normalized_title' => 'cooking and co', 'created_at' => $wall(-200)]);
$manualRule = $dvrRule(['playlist_auth_id' => $xtreamAuth, 'type' => 'manual', 'series_title' => 'Manual', 'channel_id' => 6060, 'manual_start' => $at(5), 'manual_end' => $at(6)]);
$recording = function (int $n, array $row) use ($userId, $dvrSettingId, $now): int {
    return DB::table('dvr_recordings')->insertGetId([
        'uuid' => sprintf('00000000-0000-4000-9300-%012d', $n), 'user_id' => $userId, 'dvr_setting_id' => $dvrSettingId,
        'scheduled_end' => $row['scheduled_end'] ?? $row['scheduled_start'], 'created_at' => $now, 'updated_at' => $now, ...$row,
    ]);
};
$completed = $recording(1, ['playlist_auth_id' => $xtreamAuth, 'dvr_recording_rule_id' => $newsRule, 'channel_id' => 6071, 'status' => 'completed', 'title' => 'The News Hour',
    'subtitle' => 'Ep / 1', 'season' => 2, 'episode' => 5, 'scheduled_start' => $at(-30), 'scheduled_end' => $at(-29), 'actual_start' => $at(-30.02), 'actual_end' => $at(-29),
    'programme_start' => $at(-30), 'duration_seconds' => 3660, 'file_path' => 'dvr/news-hour.mkv', 'file_size_bytes' => 2147483648,
    'metadata' => json_encode(['tmdb' => ['id' => 42, 'rating' => 7.0], 'empty' => []]), 'epg_programme_data' => json_encode(['category' => 'News', 'icon' => null])]);
$recording(2, ['playlist_auth_id' => $xtreamAuth, 'channel_id' => 6059, 'status' => 'recording', 'title' => 'Live Now', 'scheduled_start' => $at(-1), 'scheduled_end' => $at(1),
    'actual_start' => $at(-0.75), 'proxy_network_id' => 'net-2']);
$recording(3, ['playlist_auth_id' => $xtreamAuth, 'channel_id' => 6082, 'status' => 'post_processing', 'title' => 'Wrapping Up', 'scheduled_start' => $at(-3), 'scheduled_end' => $at(-2),
    'actual_start' => $at(-3), 'actual_end' => $at(-2.5), 'proxy_network_id' => 'net-3']);
$recording(4, ['playlist_auth_id' => $xtreamAuth, 'channel_id' => 6060, 'status' => 'scheduled', 'title' => 'Tie A', 'scheduled_start' => $at(4), 'scheduled_end' => $at(5)]);
$recording(5, ['playlist_auth_id' => $xtreamAuth, 'dvr_recording_rule_id' => $manualRule, 'channel_id' => 6060, 'status' => 'scheduled', 'title' => 'Tie B', 'scheduled_start' => $at(4), 'scheduled_end' => $at(5)]);
$recording(6, ['playlist_auth_id' => $xtreamAuth, 'channel_id' => 6083, 'status' => 'post_processing', 'title' => 'No Proxy', 'scheduled_start' => $at(-6), 'actual_start' => $at(-6)]);
$recording(7, ['playlist_auth_id' => $xtreamAuth, 'status' => 'completed', 'title' => 'Shared File', 'scheduled_start' => $at(-40), 'file_path' => 'dvr/news-hour.mkv', 'file_size_bytes' => 1000]);
$recording(8, ['playlist_auth_id' => $xtreamAuth, 'status' => 'completed', 'title' => 'Missing File', 'scheduled_start' => $at(-50), 'file_path' => 'dvr/gone.mkv',
    'file_size_bytes' => 5000, 'file_missing_since' => $wall(-10)]);
$ownerCompleted = $recording(9, ['dvr_recording_rule_id' => $cookingRule, 'channel_id' => 6094, 'status' => 'completed', 'title' => 'Cooking & Co', 'scheduled_start' => $at(-20),
    'file_path' => 'dvr/cooking.ts', 'file_size_bytes' => 1073741824]);
$recording(10, ['status' => 'failed', 'title' => 'Broken', 'scheduled_start' => $at(-10), 'error_message' => 'ffmpeg exited 1']);
$recording(11, ['playlist_auth_id' => $xtreamAuth, 'status' => 'cancelled', 'title' => 'Cancelled', 'scheduled_start' => $at(-12), 'user_cancelled' => true]);
$recording(12, ['playlist_auth_id' => $xtreamAuth, 'status' => 'purged', 'title' => 'Purged', 'scheduled_start' => $at(-60), 'file_size_bytes' => 9000]);
DB::table('channels')->where('id', 6101)->update(['dvr_recording_id' => $completed, 'logo' => 'dvr-art/news-hour.jpg']);
DB::table('channels')->where('id', 6102)->update(['dvr_recording_id' => $ownerCompleted, 'logo' => 'https://img.test/cooking.jpg']);
// DVR library items to delete with their recordings (disabled, so no listing shows them): a
// one-episode series that goes with its episode (and its tag), and a two-season series that
// keeps going but loses the season its episode emptied
$dvrLibrary = function (string $name, array $seasons) use ($userId, $withAuths, $now): array {
    $seriesId = DB::table('series')->insertGetId(['name' => $name, 'import_batch_no' => 'dvr', 'user_id' => $userId, 'playlist_id' => $withAuths->id,
        'enabled' => false, 'created_at' => $now, 'updated_at' => $now]);
    $episodes = [];
    foreach ($seasons as $number => $episodeIds) {
        $seasonId = DB::table('seasons')->insertGetId(['name' => "Season {$number}", 'season_number' => $number, 'import_batch_no' => 'dvr', 'user_id' => $userId,
            'playlist_id' => $withAuths->id, 'series_id' => $seriesId, 'created_at' => $now, 'updated_at' => $now]);
        foreach ($episodeIds as $episodeId) {
            DB::table('episodes')->insert(['id' => $episodeId, 'title' => "{$name} {$episodeId}", 'import_batch_no' => 'dvr', 'user_id' => $userId,
                'playlist_id' => $withAuths->id, 'series_id' => $seriesId, 'season_id' => $seasonId, 'episode_num' => 1, 'season' => $number,
                'container_extension' => 'mkv', 'enabled' => false, 'created_at' => $now, 'updated_at' => $now]);
            $episodes[] = $episodeId;
        }
    }

    return [$seriesId, $episodes];
};
[$dvrSingleSeries] = $dvrLibrary('DVR Single', [1 => [996101]]);
$dvrLibrary('DVR Seasons', [1 => [996102], 2 => [996103]]);
DB::table('taggables')->insert(['tag_id' => $tag('DVR Single Tag', 'parity-dvr', 1), 'taggable_type' => Series::class, 'taggable_id' => $dvrSingleSeries]);
foreach ([[14, 996101, 'DVR Single'], [15, 996102, 'DVR Seasons']] as [$n, $episodeId, $title]) {
    $recordingId = $recording($n, ['playlist_auth_id' => $xtreamAuth, 'status' => 'completed', 'title' => $title, 'scheduled_start' => $at(-70 - $n),
        'file_path' => "dvr/library/{$title}/episode.mkv", 'file_size_bytes' => 1000]);
    DB::table('episodes')->where('id', $episodeId)->update(['dvr_recording_id' => $recordingId]);
}
$guide = fn (string $channel, float $start, ?float $end, string $title, array $extra = []) => DB::table('epg_programmes')->insert([
    'epg_id' => 1, 'epg_channel_id' => $channel, 'title' => $title, 'start_time' => $wall($start), 'end_time' => $end === null ? null : $wall($end),
    'created_at' => $now, 'updated_at' => $now, ...$extra,
]);
$guide('epg.71', 3, 4, 'The News Hour', ['subtitle' => 'Tonight', 'season' => 2, 'episode' => 6, 'description' => 'Héadlines']);
$guide('epg.923', 1.5, 2.5, 'The News Hour');
$guide('epg.71', -22, -21, 'the news hour (2019)');
$guide('epg.71', -0.5, 0.5, 'News at Ten');
$guide('epg.71', -0.25, 0.75, 'News at Ten', ['subtitle' => 'Correction']);
$guide('epg.1704', -1, 1, 'NEWS AT TEN!');
$guide('epg.142', -30, 1, 'News Marathon');
$guide('epg.142', -30, -25, 'News Marathon Old');
$guide('epg.142', -2, null, 'Breaking News');
$guide('epg.2556', 6, 7, 'Newsroom US 2019');
$guide('epg.2556', 8, 9, 'Cooking & Co News');
$guide('epg.1775', 2, 3, 'The News Hour');
$guide('epg.9999', 2, 3, 'News Unmapped');

// Stream routes (XtreamStreamController): provider profiles on the proxied playlist and
// Redirect-mode ones (counted locally) on the redirect playlist, with a guest login each;
// transcoding profiles as the proxied playlist's VOD default and on one channel; fixed
// channels (995001+) for catchup, headers, DVR reuse, capacity failovers and networks; and a
// series with an episode on the proxied playlist
DB::table('playlists')->where('id', $proxied->id)->update(['default_auth_mode' => 'uuid', 'vod_stream_profile_id' => $profileIds[2]]);
DB::table('playlists')->where('id', $redirect->id)->update(['profiles_redirect_poll_provider' => false, 'xtream' => true,
    'xtream_config' => json_encode(['url' => 'http://127.0.0.1:18780', 'username' => 'parity', 'password' => 'base', 'output' => 'ts'])]);
$providerProfile = fn (int $playlistId, int $owner, string $name, string $username, string $password, int $max, int $priority, bool $primary) => DB::table('playlist_profiles')->insertGetId([
    'playlist_id' => $playlistId, 'user_id' => $owner, 'name' => $name, 'username' => $username, 'password' => $password, 'max_streams' => $max,
    'priority' => $priority, 'enabled' => true, 'is_primary' => $primary, 'created_at' => $now, 'updated_at' => $now,
]);
$providerProfile($proxied->id, $proxyUserId, 'Primary', 'parity', 'base', 5, 0, true);
$providerProfile($proxied->id, $proxyUserId, 'Second', 'second', 'pass 2', 1, 1, false);
$providerProfile($redirect->id, 1, 'R1', 'parity', 'base', 1, 0, true);
$providerProfile($redirect->id, 1, 'R2', 'r2', 'pw2', 1, 1, false);
foreach (['first', 'second', 'third'] as $viewer) {
    $assign($auth("redirect {$viewer}", "redirect-{$viewer}", 'pw', null), 'playlist', $redirect->id);
}
$streamUrl = fn (string $kind, int $id, string $ext) => "http://127.0.0.1:18780/{$kind}/parity/base/{$id}.{$ext}";
$fixed(995001, $proxied->id, 'Proxy Live', ['url' => $streamUrl('live', 995001, 'ts'), 'catchup' => 'default', 'user_id' => $proxyUserId]);
$fixed(995002, $proxied->id, 'Proxy Movie', ['url' => $streamUrl('movie', 995002, 'mkv'), 'is_vod' => true, 'user_id' => $proxyUserId]);
$fixed(995003, $proxied->id, 'Proxy Headers', ['url' => $streamUrl('live', 995003, 'm3u8'), 'user_id' => $proxyUserId,
    'extvlcopt' => json_encode([['key' => 'http-user-agent', 'value' => 'VLC/3.0'], ['key' => 'http-referrer', 'value' => 'https://ref.test/'], ['key' => 'http-origin', 'value' => '']]),
    'kodidrop' => json_encode([['key' => 'inputstream.adaptive.stream_headers', 'value' => 'Cookie=a%3Db&amp;User-Agent=Kodi/21']])]);
$fixed(995004, $proxied->id, 'Proxy Transcode', ['url' => $streamUrl('live', 995004, 'ts'), 'stream_profile_id' => $profileIds[0], 'user_id' => $proxyUserId]);
$fixed(995005, $proxied->id, 'Proxy Recording', ['url' => $streamUrl('live', 995005, 'ts'), 'user_id' => $proxyUserId]);
$fixed(995010, $withAuths->id, 'Shift Catchup', ['url' => 'http://cdn.test/hls/995010/index.m3u8', 'catchup' => 'shift']);
$fixed(995011, $withAuths->id, 'Plain Live', ['url' => $streamUrl('live', 995011, 'ts')]);
$fixed(995012, $withAuths->id, 'Linked Catchup', ['url' => $streamUrl('live', 995012, 'ts'), 'catchup_channel_id' => 995011]);
DB::table('channels')->where('id', 995011)->update(['catchup' => 'xc']);
$fixed(995020, $redirect->id, 'Redirect Live', ['url' => $streamUrl('live', 995020, 'ts')]);
$limited = $copy('00000000-0000-4000-9000-000000000026', ['enable_proxy' => true, 'available_streams' => 1, 'default_auth_mode' => 'uuid'], 100000, $proxyUserId);
$fixed(995030, $limited->id, 'Limited One', ['url' => $streamUrl('live', 995030, 'ts'), 'user_id' => $proxyUserId]);
$fixed(995031, $limited->id, 'Limited Two', ['url' => $streamUrl('live', 995031, 'ts'), 'user_id' => $proxyUserId]);
$fixed(995032, $limited->id, 'Limited Backup', ['url' => $streamUrl('live', 995032, 'ts'), 'user_id' => $proxyUserId]);
$fixed(995033, $proxied->id, 'Unlimited Backup', ['url' => $streamUrl('live', 995033, 'ts'), 'user_id' => $proxyUserId]);
$fixed(995034, $limited->id, 'Limited Three', ['url' => $streamUrl('live', 995034, 'ts'), 'user_id' => $proxyUserId]);
foreach ([[995031, 995032, 0], [995031, 995033, 1]] as [$master, $backup, $sort]) {
    DB::table('channel_failovers')->insert(['user_id' => $proxyUserId, 'channel_id' => $master, 'channel_failover_id' => $backup, 'sort' => $sort, 'created_at' => $now, 'updated_at' => $now]);
}
$fixed(995040, $network->id, 'Network Off', ['network_id' => $networkIds[0]]);
$fixed(995041, $network->id, 'Network On', ['network_id' => $networkIds[1]]);
$recording(13, ['channel_id' => 995005, 'status' => 'recording', 'title' => 'Proxy Recording', 'scheduled_start' => $at(-1), 'scheduled_end' => $at(1),
    'actual_start' => $at(-1), 'proxy_network_id' => 'net-13']);
$proxySeries = DB::table('series')->insertGetId(['name' => 'Proxy Series', 'import_batch_no' => 'parity', 'user_id' => $proxyUserId, 'playlist_id' => $proxied->id,
    'enabled' => true, 'created_at' => $now, 'updated_at' => $now]);
$proxySeason = DB::table('seasons')->insertGetId(['name' => 'Season 1', 'import_batch_no' => 'parity', 'user_id' => $proxyUserId, 'playlist_id' => $proxied->id,
    'series_id' => $proxySeries, 'season_number' => 1, 'created_at' => $now, 'updated_at' => $now]);
DB::table('episodes')->insert(['id' => 996001, 'title' => 'Proxy Episode', 'import_batch_no' => 'parity', 'user_id' => $proxyUserId, 'playlist_id' => $proxied->id,
    'series_id' => $proxySeries, 'season_id' => $proxySeason, 'episode_num' => 1, 'season' => 1, 'container_extension' => 'mkv',
    'url' => $streamUrl('series', 996001, 'm3u8'), 'enabled' => true, 'created_at' => $now, 'updated_at' => $now]);
$standardSeason = DB::table('seasons')->where('series_id', $series[0]->id)->orderBy('id')->first();
DB::table('episodes')->insert(['id' => 996002, 'title' => 'Plain Episode', 'import_batch_no' => 'parity', 'user_id' => $userId, 'playlist_id' => 1,
    'series_id' => $series[0]->id, 'season_id' => $standardSeason->id, 'episode_num' => 9, 'season' => 1, 'container_extension' => 'mkv',
    'url' => $streamUrl('series', 996002, 'mkv'), 'enabled' => true, 'created_at' => $now, 'updated_at' => $now]);

// The m3u-proxy callbacks: watch history and a fail condition on, and recordings for the DVR
// callback (recording, a manual rule's scheduled one, a completed one)
foreach (['proxy_track_watch_history' => 'true', 'failover_fail_conditions_enabled' => 'true',
    'failover_fail_conditions' => json_encode(['502']), 'failover_fail_conditions_timeout' => '5'] as $name => $payload) {
    DB::table('settings')->updateOrInsert(['group' => 'general', 'name' => $name], ['payload' => $payload, 'locked' => false]);
}
$recording(20, ['id' => 990020, 'channel_id' => 6059, 'status' => 'recording', 'title' => 'Callback Live', 'scheduled_start' => $at(-1), 'scheduled_end' => $at(1),
    'actual_start' => $at(-1), 'proxy_network_id' => 'net-20']);
$recording(21, ['id' => 990021, 'channel_id' => 6060, 'dvr_recording_rule_id' => $manualRule, 'status' => 'scheduled', 'title' => 'Callback Manual',
    'scheduled_start' => $at(5), 'scheduled_end' => $at(6), 'proxy_network_id' => 'net-21']);
$recording(22, ['id' => 990022, 'channel_id' => 6071, 'status' => 'completed', 'title' => 'Callback Done', 'scheduled_start' => $at(-9), 'scheduled_end' => $at(-8),
    'actual_end' => $at(-8)]);

// The artwork routes: planted logo proxy caches (a small PNG, a wide JPEG to downscale), a
// media server whose images the provider serves (app/main.py /Items/{id}/Images), a disabled
// one, and a planted media server image
DB::table('settings')->updateOrInsert(['group' => 'general', 'name' => 'logo_repository_enabled'], ['payload' => 'true', 'locked' => false]);
$logoDir = "{$disk}/cached-logos";
@mkdir($logoDir, 0755, true);
$plantLogo = function (string $url, string $bytes, string $extension, string $contentType) use ($logoDir, $pinned): void {
    $base = 'logo_'.md5($url);
    file_put_contents("{$logoDir}/{$base}.{$extension}", $bytes);
    file_put_contents("{$logoDir}/{$base}.meta.json", json_encode(['file' => "cached-logos/{$base}.{$extension}", 'extension' => $extension,
        'content_type' => $contentType, 'cached_at' => $pinned->format(DATE_ATOM)], JSON_UNESCAPED_SLASHES));
};
$canvas = function (int $width, int $height): GdImage {
    $image = imagecreatetruecolor($width, $height);
    for ($x = 0; $x < $width; $x += 40) {
        imagefilledrectangle($image, $x, 0, $x + 19, $height - 1, imagecolorallocate($image, ($x * 7) % 256, 90, 160));
    }

    return $image;
};
ob_start();
imagepng($canvas(64, 32));
$plantLogo('https://logos.parity.test/small.png', (string) ob_get_clean(), 'png', 'image/png');
ob_start();
imagejpeg($canvas(1200, 600), null, 90);
$plantLogo('https://logos.parity.test/big.jpg', (string) ob_get_clean(), 'jpg', 'image/jpeg');
$providerParts = parse_url($provider);
DB::table('media_server_integrations')->insert(['id' => 990100, 'name' => 'Parity Images', 'type' => 'emby', 'user_id' => $userId, 'enabled' => true,
    'host' => $providerParts['host'], 'port' => $providerParts['port'], 'ssl' => false, 'api_key' => 'parity-images', 'created_at' => $now, 'updated_at' => $now]);
DB::table('media_server_integrations')->insert(['id' => 990101, 'name' => 'Parity Images Off', 'type' => 'emby', 'user_id' => $userId, 'enabled' => false,
    'host' => $providerParts['host'], 'port' => $providerParts['port'], 'ssl' => false, 'api_key' => 'parity-images', 'created_at' => $now, 'updated_at' => $now]);
ob_start();
imagepng($canvas(300, 450));
$plantLogo('media-server://990100/cached/Primary', (string) ob_get_clean(), 'png', 'image/png');

// Short URLs (forwarding the query, a used single-use one, a deactivated one, one with a
// query of its own) and cached VOD files (a completed one on the local disk, one still
// downloading) with caching on
$shortUrl = fn (array $row) => DB::table('short_urls')->insertGetId([
    'default_short_url' => 'http://editor.test:36400/s/'.$row['url_key'], 'single_use' => false, 'track_visits' => false,
    'redirect_status_code' => 301, 'forward_query_params' => true, 'activated_at' => '2020-01-01 00:00:00', 'created_at' => $now, 'updated_at' => $now, ...$row,
]);
$shortUrl(['url_key' => 'parity1', 'destination_url' => 'http://editor.test:36400/00000000-0000-4000-9000-000000000001/playlist.m3u']);
$usedShortUrl = $shortUrl(['url_key' => 'parity2', 'destination_url' => 'http://editor.test:36400/used', 'single_use' => true]);
DB::table('short_url_visits')->insert(['short_url_id' => $usedShortUrl, 'visited_at' => $now, 'created_at' => $now, 'updated_at' => $now]);
$shortUrl(['url_key' => 'parity3', 'destination_url' => 'http://editor.test:36400/gone', 'deactivated_at' => '2020-01-01 00:00:00']);
$shortUrl(['url_key' => 'parity4', 'destination_url' => 'https://user:pw@other.test:8443/base/?a=1#frag', 'redirect_status_code' => 302,
    'forward_query_params' => false]);
DB::table('settings')->updateOrInsert(['group' => 'general', 'name' => 'enable_cache'], ['payload' => 'true', 'locked' => false]);
@mkdir("{$disk}/cache/parity", 0755, true);
file_put_contents("{$disk}/cache/parity/one.mp4", str_repeat('0123456789', 100));
foreach ([[1, 'completed', 'cache/parity/one.mp4'], [2, 'downloading', 'cache/parity/two.mp4']] as [$n, $status, $path]) {
    DB::table('cached_content_files')->insert([
        'uuid' => sprintf('00000000-0000-4000-9400-%012d', $n), 'user_id' => $userId, 'playlist_id' => $withAuths->id, 'cacheable_type' => 'channel',
        'cacheable_id' => 995010 + $n, 'content_type' => 'movie', 'content_fingerprint' => "parity-{$n}", 'status' => $status, 'disk' => 'local',
        'file_path' => $path, 'failure_count' => 0, 'source' => 'manual', 'created_at' => $now, 'updated_at' => $now,
    ]);
}
// A movie with a completed cached copy, keyed by its class as the editor stores it: playback
// redirects to the copy
$fixed(995006, $proxied->id, 'Cached Movie', ['url' => $streamUrl('movie', 995006, 'mkv'), 'is_vod' => true, 'user_id' => $proxyUserId]);
DB::table('cached_content_files')->insert([
    'uuid' => '00000000-0000-4000-9400-000000000003', 'user_id' => $proxyUserId, 'playlist_id' => $proxied->id, 'cacheable_type' => 'App\\Models\\Channel',
    'cacheable_id' => 995006, 'content_type' => 'movie', 'content_fingerprint' => 'parity-3', 'status' => 'completed', 'disk' => 'local',
    'file_path' => 'cache/parity/one.mp4', 'failure_count' => 0, 'source' => 'manual', 'created_at' => $now, 'updated_at' => $now,
]);

// DVR streams: the completed recording's file and commercial cuts on the DVR disk (each
// server's DVR_STORAGE_PATH is its copy of dvr-disk/), and a recording whose broadcast the
// proxy no longer has
@mkdir("{$disk}/dvr-disk/dvr", 0755, true);
file_put_contents("{$disk}/dvr-disk/dvr/news-hour.mkv", str_repeat('news', 500));
file_put_contents("{$disk}/dvr-disk/dvr/news-hour.edl", "0.00\t30.50\t0\n\n61\t90\t3\n120.25 180 0\nbroken line\n");
$recording(24, ['playlist_auth_id' => $xtreamAuth, 'channel_id' => 6071, 'status' => 'completed', 'title' => 'Kept Recording', 'scheduled_start' => $at(-30),
    'scheduled_end' => $at(-29), 'actual_end' => $at(-29), 'file_path' => 'dvr/news-hour.mkv']);
$recording(23, ['playlist_auth_id' => $xtreamAuth, 'channel_id' => 6059, 'status' => 'recording', 'title' => 'Gone Broadcast', 'scheduled_start' => $at(-1),
    'scheduled_end' => $at(1), 'actual_start' => $at(-1), 'proxy_network_id' => 'gone-23']);

// The TV app's API, on a playlist nothing else touches: its owner's notification, an
// admin-only one, one read already, a broadcast one, its guest's own, and a revoked device
$tvPlaylist = $copy('00000000-0000-4000-9000-000000000027', ['default_auth_mode' => 'uuid'], 500);
$tvGuest = $auth('tv guest', 'tvguest', 'tv pass', null);
$assign($tvGuest, 'playlist', $tvPlaylist->id);
DB::table('playlist_auths')->where('id', $tvGuest)->update(['dvr_enabled' => true]);
foreach ([
    [1, null, false, null, 'dvr', 'Owner Notice', -60],
    [2, null, true, null, 'system', 'Admin Notice', -50],
    [3, null, false, '2026-12-01 06:00:00', 'dvr', 'Read Notice', -40],
    [4, $tvGuest, false, null, 'requests', 'Guest Notice', -30],
    [5, $tvGuest, false, null, 'dvr', 'Second Guest Notice', -20],
] as [$n, $authId, $adminOnly, $readAt, $channel, $title, $minutes]) {
    DB::table('tv_notifications')->insert([
        'id' => sprintf('00000000-0000-4000-9500-%012d', $n), 'notifiable_type' => 'playlist', 'notifiable_id' => $tvPlaylist->id,
        'channel' => $channel, 'admin_only' => $adminOnly, 'status' => 'info', 'title' => $title, 'body' => "{$title} body",
        'read_at' => $readAt, 'playlist_auth_id' => $authId, 'metadata' => json_encode(['n' => $n]),
        'created_at' => date('Y-m-d H:i:s', strtotime("2026-12-01 07:00:00 {$minutes} minutes")), 'updated_at' => $now,
    ]);
}
DB::table('tv_notifications')->where('id', '00000000-0000-4000-9500-000000000004')->update(['playlist_auth_id' => null]);
DB::table('tv_devices')->insert(['device_id' => 'revoked-tv', 'notifiable_type' => 'playlist', 'notifiable_id' => $tvPlaylist->id,
    'revoked_at' => '2026-11-01 00:00:00', 'created_at' => $now, 'updated_at' => $now]);

// Device pairing: a pending code (polled twice, the second too soon), one polled long ago, an
// expired one, a denied one, approvals granting two logins, the legacy single login, a missing
// login, and one already handed out
$deviceAuth = fn (string $code, string $status, string $expires, array $values = []) => DB::table('device_authorizations')->insert([
    'device_code' => $code, 'user_code' => strtoupper(substr(md5($code), 0, 4)).'-'.strtoupper(substr(md5($code), 4, 4)), 'status' => $status,
    'expires_at' => $expires, 'created_at' => $now, 'updated_at' => $now, ...$values,
]);
$deviceAuth('device-pending', 'pending', '2026-12-02 23:00:00');
$deviceAuth('device-polled', 'pending', '2026-12-02 23:00:00', ['last_polled_at' => '2026-11-30 10:00:00', 'poll_attempts' => 3, 'interval_seconds' => 10]);
$deviceAuth('device-expired', 'pending', '2026-11-01 00:00:00');
$deviceAuth('device-denied', 'denied', '2026-12-02 23:00:00');
$deviceAuth('device-approved', 'approved', '2026-12-02 23:00:00', ['playlist_auth_id' => $tvGuest, 'playlist_auth_ids' => json_encode([(string) $tvGuest, $xtreamAuth, $tvGuest])]);
$deviceAuth('device-legacy', 'approved', '2026-12-02 23:00:00', ['playlist_auth_id' => $xtreamAuth]);
$deviceAuth('device-missing', 'approved', '2026-12-02 23:00:00', ['playlist_auth_ids' => json_encode([999999])]);
$deviceAuth('device-consumed', 'approved', '2026-12-02 23:00:00', ['playlist_auth_id' => $xtreamAuth, 'consumed_at' => '2026-11-30 10:00:00']);

// Arr webhooks: secrets for the Beta Radarr and Alpha Sonarr servers, and a monitored movie a
// grab replaces
DB::table('arr_integrations')->where('id', $arr['Beta Radarr'])->update(['webhook_secret' => 'parity-radarr-hook']);
DB::table('arr_integrations')->where('id', $arr['Alpha Sonarr'])->update(['webhook_secret' => 'parity-sonarr-hook']);
DB::table('arr_queue_events')->insert(['arr_integration_id' => $arr['Beta Radarr'], 'user_id' => $userId, 'external_id' => '3001', 'title' => 'Monitored Movie',
    'event_type' => 'MovieAdded', 'status' => 'monitored', 'size' => 0, 'progress' => 0, 'last_event_at' => $now, 'created_at' => $now, 'updated_at' => $now]);

// The Dispatcharr API: a small playlist of hand-made channels (probe stats, sub-channel and
// zero numbers, numeric and other provider ids, a disabled channel, an ungrouped one, movies
// enabled and not), and a custom playlist of some of them whose tags are attached to it (one
// carried by no channel, one carried only by the disabled one)
$dispatcharr = $copy('00000000-0000-4000-9000-000000000029', [], 100000);
[$groupA, $groupB] = DB::table('groups')->where('playlist_id', $dispatcharr->id)->where('type', 'live')->orderBy('id')->limit(2)->pluck('id')->all();
$liveRow = (array) DB::table('channels')->where('id', $liveIds[0])->first();
$vodRow = (array) DB::table('channels')->where('playlist_id', 1)->where('is_vod', true)->orderBy('id')->first();
unset($liveRow['id'], $vodRow['id']);
$dispatcharrChannel = fn (array $row, int $n, array $values) => DB::table('channels')->insertGetId([...$row, 'playlist_id' => $dispatcharr->id,
    'uuid' => sprintf('00000000-0000-4000-9600-%012d', $n), 'catchup_channel_id' => null, 'enabled' => true, ...$values]);
$dc = [
    1 => $dispatcharrChannel($liveRow, 1, ['channel' => 7, 'channel_minor' => null, 'group_id' => $groupA, 'source_id' => '9101', 'name_custom' => 'Custom Seven']),
    2 => $dispatcharrChannel($liveRow, 2, ['channel' => 5, 'channel_minor' => 1, 'group_id' => $groupA, 'source_id' => 'abc', 'name_custom' => null, 'name' => 'Five One',
        'stream_stats' => json_encode([['codec_type' => 'audio', 'codec_name' => 'mp3', 'channel_layout' => 'stereo', 'bit_rate' => 0]])]),
    3 => $dispatcharrChannel($liveRow, 3, ['channel' => 5, 'channel_minor' => null, 'group_id' => $groupB, 'source_id' => null, 'stream_id' => 'stream-3', 'name_custom' => null, 'name' => 'Five', 'stream_stats' => null]),
    4 => $dispatcharrChannel($liveRow, 4, ['channel' => 0, 'channel_minor' => 2, 'group_id' => $groupB, 'source_id' => null, 'stream_id' => null, 'name_custom' => null, 'name' => 'Zero', 'stream_stats' => null]),
    5 => $dispatcharrChannel($liveRow, 5, ['channel' => 3, 'group_id' => $groupB, 'enabled' => false, 'source_id' => '9105', 'name_custom' => 'Off']),
    6 => $dispatcharrChannel($liveRow, 6, ['channel' => 12, 'channel_minor' => 10, 'group_id' => null, 'source_id' => '12.5', 'name_custom' => 'Ungrouped']),
    7 => $dispatcharrChannel($vodRow, 7, ['source_id' => '9201', 'name_custom' => 'Dispatch Movie']),
    8 => $dispatcharrChannel($vodRow, 8, ['source_id' => '9202', 'enabled' => false]),
];
$dispatcharrCustom = DB::table('custom_playlists')->insertGetId([
    'name' => 'Parity Dispatcharr', 'uuid' => '00000000-0000-4000-9000-000000000028', 'user_id' => $userId, 'created_at' => $now, 'updated_at' => $now,
]);
$customType = '00000000-0000-4000-9000-000000000028';
[$tagB, $tagA, $tagEmpty, $tagOff] = [$tag('Dispatch B', $customType, 2), $tag('Dispatch A', $customType, 1), $tag('Dispatch Empty', $customType, 0), $tag('Dispatch Off', $customType, 3)];
foreach ([$tagB, $tagA, $tagEmpty, $tagOff] as $tagId) {
    DB::table('taggables')->insert(['tag_id' => $tagId, 'taggable_type' => 'custom_playlist', 'taggable_id' => $dispatcharrCustom]);
}
foreach ([[1, $tagB], [2, $tagA], [3, $tagB], [5, $tagOff], [6, null], [7, $tagA]] as [$n, $tagId]) {
    DB::table('channel_custom_playlist')->insert(['channel_id' => $dc[$n], 'custom_playlist_id' => $dispatcharrCustom]);
    if ($tagId) {
        DB::table('taggables')->insert(['tag_id' => $tagId, 'taggable_type' => Channel::class, 'taggable_id' => $dc[$n]]);
    }
}

// The Dispatcharr-style DVR API: Sanctum tokens for the owner (every ability, view only,
// expired, one a playlist holds), one for a user without DVR, and recordings at fixed ids on
// playlist 09's setting (a completed one with its file and artwork, a live one, scheduled
// ones to stop, extend and remove, a failed one, a stopped one)
$personalToken = fn (int $id, string $type, int $owner, string $secret, array $abilities, ?string $expires = null) => DB::table('personal_access_tokens')->insert([
    'id' => $id, 'tokenable_type' => $type, 'tokenable_id' => $owner, 'name' => "parity {$id}", 'token' => hash('sha256', $secret),
    'abilities' => json_encode($abilities), 'expires_at' => $expires, 'created_at' => $now, 'updated_at' => $now,
]);
$personalToken(9001, 'App\\Models\\User', $userId, 'parity-dvr-all', ['*']);
$personalToken(9002, 'App\\Models\\User', $userId, 'parity-dvr-view', ['view']);
$personalToken(9003, 'App\\Models\\User', $userId, 'parity-dvr-expired', ['*'], '2026-11-01 00:00:00');
$personalToken(9004, 'App\\Models\\Playlist', $userId, 'parity-dvr-playlist', ['*']);
$personalToken(9005, 'App\\Models\\User', $proxyUserId, 'parity-dvr-other', ['*']);
$recording(41, ['id' => 995541, 'channel_id' => 6071, 'status' => 'completed', 'title' => 'API Done', 'subtitle' => 'Part 1', 'description' => 'Done once',
    'season' => 1, 'episode' => 2, 'scheduled_start' => $at(-5), 'scheduled_end' => $at(-4), 'programme_start' => $at(-4.9), 'programme_end' => $at(-4.1),
    'actual_start' => $at(-5), 'actual_end' => $at(-4), 'file_path' => 'dvr/news-hour.mkv', 'file_size_bytes' => 2000,
    'metadata' => json_encode(['tmdb' => ['poster_url' => 'https://img.test/api-done.jpg']]), 'epg_programme_data' => json_encode(['epg_channel_id' => 'epg.71', 'rating' => 'TV-PG'])]);
$recording(42, ['id' => 995542, 'channel_id' => 6059, 'status' => 'recording', 'title' => 'API Live', 'scheduled_start' => $at(-1), 'scheduled_end' => $at(1),
    'actual_start' => $at(-1), 'proxy_network_id' => 'net-2', 'epg_programme_data' => json_encode(['icon' => 'https://img.test/live-icon.png'])]);
$recording(43, ['id' => 995543, 'channel_id' => 6060, 'status' => 'scheduled', 'title' => 'API Stop', 'scheduled_start' => $at(10), 'scheduled_end' => $at(11)]);
$recording(44, ['id' => 995544, 'channel_id' => 6060, 'status' => 'scheduled', 'title' => 'API Extend', 'scheduled_start' => $at(12), 'scheduled_end' => $at(13)]);
$recording(45, ['id' => 995545, 'channel_id' => 6082, 'status' => 'scheduled', 'title' => 'API Bulk', 'normalized_title' => 'api bulk', 'scheduled_start' => $at(14), 'scheduled_end' => $at(15)]);
$recording(46, ['id' => 995546, 'status' => 'failed', 'title' => 'API Failed', 'error_message' => 'boom', 'scheduled_start' => $at(-8)]);
$recording(47, ['id' => 995547, 'status' => 'completed', 'user_cancelled' => true, 'title' => 'API Stopped', 'scheduled_start' => $at(-9)]);

// The EPG viewer API: a merged EPG over the SD EPG then the parity EPG (which also carries an
// `sd.1` channel the SD one wins), and a merged EPG without sources
DB::table('epg_channels')->insert(['name' => 'sd twin', 'display_name' => 'SD Twin', 'channel_id' => 'sd.1', 'epg_id' => $epgId, 'user_id' => $userId, 'icon' => 'https://epg.test/twin.png', 'created_at' => $now, 'updated_at' => $now]);
$mergedEpgId = DB::table('epgs')->insertGetId(['name' => 'Parity Merged EPG', 'user_id' => $userId, 'uuid' => '00000000-0000-4000-9200-000000000010', 'is_merged' => true,
    'channel_count' => 77, 'created_at' => $now, 'updated_at' => $now]);
DB::table('merged_epg_epg')->insert([
    ['merged_epg_id' => $mergedEpgId, 'epg_id' => $epgId, 'sort_order' => 1],
    ['merged_epg_id' => $mergedEpgId, 'epg_id' => $sdEpgId, 'sort_order' => 0],
]);
DB::table('epgs')->insert(['name' => 'Parity Empty Merged', 'user_id' => $userId, 'uuid' => '00000000-0000-4000-9200-000000000011', 'is_merged' => true,
    'created_at' => $now, 'updated_at' => $now]);

// The token API (the `auth:sanctum` routes): fixed groups (the owner's, a trashed one, another
// user's), and fixed channels (a mapped one with metadata and failovers out of
// sort order, a custom playlist's movie, an AIO clone, another user's, one in the trashed group)
$groupRow = (array) DB::table('groups')->where('playlist_id', $source->id)->orderBy('id')->first();
foreach ([
    [997100, 'Token Group', $userId, $source->id, 2.5, null],
    [997101, 'Token Trashed', $userId, $source->id, 3, $now],
    [997102, 'Token Other Group', $proxyUserId, $source->id, 0, null],
] as [$groupId, $groupName, $groupOwner, $groupPlaylist, $groupSort, $deletedAt]) {
    DB::table('groups')->insert(array_merge($groupRow, [
        'id' => $groupId, 'name' => $groupName, 'name_internal' => "token internal {$groupId}", 'user_id' => $groupOwner, 'playlist_id' => $groupPlaylist,
        'sort_order' => $groupSort, 'type' => 'live', 'enabled' => true, 'custom' => true, 'deleted_at' => $deletedAt, 'source_group_id' => null, 'is_merged' => false, 'parent_id' => null,
    ]));
}
$fixed(997001, $source->id, 'Token Detail', ['title_custom' => 'Token Detail Custom', 'epg_channel_id' => $epgChannelRows[0]->id, 'group_id' => 997100, 'group' => 'Token Group',
    'info' => json_encode(['plot' => 'Detail']), 'rating' => '7.5', 'rating_5based' => 4.0, 'year' => '2020', 'logo_type' => 'epg', 'shift' => null, 'sort' => 3.5,
    'tvg_type' => 'live', 'stream_type' => 'live', 'created_at' => $wall(-30), 'updated_at' => $wall(-2)]);
$fixed(997002, $source->id, 'Token Movie', ['playlist_id' => null, 'custom_playlist_id' => $dispatcharrCustom, 'is_vod' => true, 'container_extension' => 'mp4',
    'url' => 'http://127.0.0.1:18780/movie/parity/base/997002', 'group_id' => null, 'info' => null, 'movie_data' => json_encode(['name' => 'Token Movie'])]);
$fixed(997003, $source->id, 'Token Clone', ['is_aio_failover_clone' => true]);
$fixed(997004, $source->id, 'Token Other', ['user_id' => $proxyUserId]);
$fixed(997005, $source->id, 'Token Trashed Group', ['group_id' => 997101, 'title_custom' => '']);
$failover(997001, 997003, 2);
$failover(997001, 997002, 1);
DB::table('channel_custom_playlist')->insert(['channel_id' => 997002, 'custom_playlist_id' => $dispatcharrCustom, 'channel_number' => 12, 'channel_minor' => 3, 'sort' => 4.25]);
DB::table('taggables')->insert(['tag_id' => $tagA, 'taggable_type' => Channel::class, 'taggable_id' => 997002]);
// The token API's writes: disabled channels to edit (they end disabled, out of the other
// suites' outputs), a merged group a channel can't join, a group to move channels into, and
// groups to change and delete (a VOD one, a provider one, empty and full custom ones)
DB::table('groups')->insert(array_merge($groupRow, [
    'id' => 997103, 'name' => 'Token Merged', 'name_internal' => 'token internal 997103', 'user_id' => $userId, 'playlist_id' => $source->id,
    'sort_order' => 4, 'type' => 'live', 'enabled' => true, 'custom' => true, 'deleted_at' => null, 'source_group_id' => null, 'is_merged' => true, 'parent_id' => null,
]));
DB::table('groups')->insert(array_merge($groupRow, [
    'id' => 997104, 'name' => 'Token Target', 'name_internal' => 'token internal 997104', 'user_id' => $userId, 'playlist_id' => $source->id,
    'sort_order' => 5, 'type' => 'live', 'enabled' => true, 'custom' => true, 'deleted_at' => null, 'source_group_id' => null, 'is_merged' => false, 'parent_id' => null,
]));
foreach ([
    [997105, 'Token Vod', 'vod', true],
    [997106, 'Token Provider', 'live', false],
    [997107, 'Token Doomed', 'live', true],
    [997108, 'Token Doomed Full', 'live', true],
    [997109, 'Token Doomed Forced', 'live', true],
] as [$groupId, $groupName, $groupType, $groupCustom]) {
    DB::table('groups')->insert(array_merge($groupRow, [
        'id' => $groupId, 'name' => $groupName, 'name_internal' => "token internal {$groupId}", 'user_id' => $userId, 'playlist_id' => $source->id,
        'sort_order' => 6, 'type' => $groupType, 'enabled' => true, 'custom' => $groupCustom, 'deleted_at' => null, 'source_group_id' => null, 'is_merged' => false, 'parent_id' => null,
    ]));
}
$fixed(997008, $source->id, 'Token Doomed One', ['enabled' => false, 'group_id' => 997108, 'group' => 'Token Doomed Full']);
$fixed(997009, $source->id, 'Token Doomed Two', ['enabled' => false, 'group_id' => 997109, 'group' => 'Token Doomed Forced']);
$fixed(997006, $source->id, 'Token Write', ['enabled' => false, 'group_id' => 997100, 'group' => 'Token Group', 'sort' => 1.25, 'tvg_shift' => '1', 'channel' => 40, 'channel_minor' => 2]);
$fixed(997007, $source->id, 'Token Write Two', ['enabled' => false, 'group_id' => 997100, 'group' => 'Token Group']);
// Stream checks: the provider answers /live/parity/base/<n>.ts by its index (1 plays, 6 is a
// 404, 8 a 500, 31 redirects once, 59 redirects past what an HTTP client follows)
$checkUrl = fn (int $index) => "{$provider}/live/parity/base/{$index}.ts";
$fixed(997010, $source->id, 'Token Check Online', ['url' => $checkUrl(1), 'stream_id' => 'tokcheck-1', 'title_custom' => 'Token Check Online Custom']);
$fixed(997011, $source->id, 'Token Check Dead', ['url' => $checkUrl(1), 'url_custom' => $checkUrl(6)]);
$fixed(997012, $source->id, 'Token Check Error', ['url' => $checkUrl(8)]);
$fixed(997013, $source->id, 'Token Check Redirect', ['url' => $checkUrl(31)]);
$fixed(997014, $source->id, 'Token Check Loop', ['url' => $checkUrl(59)]);
$fixed(997015, $source->id, 'Token Check Clone', ['url' => $checkUrl(1), 'is_aio_failover_clone' => true]);
$fixed(997016, $source->id, 'Token Check No Url', ['url' => null]);
$failover(997012, 997013, 0);
$failover(997012, 997014, 1);
// Proxy streams: an HLS transcoding profile and a (disabled) episode the stand-in m3u-proxy's
// streams name
DB::table('stream_profiles')->insert(['id' => 997030, 'user_id' => $userId, 'name' => 'Token HLS', 'format' => 'm3u8', 'args' => '-c copy', 'created_at' => $now, 'updated_at' => $now]);
$tokenEpisode = (array) DB::table('episodes')->where('playlist_id', 1)->whereRaw("info::text <> '[]'")->orderBy('id')->first();
DB::table('episodes')->insert(['id' => 997031, 'title' => 'Token Proxy Episode', 'enabled' => false] + $tokenEpisode);

// Panel API: two playlists mid-sync, each with a running and a finished sync run
foreach (['40', '41'] as $n) {
    $panel = $copy("00000000-0000-4000-9000-0000000000{$n}", [
        'status' => 'processing', 'progress' => 40, 'vod_progress' => 10, 'series_progress' => 0, 'channels' => 12,
        'synced' => '2026-11-30 10:00:00', 'errors' => 'Parity error',
        'processing' => ['live_processing' => true, 'vod_processing' => true, 'series_processing' => false],
    ], 100000);
    foreach (['running', 'completed'] as $status) {
        DB::table('sync_runs')->insert([
            'playlist_id' => $panel->id, 'user_id' => $userId, 'status' => $status, 'phases' => '[]', 'phase_statuses' => '{}', 'context' => '{}',
            'started_at' => '2026-12-01 11:00:00', 'created_at' => $now, 'updated_at' => $now,
        ]);
    }
}

// Panel API process (the proxy owner's): an Emby playlist with its integration (a library
// sync), a Plex one without (imported like any other), and one whose import finished long
// ago with its run left open (stale, so replaced)
$panelEmby = $copy('00000000-0000-4000-9000-000000000042', ['source_type' => 'emby'], 100000, $proxyUserId);
DB::table('media_server_integrations')->insert(['name' => 'Panel Emby', 'type' => 'emby', 'user_id' => $proxyUserId, 'enabled' => true,
    'playlist_id' => $panelEmby->id, 'created_at' => $now, 'updated_at' => $now]);
$copy('00000000-0000-4000-9000-000000000043', ['source_type' => 'plex', 'resync_attempt' => 2, 'progress' => 0], 100000, $proxyUserId);
$panelStale = $copy('00000000-0000-4000-9000-000000000044', [
    'status' => 'processing', 'progress' => 0, 'vod_progress' => 0, 'resync_attempt' => 0, 'updated_at' => '2026-11-01 00:00:00',
], 100000, $proxyUserId);
DB::table('sync_runs')->insert([
    'playlist_id' => $panelStale->id, 'user_id' => $proxyUserId, 'status' => 'running', 'phases' => '["import"]',
    'phase_statuses' => '{"import": "completed"}', 'context' => '{}', 'current_phase' => 'vod_metadata',
    'started_at' => '2026-11-01 00:00:00', 'created_at' => '2026-11-01 00:00:00', 'updated_at' => '2026-11-01 00:00:00',
]);

// Panel API provider migration: two previews of 40 onto 41 (one applied stale, one fresh),
// each an included pair and an excluded one. `match_pass` holds the editor's plan fingerprint
// for the requests to send ({sql:...})
$migrateSource = Playlist::query()->where('uuid', '00000000-0000-4000-9000-000000000040')->firstOrFail();
$migrateTarget = Playlist::query()->where('uuid', '00000000-0000-4000-9000-000000000041')->firstOrFail();
$fingerprint = app(ProviderMigrationPlanner::class)->fingerprint($migrateSource, $migrateTarget);
$sourceChannel = DB::table('channels')->where('playlist_id', $migrateSource->id)->min('id');
$targetChannel = DB::table('channels')->where('playlist_id', $migrateTarget->id)->min('id');
foreach (['00000000-0000-4000-9000-0000000000a1', '00000000-0000-4000-9000-0000000000a2'] as $session) {
    foreach ([true, false] as $include) {
        DB::table('provider_migration_plan_rows')->insert([
            'session_key' => $session, 'user_id' => $userId, 'source_playlist_id' => $migrateSource->id,
            'target_playlist_id' => $migrateTarget->id, 'source_channel_id' => $sourceChannel,
            'matched_target_channel_id' => $targetChannel, 'match_pass' => $fingerprint, 'bucket' => 'matched',
            'include' => $include, 'epg_channel_id' => 0, 'epg_confirmed' => $include, 'created_at' => $now, 'updated_at' => $now,
        ]);
    }
}

// Panel API purge: two of the imported playlist's series moved onto 41
foreach (DB::table('series')->where('playlist_id', 1)->orderBy('id')->limit(2)->get() as $series) {
    $row = (array) $series;
    unset($row['id']);
    DB::table('series')->insert([...$row, 'playlist_id' => $migrateTarget->id]);
}

// Panel API channel updates: four of the user's channels (c1 to c4), c2 AIOStreams-managed
// and c3 an AIOStreams failover clone (hidden, so "not found")
$panelChannels = $copy('00000000-0000-4000-9000-000000000045', [], 50);
foreach (DB::table('channels')->where('playlist_id', $panelChannels->id)->orderBy('id')->limit(4)->pluck('id') as $index => $id) {
    DB::table('channels')->where('id', $id)->update([
        'uuid' => '00000000-0000-4000-9000-0000000000c'.($index + 1), 'enabled' => false, 'can_merge' => true,
        'probe_enabled' => false, 'epg_map_enabled' => true, 'stream_profile_id' => null, 'updated_at' => DB::raw('created_at'),
    ]);
}
DB::table('channels')->where('uuid', '00000000-0000-4000-9000-0000000000c2')->update(['aio_integration_id' => $aioId, 'can_merge' => false]);
DB::table('channels')->where('uuid', '00000000-0000-4000-9000-0000000000c3')->update(['is_aio_failover_clone' => true]);

// Panel API channel actions: six more of the user's channels (d1 to d6, sorts with a tie),
// a group to move them into and a merged one, two mapped to an EPG channel, and their logos
// cached (d1 with a size variant, d2 without metadata, d3's VOD poster)
$panelSorts = [5, 3, 3, 1, 9, 7];
foreach (DB::table('channels')->where('playlist_id', $panelChannels->id)->orderBy('id')->offset(4)->limit(6)->pluck('id') as $index => $id) {
    DB::table('channels')->where('id', $id)->update([
        'uuid' => '00000000-0000-4000-9000-0000000000d'.($index + 1), 'sort' => $panelSorts[$index], 'is_vod' => false,
        'logo' => null, 'logo_internal' => null, 'info' => null, 'epg_channel_id' => null, 'updated_at' => DB::raw('created_at'),
    ]);
}
$panelGroup = (array) DB::table('groups')->where('playlist_id', $panelChannels->id)->orderBy('id')->first();
unset($panelGroup['id']);
foreach (['Panel Target' => false, 'Panel Merged' => true] as $name => $merged) {
    DB::table('groups')->insert([...$panelGroup, 'name' => $name, 'name_internal' => $name, 'is_merged' => $merged]);
}
$panelEpgChannel = DB::table('epg_channels')->where('epg_id', $epgId)->orderBy('id')->value('id');
DB::table('channels')->whereIn('uuid', ['00000000-0000-4000-9000-0000000000d1', '00000000-0000-4000-9000-0000000000d2'])
    ->update(['epg_channel_id' => $panelEpgChannel]);
DB::table('channels')->where('uuid', '00000000-0000-4000-9000-0000000000d1')->update(['logo' => 'https://logos.parity.test/panel-d1.png']);
DB::table('channels')->where('uuid', '00000000-0000-4000-9000-0000000000d2')->update(['logo_internal' => 'https://logos.parity.test/panel-d2.png']);
DB::table('channels')->where('uuid', '00000000-0000-4000-9000-0000000000d3')
    ->update(['info' => json_encode(['movie_image' => 'https://logos.parity.test/panel-d3.jpg', 'cover_big' => 'not a url'])]);
$plantLogo('https://logos.parity.test/panel-d1.png', 'png', 'png', 'image/png');
file_put_contents("{$logoDir}/logo_".md5('https://logos.parity.test/panel-d1.png').'@w300.png', 'variant');
file_put_contents("{$logoDir}/logo_".md5('https://logos.parity.test/panel-d2.png').'.png', 'png');
$plantLogo('https://logos.parity.test/panel-d3.jpg', 'jpg', 'jpg', 'image/jpeg');

// Panel API series actions: two of the imported playlist's series copied onto 45 (Panel S1
// and Panel S2) with a category to move them into and a merged one, two episodes copied onto
// S1 (the second AIOStreams-managed), and S1's poster cached
$panelCategory = (array) DB::table('categories')->where('playlist_id', 1)->orderBy('id')->first();
unset($panelCategory['id']);
foreach (['Panel Series Target' => false, 'Panel Series Merged' => true] as $name => $merged) {
    DB::table('categories')->insert([...$panelCategory, 'playlist_id' => $panelChannels->id, 'name' => $name, 'name_internal' => $name, 'is_merged' => $merged]);
}
$panelSeriesIds = [];
foreach (DB::table('series')->where('playlist_id', 1)->orderBy('id')->offset(2)->limit(2)->get() as $index => $series) {
    $row = (array) $series;
    unset($row['id']);
    $panelSeriesIds[] = DB::table('series')->insertGetId([
        ...$row, 'playlist_id' => $panelChannels->id, 'name' => 'Panel S'.($index + 1), 'enabled' => true,
        'cover' => 'https://logos.parity.test/panel-s'.($index + 1).'.jpg', 'updated_at' => $row['created_at'],
    ]);
}
foreach (DB::table('episodes')->whereNotNull('series_id')->orderBy('id')->limit(2)->get() as $index => $episode) {
    $row = (array) $episode;
    unset($row['id']);
    DB::table('episodes')->insert([
        ...$row, 'playlist_id' => $panelChannels->id, 'series_id' => $panelSeriesIds[0], 'title' => 'Panel E'.($index + 1),
        'enabled' => $index === 0, 'probe_enabled' => false, 'aio_item_id' => $index === 1 ? 'aio-panel' : null,
        'is_aio_failover_clone' => false, 'updated_at' => $row['created_at'],
    ]);
}
$plantLogo('https://logos.parity.test/panel-s1.jpg', 'jpg', 'jpg', 'image/jpeg');

// Panel API manual TMDB match: two uncategorized movies (the second's TMDB title 404s) and a
// show without a genre, rating or category, all on 45
$panelMovie = (array) DB::table('channels')->where('playlist_id', 1)->where('is_vod', true)->orderBy('id')->first();
unset($panelMovie['id']);
foreach (['Panel TMDB Movie', 'Panel TMDB Missing'] as $index => $title) {
    DB::table('channels')->insert([
        ...$panelMovie, 'uuid' => (string) Str::uuid(), 'source_id' => 996100 + $index, 'playlist_id' => $panelChannels->id, 'title' => $title, 'title_custom' => null,
        'group' => 'Uncategorized', 'group_internal' => 'Uncategorized', 'group_id' => null, 'year' => null, 'logo' => null, 'logo_internal' => null,
        'tmdb_id' => null, 'imdb_id' => null, 'info' => json_encode(['genre' => 'Uncategorized', 'studios' => [['name' => 'Kept']]]),
        'updated_at' => $panelMovie['created_at'],
    ]);
}
$panelShow = (array) DB::table('series')->where('playlist_id', 1)->orderBy('id')->offset(4)->first();
unset($panelShow['id']);
DB::table('series')->insert([
    ...$panelShow, 'playlist_id' => $panelChannels->id, 'name' => 'Panel TMDB Show', 'genre' => null, 'rating' => null,
    'release_date' => null, 'category_id' => null, 'metadata' => json_encode(['networks' => [['name' => 'Kept']]]),
    'updated_at' => $panelShow['created_at'],
]);

// Panel API add to bouquet: a bouquet on 45 already holding one live group name
DB::table('bouquets')->insert([
    'user_id' => $panelChannels->user_id, 'playlist_id' => $panelChannels->id, 'name' => 'Panel Bouquet', 'kind' => 'allow',
    'group_selections' => json_encode(['selected_groups' => ['Panel Merged']]), 'created_at' => '2024-01-01 00:00:00', 'updated_at' => '2024-01-01 00:00:00',
]);

// Panel API EPG actions: a URL EPG part way through a failed sync, and SchedulesDirect EPGs
// blocked at login: two of one account (the username differing in case and padding), one of
// the same username but another owner, and one of another account
$panelEpg = ['status' => 'failed', 'processing' => true, 'progress' => 42.5, 'sd_progress' => 10, 'cache_progress' => 100,
    'resync_attempt' => 2, 'synced' => '2024-01-01 00:00:00', 'errors' => 'Parity failure', 'created_at' => '2024-01-01 00:00:00', 'updated_at' => '2024-01-01 00:00:00'];
$blocked = ['source_type' => 'schedules_direct', 'sd_auth_blocked_code' => 4003, 'sd_auth_blocked_message' => 'Invalid password'];
foreach ([
    ['00000000-0000-4000-9300-000000000001', 'Panel EPG', $userId, []],
    ['00000000-0000-4000-9300-000000000002', 'Panel EPG Idle', $userId, ['status' => 'pending', 'processing' => false, 'progress' => 0, 'sd_progress' => 0,
        'cache_progress' => 0, 'resync_attempt' => 0, 'synced' => null, 'errors' => null]],
    ['00000000-0000-4000-9300-000000000003', 'Panel SD', $userId, [...$blocked, 'sd_username' => 'Panel.User']],
    ['00000000-0000-4000-9300-000000000004', 'Panel SD Twin', $userId, [...$blocked, 'sd_username' => ' panel.user ']],
    ['00000000-0000-4000-9300-000000000005', 'Panel SD Foreign', $proxyUserId, [...$blocked, 'sd_username' => 'panel.user']],
    ['00000000-0000-4000-9300-000000000006', 'Panel SD Other', $userId, [...$blocked, 'sd_username' => 'someone.else']],
] as [$uuid, $name, $owner, $overrides]) {
    DB::table('epgs')->insert(['uuid' => $uuid, 'name' => $name, 'user_id' => $owner, ...$panelEpg, ...$overrides]);
}

// Panel API EPG map actions: maps of 'Panel EPG' onto 45 (an idle one, a busy one, another
// owner's and one without a playlist), and review candidates for unmapped channels on 45:
// 'Panel Map C5' is already mapped, C6 isn't eligible, and K8's EPG channel is another EPG's
$panelEpgId = DB::table('epgs')->where('uuid', '00000000-0000-4000-9300-000000000001')->value('id');
$panelMapEpgChannel = fn (string $name, ?string $displayName, int $epg, int $owner) => DB::table('epg_channels')->insertGetId([
    'name' => $name, 'display_name' => $displayName, 'channel_id' => Str::slug($name), 'epg_id' => $epg, 'user_id' => $owner,
    'created_at' => '2024-01-01 00:00:00', 'updated_at' => '2024-01-01 00:00:00',
]);
$panelMapE = [];
foreach (['E1' => 'Map One', 'E2' => 'Map Two', 'E3' => '0', 'E4' => 'Map Four'] as $name => $displayName) {
    $panelMapE[$name] = $panelMapEpgChannel("Panel Map {$name}", $displayName, $panelEpgId, $userId);
}
$panelMapE['Elsewhere'] = $panelMapEpgChannel('Panel Map Elsewhere', null, $epgId, $userId);
$panelMapE['Foreign'] = $panelMapEpgChannel('Panel Map Foreign', null, $panelEpgId, $proxyUserId);

$panelMapRow = (array) DB::table('channels')->where('playlist_id', 1)->where('is_vod', false)->orderBy('id')->first();
unset($panelMapRow['id']);
$panelMapChannels = [];
foreach (range(1, 9) as $index) {
    $panelMapChannels[$index] = DB::table('channels')->insertGetId([
        ...$panelMapRow, 'uuid' => (string) Str::uuid(), 'source_id' => 996200 + $index, 'playlist_id' => $panelChannels->id, 'user_id' => $userId,
        'title' => "Panel Map C{$index}", 'title_custom' => null, 'group_id' => null, 'is_vod' => false, 'epg_map_enabled' => $index !== 6,
        'epg_channel_id' => $index === 5 ? $panelMapE['E4'] : null, 'created_at' => '2024-01-01 00:00:00', 'updated_at' => '2024-01-01 00:00:00',
    ]);
}

$panelMaps = [];
foreach ([
    ['00000000-0000-4000-9400-000000000001', 'Panel Map', $userId, $panelChannels->id, 'completed'],
    ['00000000-0000-4000-9400-000000000002', 'Panel Map Busy', $userId, $panelChannels->id, 'processing'],
    ['00000000-0000-4000-9400-000000000003', 'Panel Map Foreign', $proxyUserId, null, 'completed'],
    ['00000000-0000-4000-9400-000000000004', 'Panel Map Unreviewable', $userId, null, 'completed'],
] as [$uuid, $name, $owner, $playlist, $status]) {
    $panelMaps[$name] = DB::table('epg_maps')->insertGetId([
        'uuid' => $uuid, 'name' => $name, 'user_id' => $owner, 'epg_id' => $panelEpgId, 'playlist_id' => $playlist, 'status' => $status,
        'processing' => true, 'progress' => 100, 'candidates_building' => true, 'candidates_progress' => 40,
        'created_at' => '2024-01-01 00:00:00', 'updated_at' => '2024-01-01 00:00:00',
    ]);
}

$panelMapAlternative = fn (int $epgChannelId, string $name, int $confidence) => ['epg_channel_id' => $epgChannelId, 'display_name' => $name,
    'confidence' => $confidence, 'reason' => 'fuzzy', 'normalized_value' => strtolower($name)];
foreach ([
    ['K1', 'Panel Map', 1, 'E1', 'pending', [$panelMapAlternative($panelMapE['E2'], 'Alt Two', 61)]],
    ['K2', 'Panel Map', 2, 'E2', 'pending', null],
    ['K3', 'Panel Map', 3, 'E1', 'skipped', null],
    ['K4', 'Panel Map', 4, null, 'pending', null],
    ['K5', 'Panel Map', 5, 'E3', 'pending', null],
    ['K6', 'Panel Map', 6, 'E3', 'pending', null],
    ['K8', 'Panel Map', 8, 'Elsewhere', 'pending', null],
    ['K9', 'Panel Map', 9, 'E1', 'pending', [['epg_channel_id' => (string) $panelMapE['E4'], 'display_name' => null, 'confidence' => 55]]],
    ['K10', 'Panel Map Busy', 7, 'E1', 'pending', null],
] as [$name, $map, $channel, $epgChannel, $status, $alternatives]) {
    DB::table('epg_map_candidates')->insert([
        'epg_map_id' => $panelMaps[$map], 'channel_id' => $panelMapChannels[$channel], 'epg_channel_id' => $epgChannel ? $panelMapE[$epgChannel] : null,
        'original_name' => $name, 'normalized_name' => strtolower($name), 'top_confidence' => 90, 'top_reason' => 'exact',
        'top_matched_value' => "Top {$name}", 'top_normalized_value' => strtolower("top {$name}"), 'is_exact' => true, 'automatic_match' => false,
        'alternatives' => $alternatives === null ? null : json_encode($alternatives), 'status' => $status,
        'created_at' => '2024-01-01 00:00:00', 'updated_at' => '2024-01-01 00:00:00',
    ]);
}

// Panel API media server actions: a busy integration with a library playlist (a copy with
// custom rows beside the synced ones), an idle one without a playlist, and another user's.
$panelMediaPlaylist = $copy('00000000-0000-4000-9700-000000000001', [], 60);
$panelMediaGroup = (array) DB::table('groups')->where('playlist_id', $panelMediaPlaylist->id)->orderBy('id')->first();
unset($panelMediaGroup['id']);
$panelMediaCustomGroup = DB::table('groups')->insertGetId([...$panelMediaGroup, 'name' => 'Panel Media Custom', 'name_internal' => 'Panel Media Custom', 'custom' => true]);
$panelMediaChannel = (array) DB::table('channels')->where('playlist_id', $panelMediaPlaylist->id)->orderBy('id')->first();
unset($panelMediaChannel['id']);
DB::table('channels')->insert([...$panelMediaChannel, 'uuid' => (string) Str::uuid(), 'source_id' => 997001, 'title' => 'Panel Media Custom',
    'is_custom' => true, 'group_id' => $panelMediaCustomGroup]);
$panelMediaCategory = DB::table('categories')->insertGetId(['name' => 'Panel Media Category', 'name_internal' => 'Panel Media Category', 'user_id' => $userId,
    'playlist_id' => $panelMediaPlaylist->id, 'created_at' => $now, 'updated_at' => $now]);
$panelMediaSeries = DB::table('series')->insertGetId(['name' => 'Panel Media Series', 'import_batch_no' => 'parity', 'user_id' => $userId,
    'playlist_id' => $panelMediaPlaylist->id, 'category_id' => $panelMediaCategory, 'enabled' => true, 'created_at' => $now, 'updated_at' => $now]);
$panelMediaSeason = DB::table('seasons')->insertGetId(['name' => 'Season 1', 'import_batch_no' => 'parity', 'user_id' => $userId,
    'playlist_id' => $panelMediaPlaylist->id, 'series_id' => $panelMediaSeries, 'season_number' => 1, 'created_at' => $now, 'updated_at' => $now]);
DB::table('episodes')->insert(['title' => 'Panel Media Episode', 'import_batch_no' => 'parity', 'user_id' => $userId, 'playlist_id' => $panelMediaPlaylist->id,
    'series_id' => $panelMediaSeries, 'season_id' => $panelMediaSeason, 'episode_num' => 1, 'season' => 1, 'container_extension' => 'mkv',
    'url' => 'http://127.0.0.1:18780/series/panel/1.mkv', 'enabled' => true, 'created_at' => $now, 'updated_at' => $now]);
foreach ([
    ['Panel Media Busy', $userId, $panelMediaPlaylist->id, ['status' => 'processing', 'progress' => 40, 'movie_progress' => 30, 'series_progress' => 20,
        'total_movies' => 12, 'total_series' => 3, 'sync_stats' => json_encode(['movies' => 12])]],
    ['Panel Media Idle', $userId, null, []],
    ['Panel Media Foreign', $proxyUserId, null, ['status' => 'processing', 'progress' => 40]],
] as [$name, $owner, $playlist, $values]) {
    DB::table('media_server_integrations')->insert(['name' => $name, 'type' => 'emby', 'user_id' => $owner, 'enabled' => true, 'playlist_id' => $playlist,
        ...$values, 'created_at' => '2024-01-01 00:00:00', 'updated_at' => '2024-01-01 00:00:00']);
}

// Panel API network and channel scrubber actions: another user's network, and scrubbers
// that are done, busy and another user's.
DB::table('networks')->insert(['name' => 'Panel Network Foreign', 'enabled' => true, 'user_id' => $proxyUserId,
    'uuid' => '00000000-0000-4000-9100-000000000901', 'created_at' => $now, 'updated_at' => $now]);
foreach ([
    ['Panel Scrubber Done', $userId, 'completed', 50, true],
    ['Panel Scrubber Busy', $userId, 'processing', 40, true],
    ['Panel Scrubber Pending', $userId, 'pending', 0, false],
    ['Panel Scrubber Foreign', $proxyUserId, 'completed', 50, false],
] as [$name, $owner, $status, $progress, $processing]) {
    DB::table('channel_scrubbers')->insert(['name' => $name, 'user_id' => $owner, 'status' => $status, 'progress' => $progress,
        'processing' => $processing, 'created_at' => '2024-01-01 00:00:00', 'updated_at' => '2024-01-01 00:00:00']);
}

// Panel API DVR recording actions: the proxy user's recordings (their own DVR setting, so the
// owner's DVR listings are unchanged) that failed, are recording, have a file and have an
// empty file path. The owner's 'Broken' recording is the foreign one.
$panelDvrSetting = DB::table('dvr_settings')->insertGetId(['user_id' => $proxyUserId, 'enabled' => true, 'created_at' => $now, 'updated_at' => $now]);
foreach ([
    [901, 'Panel DVR Failed', 'failed', null, 'ffmpeg exited 1'],
    [902, 'Panel DVR Live', 'recording', null, null],
    [903, 'Panel DVR File', 'completed', 'dvr/panel.ts', null],
    [904, 'Panel DVR Empty File', 'completed', '', null],
] as [$n, $title, $status, $file, $error]) {
    DB::table('dvr_recordings')->insert(['uuid' => sprintf('00000000-0000-4000-9300-%012d', $n), 'user_id' => $proxyUserId, 'dvr_setting_id' => $panelDvrSetting,
        'title' => $title, 'status' => $status, 'file_path' => $file, 'error_message' => $error, 'scheduled_start' => '2024-01-01 00:00:00+00', 'scheduled_end' => '2024-01-01 01:00:00+00',
        'created_at' => '2024-01-01 00:00:00', 'updated_at' => '2024-01-01 00:00:00']);
}

// Panel API TV device actions (admin only): an admin user, and devices on the proxy owner's
// playlist that are current, too old, of unknown version, revoked, and whose playlist is gone,
// with push tokens by device_id, a legacy one without, and another device's.
DB::table('users')->insert(['name' => 'panel admin', 'email' => 'admin@parity.test', 'password' => bcrypt('parity'), 'is_admin' => true,
    'created_at' => $now, 'updated_at' => $now]);
foreach ([
    ['panel-tv-current', '1.2.0', null, $proxied->id],
    ['panel-tv-old', '1.1.1', null, $proxied->id],
    ['panel-tv-orphan', '1.1.2', null, 999999999],
    ['panel-tv-revoked', '1.2.0', '2024-01-02 00:00:00', $proxied->id],
    ['panel-tv-unknown', null, null, $proxied->id],
] as [$deviceId, $version, $revokedAt, $playlistId]) {
    DB::table('tv_devices')->insert(['device_id' => $deviceId, 'notifiable_type' => 'playlist', 'notifiable_id' => $playlistId, 'platform' => 'androidtv',
        'app_version' => $version, 'revoked_at' => $revokedAt, 'created_at' => '2024-01-01 00:00:00', 'updated_at' => '2024-01-01 00:00:00']);
}
foreach ([
    ['panel-token-current', 'panel-tv-current', 'androidtv'],
    ['panel-token-legacy', null, 'androidtv'],
    ['panel-token-legacy-ios', null, 'ios'],
    ['panel-token-other', 'panel-tv-elsewhere', 'androidtv'],
] as [$token, $deviceId, $platform]) {
    DB::table('push_device_tokens')->insert(['notifiable_type' => 'playlist', 'notifiable_id' => $proxied->id, 'token' => $token, 'device_id' => $deviceId,
        'platform' => $platform, 'created_at' => $now, 'updated_at' => $now]);
}

// Panel API Playlist Viewers actions: two viewers on the proxy owner's playlist, the first
// with progress of known and unknown duration, the second with one entry. The owner's Kids
// viewer is the foreign one.
foreach (['01JQ0000000000000000PANELA' => 'Panel Viewer A', '01JQ0000000000000000PANELB' => 'Panel Viewer B'] as $ulid => $name) {
    $panelViewer = DB::table('playlist_viewers')->insertGetId(['ulid' => $ulid, 'name' => $name, 'is_admin' => false, 'viewerable_type' => 'playlist',
        'viewerable_id' => $proxied->id, 'created_at' => '2024-01-01 00:00:00', 'updated_at' => '2024-01-01 00:00:00']);
    foreach ($name === 'Panel Viewer A' ? [[990001, 3600], [990002, null]] : [[990003, 1200]] as [$streamId, $duration]) {
        DB::table('viewer_watch_progress')->insert(['playlist_viewer_id' => $panelViewer, 'content_type' => 'vod', 'stream_id' => $streamId,
            'position_seconds' => 300, 'duration_seconds' => $duration, 'completed' => false, 'watch_count' => 1,
            'last_watched_at' => '2024-01-01 00:00:00', 'created_at' => '2024-01-01 00:00:00', 'updated_at' => '2024-01-01 00:00:00']);
    }
}

// Panel API bouquet clean up: the owner's bouquets on the standard, custom and merged
// playlists, each selecting names (pairs) that resolve and some that no longer do, and one
// with nothing stale.
$resolving = fn (string $table, array $where) => DB::table($table)->where($where)->orderBy('id')->value('name') ?? throw new RuntimeException("no {$table} row to select");
$liveName = $resolving('source_groups', ['playlist_id' => 1, 'type' => 'live']);
$vodName = $resolving('source_groups', ['playlist_id' => 1, 'type' => 'vod']);
$categoryName = $resolving('source_categories', ['playlist_id' => 1]);
$untaggedShows = DB::table('categories')->where('id', DB::table('series')->where('playlist_id', 1)->orderBy('id')->value('category_id'))->value('name')
    ?? throw new RuntimeException('no category on the first series');
foreach ([
    ['Panel Clean Standard', ['playlist_id' => 1], ['selected_groups' => [$liveName, 'Panel Gone Live', $liveName], 'selected_vod_groups' => [$vodName, 'Panel Gone VOD'],
        'selected_categories' => ['Panel Gone Category', $categoryName]]],
    ['Panel Clean Fine', ['playlist_id' => 1], ['selected_groups' => [$liveName], 'selected_categories' => []]],
    ['Panel Clean Custom', ['custom_playlist_id' => $customPlaylistId], ['selected_groups' => ['Custom First', 'Panel Gone Tag', 'Custom Second'],
        'selected_vod_groups' => ['Panel Gone VOD'], 'selected_categories' => ['Custom Shows', $untaggedShows, 'Panel Gone Shows']]],
    ['Panel Clean Merged', ['merged_playlist_id' => $mergedId], ['selected_groups' => [['playlist_id' => 1, 'name' => $liveName], ['playlist_id' => 1, 'name' => 'Panel Gone Live'],
        'bare name', ['playlist_id' => '1', 'name' => 'Panel Gone Live']], 'selected_categories' => [['playlist_id' => 1, 'name' => $categoryName]]]],
] as [$name, $target, $selections]) {
    DB::table('bouquets')->insert([...$target, 'user_id' => $userId, 'name' => $name, 'kind' => 'allow', 'group_selections' => json_encode($selections),
        'created_at' => '2024-01-01 00:00:00', 'updated_at' => '2024-01-01 00:00:00']);
}

echo "http fixtures ready\n";
