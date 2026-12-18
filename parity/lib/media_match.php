<?php

/**
 * The media-match suite: MatchMediaServerSources' rebuild of a playlist's media source matches
 * (MediaSourceMatchService::rebuildForPlaylist()), case after case on the same database, in PHP
 * or by the Rust worker (`playlist:media-source-match`).
 *
 * Usage: DB_DATABASE=<copy> php media_match.php setup <playlist_id>
 *        DB_DATABASE=<copy> php media_match.php cases
 *        DB_DATABASE=<copy> php media_match.php prepare <playlist_id> <case>
 *        DB_DATABASE=<copy> php media_match.php php <playlist_id>
 *
 * The setup keeps 80 of the Xtream playlist's movies and 8 series with episodes, keyed by TMDB
 * and IMDb ids (columns, and info or movie_data JSON, upper-case IMDb ids, ids as strings) and
 * series TMDB/TVDB/IMDb ids, and adds media server libraries: an Emby one and a Jellyfin one
 * holding some of the same ids (the first one indexed wins), a disabled one, an unsupported
 * type, another user's, a Plex one, and one whose playlist is the provider itself, with disabled
 * items and episodes missing their numbers.
 */

use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Services\MediaSourceMatchService;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;

require __DIR__.'/bootstrap.php';

$mode = $argv[1];

$cases = [
    'rebuild' => null,
    // Nothing changed: the rows stay as they are
    'again' => null,
    // Movies and episodes lose and gain ids, a library item is disabled, the Jellyfin library goes
    'changed' => 'changes',
    // The toggle is off: every match goes
    'off' => 'toggle-off',
];

if ($mode === 'cases') {
    echo implode(' ', array_keys($cases)), "\n";

    return;
}

Bus::fake();
$playlist = Playlist::findOrFail((int) $argv[2]);
$id = $playlist->id;
$user = $playlist->user_id;
$now = now();

if ($mode === 'setup') {
    $keep = DB::table('channels')->where('playlist_id', $id)->where('is_vod', true)->orderBy('id')->limit(80)->pluck('id');
    DB::table('channels')->where('playlist_id', $id)->where('is_vod', true)->whereNotIn('id', $keep)->delete();
    DB::statement("update channels set tmdb_id = null, imdb_id = null, info = null, movie_data = null where playlist_id = {$id} and is_vod");
    DB::statement("update channels set tmdb_id = (800000 + id)::text where playlist_id = {$id} and is_vod and id % 4 = 0");
    DB::statement("update channels set info = jsonb_build_object('tmdb_id', 800000 + id) where playlist_id = {$id} and is_vod and id % 4 = 1");
    DB::statement("update channels set movie_data = jsonb_build_object('tmdb_id', (800000 + id)::text) where playlist_id = {$id} and is_vod and id % 4 = 2");
    DB::statement("update channels set imdb_id = 'TT' || lpad((id)::text, 7, '0') where playlist_id = {$id} and is_vod and id % 3 = 0");
    $playlist->forceFill(['prefer_media_server_sources' => true])->saveQuietly();

    $series = DB::table('series')->where('playlist_id', $id)->orderBy('id')->limit(8)->get(['id', 'category_id']);
    DB::table('series')->where('playlist_id', $id)->whereNotIn('id', $series->pluck('id'))->delete();
    foreach ($series as $index => $row) {
        DB::table('series')->where('id', $row->id)->update([
            'tmdb_id' => $index % 3 === 0 ? null : (string) (700000 + $row->id),
            'tvdb_id' => $index % 2 === 0 ? (string) (600000 + $row->id) : null,
            'imdb_id' => $index % 4 === 1 ? 'TT'.str_pad((string) $row->id, 7, '0', STR_PAD_LEFT) : null,
        ]);
        foreach ([1, 2] as $seasonNumber) {
            $seasonId = DB::table('seasons')->insertGetId(['name' => "Season {$seasonNumber}", 'season_number' => $seasonNumber, 'import_batch_no' => 'parity', 'user_id' => $user, 'playlist_id' => $id, 'series_id' => $row->id, 'category_id' => $row->category_id]);
            foreach (range(1, 3) as $number) {
                DB::table('episodes')->insert([
                    'title' => "Episode {$number}", 'import_batch_no' => 'parity', 'user_id' => $user, 'playlist_id' => $id, 'series_id' => $row->id,
                    'season_id' => $seasonId, 'season' => $seasonNumber, 'episode_num' => $number === 3 && $index === 1 ? null : $number,
                    'enabled' => ! ($number === 2 && $index === 2), 'source_episode_id' => 950000 + $row->id * 10 + $seasonNumber * 3 + $number,
                    'url' => "http://parity.test/series/{$row->id}/{$seasonNumber}/{$number}.mkv",
                ]);
            }
        }
    }

    // [type, enabled, another user's]: Emby first, Jellyfin with the same ids, then the ignored
    // ones, then a Plex library (matched where the others have no item)
    $other = DB::table('users')->insertGetId(['name' => 'Parity Other', 'email' => 'parity-other@example.test', 'password' => 'x', 'created_at' => $now, 'updated_at' => $now]);
    $libraries = [];
    foreach ([['emby', true, false], ['jellyfin', true, false], ['emby', false, false], ['webdav', true, false], ['emby', true, true], ['plex', true, false]] as $index => [$type, $enabled, $others]) {
        $owner = $others ? $other : $user;
        $media = Playlist::withoutEvents(fn () => Playlist::factory()->create(['name' => "Parity Library {$index}", 'user_id' => $owner]));
        MediaServerIntegration::withoutEvents(fn () => MediaServerIntegration::create([
            'name' => "Parity Library {$index}", 'type' => $type, 'user_id' => $owner, 'enabled' => $enabled,
            'host' => '127.0.0.1', 'port' => 9, 'ssl' => false, 'api_key' => 'parity', 'playlist_id' => $media->id,
        ]));
        $libraries[] = $media->id;
    }
    MediaServerIntegration::withoutEvents(fn () => MediaServerIntegration::create([
        'name' => 'Parity Self', 'type' => 'emby', 'user_id' => $user, 'enabled' => true,
        'host' => '127.0.0.1', 'port' => 9, 'ssl' => false, 'api_key' => 'parity', 'playlist_id' => $id,
    ]));

    foreach ($libraries as $library => $mediaPlaylist) {
        $owner = $library === 4 ? $other : $user;
        $group = DB::table('groups')->insertGetId(['name' => 'Library', 'name_internal' => 'Library', 'user_id' => $owner, 'playlist_id' => $mediaPlaylist, 'type' => 'vod', 'import_batch_no' => 'parity', 'created_at' => $now, 'updated_at' => $now]);
        foreach ($keep as $index => $channelId) {
            if (($index + $library) % 3 === 2) {
                continue;
            }
            DB::table('channels')->insert([
                'title' => "Library {$channelId}", 'name' => "Library {$channelId}", 'url' => "http://parity.test/library/{$library}/{$channelId}.mkv",
                'is_vod' => true, 'enabled' => $index % 11 !== 5, 'user_id' => $owner, 'playlist_id' => $mediaPlaylist, 'group_id' => $group, 'group' => 'Library',
                'tmdb_id' => $index % 2 === 0 ? (string) (800000 + $channelId) : null,
                'imdb_id' => $index % 2 === 1 ? 'tt'.str_pad((string) $channelId, 7, '0', STR_PAD_LEFT) : null,
                'info' => $index % 5 === 0 ? json_encode(['tmdb' => (string) (800000 + $channelId)]) : null,
                'created_at' => $now, 'updated_at' => $now,
            ]);
        }
        $category = DB::table('categories')->insertGetId(['name' => 'Library Shows', 'name_internal' => 'Library Shows', 'user_id' => $owner, 'playlist_id' => $mediaPlaylist, 'created_at' => $now, 'updated_at' => $now]);
        foreach ($series as $index => $row) {
            $mediaSeries = DB::table('series')->insertGetId([
                'name' => "Library {$row->id}", 'user_id' => $owner, 'playlist_id' => $mediaPlaylist, 'category_id' => $category, 'enabled' => true, 'import_batch_no' => 'parity',
                'tmdb_id' => ($index + $library) % 2 === 0 ? (string) (700000 + $row->id) : null,
                'tvdb_id' => (string) (600000 + $row->id),
                'imdb_id' => 'tt'.str_pad((string) $row->id, 7, '0', STR_PAD_LEFT),
                'created_at' => $now, 'updated_at' => $now,
            ]);
            $mediaSeason = DB::table('seasons')->insertGetId(['name' => 'Season 1', 'season_number' => 1, 'import_batch_no' => 'parity', 'user_id' => $owner, 'playlist_id' => $mediaPlaylist, 'series_id' => $mediaSeries]);
            foreach ([1, 2, 3] as $number) {
                DB::table('episodes')->insert([
                    'title' => "Library E{$number}", 'import_batch_no' => 'parity', 'user_id' => $owner, 'playlist_id' => $mediaPlaylist, 'series_id' => $mediaSeries,
                    'season_id' => $mediaSeason, 'season' => 1, 'episode_num' => $number, 'enabled' => $number !== 3 || $library === 1,
                    'url' => "http://parity.test/library/{$library}/episode/{$row->id}/{$number}.mkv",
                ]);
            }
        }
    }
    echo "  setup: libraries ".implode(',', $libraries)."\n";

    return;
}

if ($mode === 'prepare') {
    match ($cases[$argv[3]]) {
        'changes' => (function () use ($id, $playlist): void {
            DB::statement("update channels set tmdb_id = null, imdb_id = null where playlist_id = {$id} and is_vod and id % 5 = 0");
            DB::statement("update channels set imdb_id = 'tt' || lpad((id)::text, 7, '0') where playlist_id = {$id} and is_vod and id % 7 = 0");
            DB::statement("update series set tmdb_id = null where playlist_id = {$id} and id % 2 = 0");
            $libraries = DB::table('playlists')->where('name', 'like', 'Parity Library %')->orderBy('id')->pluck('id');
            DB::statement("update channels set enabled = false where playlist_id = {$libraries[0]} and id % 4 = 0");
            DB::table('media_server_integrations')->where('playlist_id', $libraries[1])->update(['enabled' => false]);
            // Deleted library movies: their match rows cascade before the rebuild
            DB::table('channels')->where('playlist_id', $libraries[0])->where('id', DB::raw('id'))->whereRaw('id % 6 = 1')->delete();
        })(),
        'toggle-off' => $playlist->forceFill(['prefer_media_server_sources' => false])->saveQuietly(),
        default => null,
    };

    return;
}

$result = app(MediaSourceMatchService::class)->rebuildForPlaylist($playlist->fresh());
echo '  PHP '.json_encode($result)."\n";
