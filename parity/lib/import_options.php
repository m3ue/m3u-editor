<?php

/**
 * The import-options suite: the Xtream and M3U imports (ProcessM3uImport and its chunk jobs)
 * under the playlist settings they read, case after case on one database, in PHP or by the
 * Rust worker. Each case changes the settings of both parity playlists, then both import a
 * provider scenario.
 *
 * Usage: DB_DATABASE=<copy> php import_options.php cases
 *        DB_DATABASE=<copy> php import_options.php scenario <case>
 *        DB_DATABASE=<copy> php import_options.php prepare <case>
 *
 * The cases: defaults that enable new channels, VOD and series with their mapping, merge and
 * probe flags, and auto sort; URL find & replace rules (plain, regex, disabled, removing);
 * enabled groups and categories (some renamed) that auto-enable what they gain; preprocessing
 * with selected groups, then with group prefixes, then regex prefixes; imports via category;
 * an Xtream import of live and VOD only, with ignored M3U file types; then the user's own edits
 * between syncs, and the provider's reshuffled catalogue (and back) on top of them.
 */

use App\Models\Playlist;
use Illuminate\Support\Facades\DB;

require __DIR__.'/bootstrap.php';

$mode = $argv[1];

// case => provider scenario
$cases = [
    'defaults' => 'base',
    'url-rules' => 'changed',
    'enabled-groups' => 'base',
    'preprocess-selected' => 'changed',
    'preprocess-prefixes' => 'base',
    'preprocess-regex' => 'changed',
    'via-category' => 'base',
    'partial' => 'changed',
    // What the user did between syncs: moved channels, custom groups, channels and categories,
    // a soft-deleted group, local series, edited titles and enabled flags, kept movie details
    // and group stream profiles
    'user-state' => 'base',
    // The provider reorders its categories, moves streams and series, lists some twice, empties
    // a category and reuses live ids for movies
    'reshuffled' => 'reshuffled',
    // ...and goes back
    'restored' => 'base',
];

if ($mode === 'cases') {
    echo implode(' ', array_keys($cases)), "\n";

    return;
}

if ($mode === 'scenario') {
    echo $cases[$argv[2]], "\n";

    return;
}

$case = $argv[2];
$playlists = Playlist::query()->whereIn('name', ['Parity Xtream', 'Parity M3U'])->orderBy('id')->get();
$names = fn (Playlist $playlist, string $table, ?string $type = null, int $limit = 3, int $offset = 0): array => DB::table($table)
    ->where('playlist_id', $playlist->id)
    ->when($type !== null, fn ($query) => $query->where('type', $type))
    ->orderBy('id')->offset($offset)->limit($limit)->pluck('name_internal')->all();

foreach ($playlists as $playlist) {
    $prefs = $playlist->import_prefs ?? [];
    $settings = [];
    match ($case) {
        'defaults' => (function () use (&$settings, &$prefs): void {
            $settings = ['enable_channels' => true, 'enable_vod_channels' => true, 'enable_series' => true, 'auto_sort' => true, 'auto_sort_groups' => true, 'auto_sort_categories' => true];
            $prefs = [...$prefs, 'channel_default_mapping_enabled' => false, 'channel_default_merge_enabled' => true, 'channel_default_probe_enabled' => false, 'vod_channel_default_merge_enabled' => false];
        })(),
        'url-rules' => $settings = ['url_find_replace_rules' => [
            ['find' => '127.0.0.1', 'replace_with' => 'localhost', 'use_regex' => false, 'enabled' => true],
            ['find' => '/(LIVE|movie|series)/', 'replace_with' => '/$1-x/', 'use_regex' => true, 'enabled' => true],
            ['find' => 'parity', 'replace_with' => 'disabled', 'use_regex' => false, 'enabled' => false],
            ['find' => '.ts', 'replace_with' => null, 'use_regex' => false, 'enabled' => true],
        ]],
        'enabled-groups' => (function () use ($playlist, &$settings): void {
            $settings = ['enable_channels' => false, 'enable_vod_channels' => false, 'enable_series' => false, 'url_find_replace_rules' => null];
            DB::table('groups')->where('playlist_id', $playlist->id)->whereRaw('id % 3 = 0')->update(['enabled' => true]);
            DB::table('groups')->where('playlist_id', $playlist->id)->whereRaw('id % 4 = 1')->update(['name' => DB::raw("name || ' (mine)'")]);
            DB::table('categories')->where('playlist_id', $playlist->id)->whereRaw('id % 2 = 0')->update(['enabled' => true]);
            DB::table('categories')->where('playlist_id', $playlist->id)->whereRaw('id % 3 = 1')->update(['name' => DB::raw("name || ' (mine)'")]);
        })(),
        'preprocess-selected' => $prefs = [...$prefs, 'preprocess' => true,
            'selected_groups' => $names($playlist, 'groups', 'live', 4),
            'selected_vod_groups' => $names($playlist, 'groups', 'vod', 3),
            'selected_categories' => $names($playlist, 'categories', null, 3)],
        'preprocess-prefixes' => $prefs = [...$prefs, 'preprocess' => true, 'use_regex' => false,
            'selected_groups' => [], 'selected_vod_groups' => [], 'selected_categories' => [],
            'included_group_prefixes' => ['US |', 'uk |'], 'included_vod_group_prefixes' => ['Drama', 'Sci'], 'included_category_prefixes' => ['Series Dr']],
        'preprocess-regex' => $prefs = [...$prefs, 'preprocess' => true, 'use_regex' => true,
            'selected_groups' => $names($playlist, 'groups', 'live', 1, 5),
            'included_group_prefixes' => ['^(CA|FR) \\|', 'Kids \\d+$'], 'included_vod_group_prefixes' => ['^(Horror|Romance)'], 'included_category_prefixes' => ['(Sci|Com)']],
        'via-category' => $prefs = ['import_via_category' => true],
        'user-state' => (function () use ($playlist, &$settings, &$prefs): void {
            $prefs = [...$prefs, 'ignored_file_types' => []];
            $settings = ['auto_sort' => true, 'auto_sort_groups' => true, 'auto_sort_categories' => true, 'preserve_vod_metadata' => true];
            if ($playlist->xtream) {
                $settings['xtream_config'] = [...$playlist->xtream_config, 'import_options' => ['live', 'vod', 'series']];
            }
            $id = $playlist->id;
            $user = $playlist->user_id;
            $now = now();
            // Channels moved to another provider group of their type, and into a custom group
            DB::statement("update channels c set group_id = g.id, \"group\" = g.name from (select distinct on (type) id, name, type from groups where playlist_id = {$id} and not custom order by type, id desc) g
                where c.playlist_id = {$id} and not c.is_custom and c.id % 50 = 1 and g.type = (case when c.is_vod then 'vod' else 'live' end)");
            $favourites = DB::table('groups')->insertGetId(['name' => 'Favourites', 'name_internal' => 'Favourites', 'custom' => true, 'type' => 'live', 'sort_order' => 0,
                'user_id' => $user, 'playlist_id' => $id, 'import_batch_no' => 'user', 'created_at' => $now, 'updated_at' => $now]);
            DB::table('channels')->where('playlist_id', $id)->where('is_vod', false)->whereRaw('id % 60 = 2')->update(['group_id' => $favourites, 'group' => 'Favourites']);
            foreach ([1, 2] as $index) {
                DB::table('channels')->insert(['title' => "My Channel {$index}", 'name' => "My Channel {$index}", 'url' => "http://mine.test/{$index}.ts", 'is_custom' => true,
                    'enabled' => true, 'user_id' => $user, 'playlist_id' => $id, 'group_id' => $favourites, 'group' => 'Favourites', 'import_batch_no' => 'user',
                    'created_at' => $now, 'updated_at' => $now]);
            }
            // A provider group soft-deleted with its channels still in it
            DB::table('groups')->where('playlist_id', $id)->where('type', 'live')->where('custom', false)->orderBy('id')->offset(2)->limit(1)->update(['deleted_at' => $now]);
            DB::table('channels')->where('playlist_id', $id)->whereRaw('id % 45 = 3')->update(['title_custom' => DB::raw("'Mine: ' || title")]);
            DB::table('channels')->where('playlist_id', $id)->whereRaw('id % 70 = 4')->update(['enabled' => DB::raw('not enabled')]);
            // Stored movie details the import must keep (preserve_vod_metadata), and a stream
            // profile on some groups that their new channels take
            DB::table('channels')->where('playlist_id', $id)->where('is_vod', true)->whereRaw('id % 9 = 0')
                ->update(['rating' => '9.9', 'rating_5based' => 4.95, 'source_added_at' => '2020-02-02 02:02:02']);
            $profile = DB::table('stream_profiles')->insertGetId(['user_id' => $user, 'name' => "Parity Profile {$id}", 'created_at' => $now, 'updated_at' => $now]);
            DB::table('groups')->where('playlist_id', $id)->where('custom', false)->whereRaw('id % 2 = 0')->update(['stream_profile_id' => $profile]);
            // Provider channels the user deleted, which the next import brings back as new
            DB::table('channels')->where('playlist_id', $id)->where('is_custom', false)->whereRaw('id % 80 = 7')->delete();
            // Series moved into a category of the user's, and a local series there
            $mine = DB::table('categories')->insertGetId(['name' => 'My Shows', 'name_internal' => 'My Shows', 'user_id' => $user, 'playlist_id' => $id,
                'import_batch_no' => 'user', 'enabled' => true, 'sort_order' => 0, 'created_at' => $now, 'updated_at' => $now]);
            DB::table('series')->where('playlist_id', $id)->whereRaw('id % 40 = 1')->update(['category_id' => $mine]);
            DB::table('series')->insert(['name' => 'My Local Show', 'new' => false, 'import_batch_no' => 'user', 'user_id' => $user, 'playlist_id' => $id,
                'category_id' => $mine, 'enabled' => true, 'is_custom' => true, 'created_at' => $now, 'updated_at' => $now]);
        })(),
        'reshuffled', 'restored' => null,
        'partial' => (function () use ($playlist, &$settings, &$prefs): void {
            $prefs = [...$prefs, 'import_via_category' => false, 'ignored_file_types' => ['.mkv', '.mp4']];
            if ($playlist->xtream) {
                $settings = ['xtream_config' => [...$playlist->xtream_config, 'import_options' => ['live', 'vod']]];
            }
        })(),
    };
    $playlist->updateQuietly([...$settings, 'import_prefs' => $prefs]);
}
echo "  prepared {$case}\n";
