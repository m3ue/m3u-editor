<?php

use App\Jobs\SweepArrCacheFailback;
use App\Models\Plugin;
use Illuminate\Console\Command;
use Illuminate\Console\Scheduling\CallbackEvent;
use Illuminate\Support\Facades\Artisan;
use Illuminate\Support\Facades\Schedule;

/*
 * Register schedules
 */

// The frequent checks below run inside the schedule:run process rather than each
// booting its own `php artisan` process. Most runs find nothing to do in a few
// milliseconds, so the boot was nearly all of their CPU. The lock expires after
// 15 minutes rather than a day: a fatal error now ends the whole schedule:run
// process, which then can't release the lock itself.
$inProcess = fn (string $command): CallbackEvent => Schedule::call(fn (): bool => Artisan::call($command) === Command::SUCCESS)
    ->name($command)
    ->withoutOverlapping(15);

// Cleanup old/stale job batches
Schedule::command('app:flush-jobs-table')
    ->twiceDaily();

// Check for updates
Schedule::command('app:update-check')
    ->hourly();

// These run in the Rust app's schedule (rust-worker/src/console/schedule.rs):
// - app:refresh-playlist, app:refresh-epg, app:refresh-media-server-integrations
// - app:run-scheduled-backups
// - app:refresh-sports-aed-epg, app:epg-cache-health-check, app:refresh-playlist-profiles
// - m3u-proxy:register-webhook
// - app:resolve-pending-aiostreams-candidates, app:close-abandoned-stream-history
// - networks:regenerate-schedules
// - app:dvr-scheduler-tick and the DVR retention cleanup

// Refresh TMDB dynamic groups (trending/popular/etc.) independent of playlist syncs
Schedule::command('app:refresh-dynamic-groups')
    ->dailyAt('04:15')
    ->withoutOverlapping();

// Cleanup logos
Schedule::command('app:logo-cleanup --force')
    ->daily()
    ->withoutOverlapping();

// Prune failed jobs
Schedule::command('queue:prune-failed --hours=48')
    ->daily();

if (config('cached_content.enabled', true)) {
    // Cached content cleanup: remove files whose channel/episode left its playlist
    // (playlists in "automatic" retention mode), then rows that never got a file.
    Schedule::command('cache:cleanup')
        ->dailyAt('03:00')
        ->withoutOverlapping();

    Schedule::command('cache:cleanup-orphans')
        ->dailyAt('03:30')
        ->withoutOverlapping();

    // Arr cache failback: hand arr-sourced cache requests the arr can't deliver
    // (failed download, or not downloaded or downloading within 24h) to the provider.
    Schedule::job(new SweepArrCacheFailback)
        ->everyTenMinutes()
        ->withoutOverlapping();
}

// Prune old notifications
Schedule::command('app:prune-old-notifications --days=7')
    ->daily();

// Prune old model history (also handles DeviceAuthorization via its Prunable trait)
Schedule::command('model:prune')->daily();

// Start the Horizon supervisors of optional features (DVR, SchedulesDirect, AIOStreams,
// plugins, cached content) that Horizon left out at startup, once the feature is used
// or a job is queued for it. See OptionalQueueSupervisors.
$inProcess('app:start-optional-queue-supervisors')
    ->everyMinute();

// Notify playlist owners when Xtream subscriptions are nearing expiry
$inProcess('app:check-subscription-expirations')
    ->dailyAt('09:00');

if (config('plugins.enabled', true)) {
    // Run scheduled plugin invocations. Kept as its own process: it loads plugin code to
    // ask each plugin what's due, and a plugin that exits or runs out of memory must not
    // take down schedule:run and skip the checks after it (e.g. the DVR scheduler tick).
    // Only started when a plugin could have something due: most installs have no scheduled
    // plugin, and the check is one indexed query instead of a process boot every minute. If
    // the check itself fails, the command runs as before so the failure stays visible.
    Schedule::command('plugins:run-scheduled')
        ->everyMinute()
        ->withoutOverlapping()
        ->when(function (): bool {
            try {
                return Plugin::query()->runnableScheduled()->exists();
            } catch (Throwable) {
                return true;
            }
        });

    // Mark abandoned plugin runs stale so operators can resume them.
    $inProcess('plugins:recover-stale-runs')
        ->everyMinute();

    // Check for plugin updates from GitHub repositories
    if (config('plugins.update_check.enabled', true)) {
        $updateFrequencyHours = max(1, (int) config('plugins.update_check.frequency_hours', 4));
        Schedule::command('plugins:check-updates')
            ->cron("0 */{$updateFrequencyHours} * * *")
            ->withoutOverlapping();
    }
}
