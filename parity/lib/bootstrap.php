<?php

use App\Services\RustWorker;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Contracts\Console\Kernel;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Notification;

/**
 * Boots the editor for a parity runner, against a parity database copy only.
 *
 * The runners exercise real jobs with the queue faked: every write must land in the copy the
 * harness made (`<prefix>_base`, `_php`, `_rust`), never in a working database.
 */
// The PHP app's checkout (parity.sh exports it), as this one no longer has it
$root = getenv('PARITY_PHP_EDITOR') ?: dirname(__DIR__, 2);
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

// parity.sh points the runners' Redis at its own database, so a job pushed outside the fakes
// lands there (and is reported) instead of on the editor's or the worker's real queue
if (getenv('REDIS_DB') !== getenv('PARITY_REDIS_DB') || getenv('REDIS_DB') === false) {
    fwrite(STDERR, "Refusing to run outside parity.sh: REDIS_DB is not the parity Redis database (PARITY_REDIS_DB)\n");
    exit(1);
}

Notification::fake();

// The PHP side runs the PHP jobs (the app hands them to the Rust worker on PostgreSQL); the
// options modes bind their own worker
if (method_exists(RustWorker::class, 'isEnabled')) {
    $phpOnly = Mockery::mock(RustWorker::class)->makePartial();
    $phpOnly->shouldReceive('isEnabled')->andReturnFalse();
    app()->instance(RustWorker::class, $phpOnly);
}

// The faked database notifications land in the copy's `notifications` table, as the Rust
// worker writes them, so the `notifications` snapshot can compare the two
register_shutdown_function(function (): void {
    foreach (Notification::sentNotifications() as $notifiableType => $notifiables) {
        foreach ($notifiables as $notifiableId => $byClass) {
            foreach ($byClass[DatabaseNotification::class] ?? [] as $sent) {
                DB::table('notifications')->insert([
                    'id' => $sent['notification']->id,
                    'type' => DatabaseNotification::class,
                    'notifiable_type' => $notifiableType,
                    'notifiable_id' => $notifiableId,
                    'data' => json_encode($sent['notification']->data),
                    'created_at' => now(),
                    'updated_at' => now(),
                ]);
            }
        }
    }
});
