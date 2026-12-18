<?php

/**
 * Points both parity playlists at a provider scenario (base, changed, faulty), and optionally
 * runs setup SQL. Usage: DB_DATABASE=<copy> php scenario.php <scenario> [sql...]
 */

use App\Models\Playlist;
use Illuminate\Support\Facades\DB;

require __DIR__.'/bootstrap.php';

[$_, $scenario] = $argv;
foreach (Playlist::query()->whereIn('name', ['Parity Xtream', 'Parity M3U'])->get() as $playlist) {
    if ($playlist->xtream) {
        $playlist->updateQuietly(['xtream_config' => [...$playlist->xtream_config, 'password' => $scenario], 'xtream_fallback_urls' => null]);
    } else {
        $playlist->updateQuietly(['url' => preg_replace('/password=[a-z]+/', "password={$scenario}", $playlist->url)]);
    }
}
foreach (array_slice($argv, 2) as $statement) {
    DB::statement($statement);
}
