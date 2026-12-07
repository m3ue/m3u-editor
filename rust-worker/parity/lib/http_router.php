<?php

/**
 * The editor under PHP's built-in server (`php -S ... http_router.php`), for the http suite:
 * the real web code path (not the console's), against a parity database copy only, with the
 * session kept in memory, the cache on the suite's own Redis database (as the worker's), the
 * `local` disk at PARITY_LOCAL_DISK, the clock at PARITY_NOW and TMDB at PARITY_TMDB_URL.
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
// Laravel Boost's local-only browser logger script, which production pages don't carry
$app->afterBootstrapping(Illuminate\Foundation\Bootstrap\LoadConfiguration::class, function ($app): void {
    $app['config']->set('boost.browser_logs_watcher', false);
});
$app->booted(function (): void {
    // Production renders an uncaught exception as `{"message":"Server Error"}`. Queued jobs and
    // broadcasts are dropped so nothing reaches the app's queues.
    config([
        'cache.default' => 'redis', 'session.driver' => 'array', 'app.debug' => false,
        'queue.connections.parity_null' => ['driver' => 'null'], 'queue.default' => 'parity_null',
        'broadcasting.default' => 'null',
    ]);
    // The suite's own disk and clock (the Rust server gets the same)
    if ($disk = getenv('PARITY_LOCAL_DISK')) {
        config(['filesystems.disks.local.root' => $disk]);
        Illuminate\Support\Facades\Storage::forgetDisk('local');
    }
    // TMDB's API is the api-tester's parity TMDB (the Rust server's TMDB_BASE_URL)
    if ($tmdb = getenv('PARITY_TMDB_URL')) {
        Illuminate\Support\Facades\Http::fake(function ($request) use ($tmdb) {
            if (! str_starts_with($request->url(), 'https://api.themoviedb.org/')) {
                return null;
            }
            $curl = curl_init(str_replace('https://api.themoviedb.org', $tmdb, $request->url()));
            curl_setopt($curl, CURLOPT_RETURNTRANSFER, true);
            $body = curl_exec($curl);

            return Illuminate\Support\Facades\Http::response($body, curl_getinfo($curl, CURLINFO_HTTP_CODE), ['Content-Type' => 'application/json']);
        });
    }
    if ($now = getenv('PARITY_NOW')) {
        Carbon\Carbon::setTestNow(Carbon\Carbon::parse($now)->setTimezone(config('app.timezone')));
    }
});
$app->handleRequest(Illuminate\Http\Request::capture());
