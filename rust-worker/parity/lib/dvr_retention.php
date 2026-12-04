<?php

/**
 * The dvr-retention suite: DvrRetentionCleanup (DvrRetentionService::runAll()) over two DVR
 * settings whose recordings sit in a local disk per side (PHP's and the worker's), in PHP or
 * as the options the editor hands the Rust worker. The clock is frozen at each case's time.
 *
 * Usage: DB_DATABASE=<copy> php dvr_retention.php setup <user_id> <root>...
 *        DB_DATABASE=<copy> php dvr_retention.php php <case> <root>
 *        DB_DATABASE=<copy> php dvr_retention.php options <case> <root> <out.json>
 *
 * Setting 1 (enabled, 2 GB quota, 30 days): rules sharing a series key (two limits, and one
 * vetoed by an unlimited rule), a keyed-out rule ("0"), ghost rows, a file two recordings
 * share, a file a disabled setting still uses, a directory where a file should be (it can't
 * be deleted), files missing for a day and for weeks, and sizes only on record. Setting 2
 * (enabled, no quota) only trims by age. A disabled setting on another disk has a recording at
 * an expired file's path. The cases run in order on one database: "unmounted" (the disk is an
 * empty directory), "partial" (two of its files are there), "first", and "later" eight days on,
 * after one missing file came back.
 */

use App\Jobs\DvrRetentionCleanup;
use App\Services\DvrRetentionService;
use App\Services\RustWorker;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Carbon;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Str;

require __DIR__.'/bootstrap.php';

$mode = $argv[1];
$t0 = Carbon::parse('2026-12-07 14:23:45');
$mb = 1024 * 1024;

/** A file of $bytes (sparse) under every root. */
$file = function (array $roots, string $path, int $bytes): void {
    foreach ($roots as $root) {
        @mkdir(dirname("{$root}/{$path}"), 0777, true);
        $handle = fopen("{$root}/{$path}", 'w');
        ftruncate($handle, $bytes);
        fclose($handle);
    }
};

if ($mode === 'setup') {
    // The rows' timestamps at the first case's clock, so they don't depend on when the run was
    Carbon::setTestNow($t0);
    $user = (int) $argv[2];
    $roots = array_slice($argv, 3);
    $setting = DB::table('dvr_settings')->insertGetId(['user_id' => $user, 'enabled' => true, 'storage_disk' => 'dvr', 'global_disk_quota_gb' => 2, 'retention_days' => 30, 'created_at' => now(), 'updated_at' => now()]);
    $aged = DB::table('dvr_settings')->insertGetId(['user_id' => $user, 'enabled' => true, 'storage_disk' => '', 'global_disk_quota_gb' => null, 'retention_days' => 10, 'created_at' => now(), 'updated_at' => now()]);
    $disabled = DB::table('dvr_settings')->insertGetId(['user_id' => $user, 'enabled' => false, 'storage_disk' => 'dvr', 'retention_days' => 1, 'created_at' => now(), 'updated_at' => now()]);

    $rule = fn (int $setting, ?string $key, ?int $keep): int => DB::table('dvr_recording_rules')->insertGetId(['user_id' => $user, 'dvr_setting_id' => $setting, 'series_key' => $key, 'keep_last' => $keep, 'created_at' => now(), 'updated_at' => now()]);
    $news = $rule($setting, 'news', 2);
    $rule($setting, 'news', 3);
    $rule($setting, 'drama', 1);
    $rule($setting, 'drama', null);
    $keyless = $rule($setting, '0', 2);

    $recording = function (int $setting, array $values) use ($user): int {
        return DB::table('dvr_recordings')->insertGetId(array_merge([
            'uuid' => Str::uuid()->toString(), 'user_id' => $user, 'dvr_setting_id' => $setting, 'status' => 'completed',
            'title' => 'Recording', 'scheduled_start' => '2026-11-01 10:00:00+00', 'scheduled_end' => '2026-11-01 11:00:00+00',
            'created_at' => now(), 'updated_at' => now(),
        ], $values));
    };
    $day = fn (int $daysAgo, int $hour = 10): string => $t0->copy()->subDays($daysAgo)->setTime($hour, 0)->utc()->format('Y-m-d H:i:sP');

    // News: five episodes (the two limits keep three)
    for ($i = 0; $i < 5; $i++) {
        $file($roots, "News/news-{$i}.ts", 120 * $mb);
        $recording($setting, ['title' => "News {$i}", 'series_key' => 'news', 'dvr_recording_rule_id' => $news, 'file_path' => "News/news-{$i}.ts", 'file_size_bytes' => 100 * $mb, 'scheduled_start' => $day(20 - $i), 'actual_end' => $day(20 - $i, 11)]);
    }
    // Drama: an unlimited rule protects all four
    for ($i = 0; $i < 4; $i++) {
        $file($roots, "Drama/drama-{$i}.mkv", 300 * $mb);
        $recording($setting, ['title' => "Drama {$i}", 'series_key' => 'drama', 'file_path' => "Drama/drama-{$i}.mkv", 'scheduled_start' => $day(25 - $i), 'actual_end' => $day(25 - $i, 11)]);
    }
    // The keyed-out rule trims its own three to two
    for ($i = 0; $i < 3; $i++) {
        $file($roots, "Misc/misc-{$i}.ts", 50 * $mb);
        $recording($setting, ['title' => "Misc {$i}", 'dvr_recording_rule_id' => $keyless, 'file_path' => "Misc/misc-{$i}.ts", 'scheduled_start' => $day(5 + $i), 'actual_end' => $day(5 + $i, 11)]);
    }
    // Ghost rows, an old recording past 30 days, and one with no end time
    $recording($setting, ['title' => 'Ghost', 'file_path' => null]);
    $recording($setting, ['title' => 'Ghost 2', 'file_path' => null, 'series_key' => 'news']);
    $file($roots, 'Old/old.ts', 80 * $mb);
    $recording($setting, ['title' => 'Old', 'file_path' => 'Old/old.ts', 'actual_end' => $day(45)]);
    $file($roots, 'Open/open.ts', 200 * $mb);
    $recording($setting, ['title' => 'Open ended', 'file_path' => 'Open/open.ts', 'file_size_bytes' => 10]);
    // A file two recordings share, and one a disabled setting's recording still uses
    $file($roots, 'Shared/movie.ts', 500 * $mb);
    $recording($setting, ['title' => 'Movie', 'file_path' => 'Shared/movie.ts', 'actual_end' => $day(12)]);
    $recording($setting, ['title' => 'Movie again', 'file_path' => 'Shared/movie.ts', 'actual_end' => $day(11)]);
    $file($roots, 'Kept/kept.ts', 400 * $mb);
    $recording($setting, ['title' => 'Kept', 'file_path' => 'Kept/kept.ts', 'actual_end' => $day(14)]);
    $recording($disabled, ['title' => 'Kept elsewhere', 'file_path' => 'Kept/kept.ts', 'status' => 'completed']);
    // A directory where the file should be: present, but it can't be deleted
    foreach ($roots as $root) {
        @mkdir("{$root}/Stuck/stuck.ts", 0777, true);
    }
    $recording($setting, ['title' => 'Stuck', 'file_path' => 'Stuck/stuck.ts', 'file_size_bytes' => 700 * $mb, 'actual_end' => $day(13)]);
    // Missing: newly, for two days (stays), for weeks (gone once the grace passes); one comes back later
    $recording($setting, ['title' => 'Missing new', 'file_path' => 'Missing/new.ts', 'file_size_bytes' => 900 * $mb, 'actual_end' => $day(9)]);
    $recording($setting, ['title' => 'Missing recent', 'file_path' => 'Missing/recent.ts', 'actual_end' => $day(8), 'file_missing_since' => $t0->copy()->subDays(2)->utc()->format('Y-m-d H:i:s')]);
    $recording($setting, ['title' => 'Missing long', 'file_path' => 'Missing/long.ts', 'actual_end' => $day(7), 'file_missing_since' => $t0->copy()->subDays(20)->utc()->format('Y-m-d H:i:s')]);
    $recording($setting, ['title' => 'Returns', 'file_path' => 'Missing/returns.ts', 'actual_end' => $day(6), 'file_missing_since' => $t0->copy()->subDays(1)->utc()->format('Y-m-d H:i:s')]);
    // Failed recordings are never touched
    $recording($setting, ['title' => 'Failed', 'status' => 'failed', 'file_path' => 'News/news-0.ts']);

    // A disabled setting on another disk with a recording at the same path as an expired one:
    // not the same file, so it doesn't keep it
    $archive = DB::table('dvr_settings')->insertGetId(['user_id' => $user, 'enabled' => false, 'storage_disk' => 'archive', 'created_at' => now(), 'updated_at' => now()]);
    $recording($archive, ['title' => 'Old elsewhere', 'file_path' => 'Old/old.ts']);

    // The age-only setting (on the default disk)
    for ($i = 0; $i < 3; $i++) {
        $file($roots, "Aged/aged-{$i}.ts", 10 * $mb);
        $recording($aged, ['title' => "Aged {$i}", 'file_path' => "Aged/aged-{$i}.ts", 'actual_end' => $day(8 + 2 * $i)]);
    }

    return;
}

[$case, $root] = [$argv[2], $argv[3]];
$now = $case === 'later' ? $t0->copy()->addDays(8) : $t0->copy();
Carbon::setTestNow($now);
if ($case === 'later') {
    $file([$root], 'Missing/returns.ts', 60 * $mb);
}
// The storage unmounted (an empty directory), or partly mounted (two of its files)
if ($case === 'unmounted' || $case === 'partial') {
    $mounted = "{$root}-{$case}";
    @mkdir($mounted, 0777, true);
    if ($case === 'partial') {
        foreach (['News/news-4.ts', 'Aged/aged-0.ts'] as $path) {
            $file([$mounted], $path, filesize("{$root}/{$path}"));
        }
    }
    $root = $mounted;
}
config(['filesystems.disks.dvr.root' => $root]);

if ($mode === 'php') {
    (new DvrRetentionCleanup)->handle(app(DvrRetentionService::class));
} elseif ($mode === 'options') {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $worker->shouldReceive('push')->once()->andReturnUsing(function (string $job, array $data) use ($argv, $now): string {
        $options = $data['options'] + ['now' => $now->format('Y-m-d\TH:i:s.uP')];
        file_put_contents($argv[4], json_encode($options, JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));

        return 'parity';
    });
    app()->instance(RustWorker::class, $worker);
    $job = new DvrRetentionCleanup;
    $job->setJob(Mockery::mock(Job::class));
    $job->handle(app(DvrRetentionService::class));
}
