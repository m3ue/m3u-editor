<?php

use Illuminate\Contracts\Console\Kernel;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Notification;

/**
 * Boots the editor for a parity runner, against a parity database copy only.
 *
 * The runners exercise real jobs with the queue faked: every write must land in the copy the
 * harness made (`<prefix>_base`, `_php`, `_rust`), never in a working database.
 */
$root = dirname(__DIR__, 3);
require $root.'/vendor/autoload.php';
$app = require $root.'/bootstrap/app.php';
$app->make(Kernel::class)->bootstrap();

// Keep bench state out of the app's shared cache (config/cache.php defaults to Redis)
config(['cache.default' => 'array']);

$prefix = getenv('PARITY_DB_PREFIX') ?: 'm3ue_parity';
$database = DB::connection()->getDatabaseName();
if (! str_starts_with($database, $prefix.'_')) {
    fwrite(STDERR, "Refusing to run against {$database}: not a parity copy ({$prefix}_*)\n");
    exit(1);
}

Notification::fake();

// The PHP side runs the PHP jobs (the app hands them to the Rust worker on PostgreSQL); the
// options modes bind their own worker
if (method_exists(App\Services\RustWorker::class, 'isEnabled')) {
    $phpOnly = Mockery::mock(App\Services\RustWorker::class)->makePartial();
    $phpOnly->shouldReceive('isEnabled')->andReturnFalse();
    app()->instance(App\Services\RustWorker::class, $phpOnly);
}
