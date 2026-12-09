<?php

use App\Jobs\RustWorker\PanelJobRequested;
use App\Jobs\RustWorker\TokenApiJobRequested;
use Illuminate\Contracts\Console\Kernel;
use Illuminate\Foundation\Bootstrap\LoadConfiguration;
use Illuminate\Http\Request;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Queue;
use Illuminate\Support\Facades\Storage;

/**
 * The editor under PHP's built-in server (`php -S ... http_router.php`), for the http suite:
 * the real web code path (not the console's), against a parity database copy only, with the
 * session kept in memory, the cache on the suite's own Redis database (as the worker's), the
 * `local` disk at PARITY_LOCAL_DISK, the clock at PARITY_NOW and TMDB at PARITY_TMDB_URL.
 * With PARITY_EDITOR_JOBS, it also runs the editor jobs the worker queued (see below).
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
$app->afterBootstrapping(LoadConfiguration::class, function ($app): void {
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
        Storage::forgetDisk('local');
    }
    // TMDB's API is the api-tester's parity TMDB (the Rust server's TMDB_BASE_URL)
    if ($tmdb = getenv('PARITY_TMDB_URL')) {
        Http::fake(function ($request) use ($tmdb) {
            if (! str_starts_with($request->url(), 'https://api.themoviedb.org/')) {
                return null;
            }
            $curl = curl_init(str_replace('https://api.themoviedb.org', $tmdb, $request->url()));
            curl_setopt($curl, CURLOPT_RETURNTRANSFER, true);
            $body = curl_exec($curl);

            return Http::response($body, curl_getinfo($curl, CURLINFO_HTTP_CODE), ['Content-Type' => 'application/json']);
        });
    }
    if ($now = getenv('PARITY_NOW')) {
        Carbon\Carbon::setTestNow(Carbon\Carbon::parse($now)->setTimezone(config('app.timezone')));
    }
});

// The editor beside the worker (PARITY_EDITOR_JOBS, on the worker's copy): runs the editor
// jobs the worker handed back (PanelJobRequested, TokenApiJobRequested) as the editor's queue
// would, so what they do inline lands as the PHP side's request did it. Their queued jobs are
// dropped as the PHP side's are; the worker's other editor callbacks are dropped unrun.
if (getenv('PARITY_EDITOR_JOBS') && parse_url($_SERVER['REQUEST_URI'] ?? '', PHP_URL_PATH) === '/__parity/editor-jobs') {
    $app->make(Kernel::class)->bootstrap();
    $handOffs = [PanelJobRequested::class.'@handle', TokenApiJobRequested::class.'@handle'];
    $queue = Queue::connection('redis');
    $ran = 0;
    while ($job = $queue->pop('default')) {
        if (! in_array($job->getName(), $handOffs, true)) {
            $job->delete();

            continue;
        }
        try {
            $job->fire();
            $ran++;
        } catch (Throwable $e) {
            report($e);
            $job->delete();
        }
    }
    echo $ran;

    return;
}
$app->handleRequest(Request::capture());
