<?php

/**
 * The status update ProcessM3uImport::handle() makes before it hands an import to the Rust
 * worker, for the Rust copy (the PHP copy runs handle() itself).
 *
 * Usage: DB_DATABASE=<copy> php start.php <playlist_id>
 */

use App\Enums\Status;
use App\Models\Playlist;

require __DIR__.'/bootstrap.php';

$playlist = Playlist::findOrFail((int) $argv[1]);
$playlist->updateQuietly([
    'status' => Status::Processing,
    'errors' => null,
    'progress' => 0,
    'vod_progress' => 0,
    'series_progress' => 0,
    'processing' => [
        ...$playlist->processing ?? [],
        'live_processing' => false,
        'vod_processing' => false,
        'series_processing' => false,
    ],
]);
