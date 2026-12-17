<?php

/**
 * Seeds the parity base: a user with an Xtream playlist and an M3U playlist, both pointed at
 * the api-tester's parity provider. Prints the playlist ids as JSON.
 *
 * Usage: DB_DATABASE=<prefix>_base php seed.php <provider_url>
 */

use App\Models\Playlist;
use App\Models\User;

require __DIR__.'/bootstrap.php';

$provider = rtrim($argv[1], '/');
$user = User::factory()->create(['name' => 'Parity', 'email' => 'parity@parity.test']);

$xtream = Playlist::withoutEvents(fn () => Playlist::factory()->for($user)->create([
    'name' => 'Parity Xtream',
    'xtream' => true,
    'url' => null,
    'xtream_config' => [
        'url' => $provider,
        'username' => 'parity',
        'password' => 'base',
        'output' => 'ts',
        'import_epg' => false,
        'import_options' => ['live', 'vod', 'series'],
    ],
    'import_prefs' => ['preprocess' => false, 'selected_groups' => [], 'ignored_file_types' => [], 'import_via_category' => false],
    'auto_sync' => false,
    'enable_channels' => false,
]));

$m3u = Playlist::withoutEvents(fn () => Playlist::factory()->for($user)->create([
    'name' => 'Parity M3U',
    'xtream' => false,
    'url' => "{$provider}/get.php?username=parity&password=base&type=m3u_plus",
    'import_prefs' => ['preprocess' => false, 'selected_groups' => [], 'ignored_file_types' => []],
    'auto_sync' => false,
    'enable_channels' => false,
]));

echo json_encode(['user' => $user->id, 'xtream' => $xtream->id, 'm3u' => $m3u->id]), "\n";
