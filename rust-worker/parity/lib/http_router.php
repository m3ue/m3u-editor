<?php

/**
 * The editor under PHP's built-in server (`php -S ... http_router.php`), for the http suite:
 * the real web code path (not the console's), against a parity database copy only, with the
 * cache and session kept in memory so nothing lands in the app's shared Redis.
 */
$prefix = getenv('PARITY_DB_PREFIX') ?: 'm3ue_parity';
$database = (string) getenv('DB_DATABASE');
if (! str_starts_with($database, $prefix.'_')) {
    http_response_code(500);
    echo "Refusing to serve {$database}: not a parity copy ({$prefix}_*)\n";

    return;
}

$root = dirname(__DIR__, 3);
require $root.'/vendor/autoload.php';
$app = require $root.'/bootstrap/app.php';
$app->booted(function (): void {
    config(['cache.default' => 'array', 'session.driver' => 'array']);
});
$app->handleRequest(Illuminate\Http\Request::capture());
