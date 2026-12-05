<?php

use App\Services\Sports\EspnLeagueCatalog;
use App\Services\Sports\TheSportsDbLeagueCatalog;

/**
 * The Rust app reads the league catalogs from JSON copies of these constants; regenerate
 * them (one league per line) whenever a catalog changes.
 */
it('keeps the Rust app league catalogs in step', function (string $file, array $leagues) {
    $exported = json_decode(file_get_contents(base_path("rust-worker/src/sports/{$file}")), true);

    expect($exported)->toBe($leagues);
})->with([
    'ESPN' => ['espn_leagues.json', EspnLeagueCatalog::LEAGUES],
    'TheSportsDB' => ['thesportsdb_leagues.json', TheSportsDbLeagueCatalog::LEAGUES],
]);
