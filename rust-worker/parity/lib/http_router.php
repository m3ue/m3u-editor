<?php

/**
 * The editor under PHP's built-in server (`php -S ... http_router.php`), for the http suite:
 * the real web code path (not the console's), against a parity database copy only, with the
 * cache and session kept in memory so nothing lands in the app's shared Redis, the `local` disk
 * at PARITY_LOCAL_DISK and the clock at PARITY_NOW. The rate limiter is resolved before the
 * cache moves, so it stays on Redis: the suite starts the server on Redis databases of its own.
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
    // Production renders an uncaught exception as `{"message":"Server Error"}`. Queued jobs and
    // broadcasts are dropped so nothing reaches the app's queues.
    config([
        'cache.default' => 'array', 'session.driver' => 'array', 'app.debug' => false,
        'queue.connections.parity_null' => ['driver' => 'null'], 'queue.default' => 'parity_null',
        'broadcasting.default' => 'null',
    ]);
    // The suite's own disk and clock (the Rust server gets the same)
    if ($disk = getenv('PARITY_LOCAL_DISK')) {
        config(['filesystems.disks.local.root' => $disk]);
        Illuminate\Support\Facades\Storage::forgetDisk('local');
    }
    if ($now = getenv('PARITY_NOW')) {
        Carbon\Carbon::setTestNow(Carbon\Carbon::parse($now)->setTimezone(config('app.timezone')));
    }
});
$app->handleRequest(Illuminate\Http\Request::capture());
