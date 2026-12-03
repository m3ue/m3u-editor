<?php

/**
 * Applies the editor-side steps the Rust worker's Xtream import printed (import prefs, provider
 * renames, new group names), as PlaylistImportDeferred does for a queued import. The user info
 * is printed as a flag only (it carries provider credentials), so it is left out.
 *
 * Usage: DB_DATABASE=<copy> php deferred.php <playlist_id> <worker_output>
 */

use App\Jobs\RustWorker\PlaylistImportDeferred;
use App\Models\Playlist;

require __DIR__.'/bootstrap.php';

foreach (file($argv[2]) as $line) {
    $deferred = json_decode($line, true);
    if (is_array($deferred) && array_key_exists('import_prefs', $deferred)) {
        unset($deferred['user_info']);
        PlaylistImportDeferred::apply(Playlist::findOrFail((int) $argv[1]), $deferred);

        return;
    }
}
fwrite(STDERR, "No deferred steps in the worker output\n");
exit(1);
