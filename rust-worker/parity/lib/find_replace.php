<?php

/**
 * The find-replace suite's cases: each a Find & Replace job (or reset) the editor queues from its
 * tables, run in PHP or written out as the options it hands the Rust worker.
 *
 * Usage: DB_DATABASE=<copy> php find_replace.php setup <playlist_id>
 *        DB_DATABASE=<copy> php find_replace.php cases
 *        DB_DATABASE=<copy> php find_replace.php php <playlist_id> <case>
 *        DB_DATABASE=<copy> php find_replace.php options <playlist_id> <case> <out.json>
 */

use App\Jobs\CategoryFindAndReplace;
use App\Jobs\CategoryFindAndReplaceReset;
use App\Jobs\ChannelFindAndReplace;
use App\Jobs\ChannelFindAndReplaceReset;
use App\Jobs\EpgChannelFindAndReplace;
use App\Jobs\EpgChannelFindAndReplaceReset;
use App\Jobs\GroupFindAndReplace;
use App\Jobs\GroupFindAndReplaceReset;
use App\Jobs\SeriesFindAndReplace;
use App\Models\Category;
use App\Models\EpgChannel;
use App\Models\Group;
use App\Models\Playlist;
use Illuminate\Support\Facades\DB;

require __DIR__.'/bootstrap.php';

$mode = $argv[1];

if ($mode === 'setup') {
    // What the provider's listings don't carry: VOD metadata, series plots, EPG channels, and
    // rows the models' scopes leave out (failover clones, trashed groups)
    $playlist = Playlist::findOrFail((int) $argv[2]);
    $id = $playlist->id;
    DB::statement("update channels set info = case when id % 7 = 0 then null else jsonb_build_object(
            'genre', (array['Drama', 'Comedy, Drama', 'drama', 'Horror', '', '0', 'Sci-Fi / Drama'])[id % 7 + 1],
            'description', case when id % 5 = 0 then 'Ünïcode: the tale of the night '||id else 'The story of movie '||id||' and the end' end
        ) end where playlist_id = {$id} and is_vod");
    DB::statement("update series set plot = case when id % 6 = 0 then null else 'The plot of the show '||id end,
        genre = (array['Drama', 'Animation', 'drama, comedy', ''])[id % 4 + 1] where playlist_id = {$id}");
    DB::statement("update channels set is_aio_failover_clone = true where playlist_id = {$id} and id % 47 = 0");
    DB::statement("update groups set deleted_at = now() where playlist_id = {$id} and id % 17 = 0");

    $epgId = DB::table('epgs')->insertGetId(['name' => 'Parity EPG', 'user_id' => $playlist->user_id, 'uuid' => '00000000-0000-4000-8000-000000000001']);
    $rows = [];
    for ($i = 1; $i <= 1500; $i++) {
        $rows[] = [
            'epg_id' => $epgId,
            'user_id' => $playlist->user_id,
            'channel_id' => "channel{$i}.us",
            'name' => $i % 31 === 0 ? "Chaîne Spéciale {$i}" : "US Channel {$i}",
            'display_name' => $i % 9 === 0 ? null : "US | Channel {$i} HD",
            'icon' => $i % 10 === 0 ? null : "https://img.parity.test/epg/{$i}.png",
            'name_custom' => $i % 13 === 0 ? "Custom {$i}" : null,
            'display_name_custom' => $i % 15 === 0 ? '' : null,
            'source_id' => md5("parity-epg-{$i}"),
        ];
    }
    foreach (array_chunk($rows, 500) as $chunk) {
        DB::table('epg_channels')->insert($chunk);
    }

    return;
}

$cases = fn (Playlist $playlist): array => [
    // Channels: the playlist's live titles, every playlist's names, VOD metadata, a selection
    'channel-title-regex' => fn () => new ChannelFindAndReplace(user_id: $playlist->user_id, use_regex: true, column: 'title',
        find_replace: '^(US|UK)\s*\|\s*', replace_with: '', playlist_id: $playlist->id, is_vod: false),
    'channel-title-backref' => fn () => new ChannelFindAndReplace(user_id: $playlist->user_id, use_regex: true, column: 'title',
        find_replace: 'Channel (\d+) HD$', replace_with: 'HD $1 (${1})', playlist_id: $playlist->id, is_vod: false),
    'channel-name-plain-all' => fn () => new ChannelFindAndReplace(user_id: $playlist->user_id, use_regex: false, column: 'name',
        find_replace: 'channel 1', replace_with: 'Ch. One', all_playlists: true, playlist_id: $playlist->id),
    'vod-genre-plain' => fn () => new ChannelFindAndReplace(user_id: $playlist->user_id, use_regex: false, column: 'info->genre',
        find_replace: 'drama', replace_with: 'Drama Film', playlist_id: $playlist->id, is_vod: true),
    'vod-description-regex' => fn () => new ChannelFindAndReplace(user_id: $playlist->user_id, use_regex: true, column: 'info->description',
        find_replace: '\bthe\b', replace_with: 'THE', playlist_id: $playlist->id, is_vod: true),
    'channel-logo-selection' => fn () => new ChannelFindAndReplace(user_id: $playlist->user_id, use_regex: true, column: 'logo',
        find_replace: '^https://img\.parity\.test/', replace_with: 'https://cdn.parity.test/',
        channel_ids: DB::table('channels')->where('playlist_id', $playlist->id)->orderBy('id')->limit(2500)->pluck('id')->all()),
    'channel-title-to-empty' => fn () => new ChannelFindAndReplace(user_id: $playlist->user_id, use_regex: true, column: 'title',
        find_replace: '^Channel 2\d$', replace_with: '', playlist_id: $playlist->id, is_vod: false),
    'channel-invalid-regex' => fn () => new ChannelFindAndReplace(user_id: $playlist->user_id, use_regex: true, column: 'title',
        find_replace: '(unclosed', replace_with: '', playlist_id: $playlist->id),

    // Series: names, plots blanked, a selection
    'series-name-regex' => fn () => new SeriesFindAndReplace(user_id: $playlist->user_id, use_regex: true, column: 'name',
        find_replace: 'spéciale', replace_with: 'Special', playlist_id: $playlist->id),
    'series-plot-blank' => fn () => new SeriesFindAndReplace(user_id: $playlist->user_id, use_regex: true, column: 'plot',
        find_replace: '.*show 1\d$', replace_with: '', playlist_id: $playlist->id),
    'series-genre-selection' => fn () => new SeriesFindAndReplace(user_id: $playlist->user_id, use_regex: false, column: 'genre',
        find_replace: 'DRAMA', replace_with: 'Drama', series_ids: DB::table('series')->where('playlist_id', $playlist->id)->orderBy('id')->limit(200)->pluck('id')->all()),

    // Groups and categories: names never blanked, a collection
    'groups-live-regex' => fn () => new GroupFindAndReplace(user_id: $playlist->user_id, use_regex: true,
        find_replace: '^(\w\w) \| ', replace_with: '$1: ', playlist_id: $playlist->id, group_type: 'live'),
    'groups-blank' => fn () => new GroupFindAndReplace(user_id: $playlist->user_id, use_regex: true,
        find_replace: '.*', replace_with: '', playlist_id: $playlist->id),
    'groups-collection' => fn () => new GroupFindAndReplace(user_id: $playlist->user_id, use_regex: false,
        find_replace: 'movies', replace_with: 'Films', groups: Group::where('playlist_id', $playlist->id)->orderBy('id')->limit(30)->get()),
    'categories-regex' => fn () => new CategoryFindAndReplace(user_id: $playlist->user_id, use_regex: true,
        find_replace: '(\d+)$', replace_with: '#$1', playlist_id: $playlist->id),

    // EPG channels: every EPG's icons, one EPG's names, a collection
    'epg-icon-all' => fn () => new EpgChannelFindAndReplace(user_id: $playlist->user_id, use_regex: false, column: 'icon',
        find_replace: '.PNG', replace_with: '.webp', all_epgs: true),
    'epg-name-regex' => fn () => new EpgChannelFindAndReplace(user_id: $playlist->user_id, use_regex: true, column: 'name',
        find_replace: '^US ', replace_with: '', epg_id: (int) DB::table('epgs')->value('id')),
    'epg-display-collection' => fn () => new EpgChannelFindAndReplace(user_id: $playlist->user_id, use_regex: true, column: 'display_name',
        find_replace: ' HD$', replace_with: '', channels: EpgChannel::orderBy('id')->limit(700)->get()),

    // Resets
    'channel-reset-title' => fn () => new ChannelFindAndReplaceReset(user_id: $playlist->user_id, column: 'title', playlist_id: $playlist->id),
    'channel-reset-logo-selection' => fn () => new ChannelFindAndReplaceReset(user_id: $playlist->user_id, column: 'logo',
        channel_ids: DB::table('channels')->where('playlist_id', $playlist->id)->orderBy('id')->limit(1200)->pluck('id')->all()),
    'groups-reset-collection' => fn () => new GroupFindAndReplaceReset(user_id: $playlist->user_id,
        groups: Group::where('playlist_id', $playlist->id)->where('type', 'live')->orderBy('id')->get()),
    'groups-reset' => fn () => new GroupFindAndReplaceReset(user_id: $playlist->user_id, playlist_id: $playlist->id),
    'categories-reset-collection' => fn () => new CategoryFindAndReplaceReset(user_id: $playlist->user_id,
        categories: Category::where('playlist_id', $playlist->id)->orderBy('id')->limit(10)->get()),
    'categories-reset' => fn () => new CategoryFindAndReplaceReset(user_id: $playlist->user_id, playlist_id: $playlist->id),
    'epg-reset-name' => fn () => new EpgChannelFindAndReplaceReset(user_id: $playlist->user_id, column: 'name', all_epgs: true),
    'epg-reset-display-collection' => fn () => new EpgChannelFindAndReplaceReset(user_id: $playlist->user_id, column: 'display_name',
        channels: EpgChannel::orderBy('id')->limit(400)->get()),
];

if ($mode === 'cases') {
    echo implode(' ', array_keys($cases(new Playlist))), "\n";

    return;
}

$playlist = Playlist::findOrFail((int) $argv[2]);
$job = $cases($playlist)[$argv[3]]();

if ($mode === 'php') {
    try {
        $job->handle();
    } catch (Throwable $e) {
        // A failed job leaves the rows it hadn't reached: the snapshot compares what it did
        echo '  PHP failed: ', $e->getMessage(), "\n";
    }
} elseif ($mode === 'options') {
    // Collections as the queue restores them: through the model, so its scopes apply
    file_put_contents($argv[4], json_encode($job->rustOptions(), JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));
}
