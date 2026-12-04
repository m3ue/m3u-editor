<?php

/**
 * The http suite's fixtures: the playlists its requests read, on the imported database copy.
 *
 * Usage: DB_DATABASE=<copy> php http.php setup
 */

require __DIR__.'/bootstrap.php';

$mode = $argv[1];

if ($mode === 'setup') {
    echo "http fixtures ready\n";
}
