<?php

/**
 * Runs a dumped ProcessM3uImportComplete in PHP (the queue faked).
 * Usage: DB_DATABASE=<copy> php complete.php <job.ser>
 */

use Illuminate\Support\Facades\Bus;

require __DIR__.'/bootstrap.php';

Bus::fake();
$job = unserialize(file_get_contents($argv[1]));
$started = microtime(true);
app()->call([$job, 'handle']);
printf("  PHP completion %.2fs\n", microtime(true) - $started);
