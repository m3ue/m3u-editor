<?php

namespace App\Jobs;

use App\Enums\EpgSourceType;
use App\Enums\Status;
use App\Events\SyncCompleted;
use App\Exceptions\SchedulesDirectAuthBlockedException;
use App\Exceptions\SchedulesDirectRateLimitException;
use App\Jobs\Middleware\SkipIfSyncReset;
use App\Models\Epg;
use App\Services\RustWorker;
use App\Services\SchedulesDirectService;
use Carbon\Carbon;
use Carbon\CarbonInterface;
use Exception;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\Storage;

class ProcessEpgImport implements ShouldQueue
{
    use Queueable;

    // Don't retry the job on failure
    public $tries = 1;

    // Delete the job if the model is missing
    public $deleteWhenMissingModels = true;

    // Giving a timeout of 60 minutes to the Job to process the file
    public $timeout = 60 * 60;

    // When the import was queued (microtime); null for jobs queued before this was tracked
    public ?float $queuedAt = null;

    /**
     * Create a new job instance.
     */
    public function __construct(
        public Epg $epg,
        public ?bool $force = false,
    ) {
        $this->queuedAt = microtime(true);

        // SchedulesDirect syncs share a single external account/API per user, and
        // running more than one at a time for the same account gets it rate-limited
        // or blocked by SD. Route them onto a dedicated queue that Horizon runs with
        // maxProcesses = 1 (see config/horizon.php) so concurrency is enforced by the
        // queue itself rather than app-level locking. M3U/XML imports are unaffected
        // and continue to run on the default/import queues with full concurrency.
        // With SchedulesDirect disabled its supervisor isn't running, so the job stays
        // on the default queue where handle() drops it instead of waiting forever.
        if ($epg->source_type === EpgSourceType::SCHEDULES_DIRECT && ! $epg->isSchedulesDirectDisabled()) {
            $this->onQueue('schedules-direct');
        }
    }

    /**
     * Skip the import, and the chain it starts, once the user resets the EPG
     * after it was queued.
     *
     * @return array<int, object>
     */
    public function middleware(): array
    {
        return $this->queuedAt !== null ? [$this->syncResetGuard()] : [];
    }

    /**
     * Guard for this import's jobs. Imports queued before queuedAt was tracked
     * only guard the chain they start, from now on.
     */
    private function syncResetGuard(): SkipIfSyncReset
    {
        return new SkipIfSyncReset(Epg::class, $this->epg->id, $this->queuedAt ?? microtime(true));
    }

    /**
     * Execute the job.
     */
    public function handle(SchedulesDirectService $service): void
    {
        if ($this->epg->isSchedulesDirectDisabled()) {
            Log::info('ProcessEpgImport: SchedulesDirect is disabled, skipping sync', [
                'epg_id' => $this->epg->id,
                'name' => $this->epg->name,
            ]);

            return;
        }

        if (! $this->force) {
            // Don't update if currently processing
            if ($this->epg->processing) {
                Log::info('ProcessEpgImport: EPG is currently processing, skipping refresh', [
                    'epg_id' => $this->epg->id,
                    'name' => $this->epg->name,
                ]);

                return;
            }

            // Check if auto sync is enabled, or the EPG hasn't been synced yet
            if (! $this->epg->auto_sync && $this->epg->synced) {
                return;
            }
        }

        // Update the EPG status to processing
        $this->epg->update([
            'processing' => true,
            'status' => Status::Processing,
            'processing_started_at' => now(),
            'processing_phase' => 'import',
            'errors' => null,
            'progress' => 0,
        ]);

        // Flag job start time
        $start = now();

        // Resolve the XMLTV file (https://wiki.xmltv.org/index.php/XMLTVFormat) for the worker
        try {
            $epg = $this->epg;

            // The worker imports every other EPG itself (epg.process-import)
            $filePath = null;
            if ($epg->source_type === EpgSourceType::SCHEDULES_DIRECT) {
                if (! $epg->hasSchedulesDirectCredentials()) {
                    $this->failImport('Invalid SchedulesDirect credentials. Unable to get results from the API. Please check the credentials and try again.');

                    return;
                } else {
                    // Sync the EPG data from SchedulesDirect
                    // Notify user we're starting the sync...
                    Notification::make()
                        ->info()
                        ->title('Starting SchedulesDirect Data Sync')
                        ->body("SchedulesDirect Data Sync started for EPG \"{$epg->name}\".")
                        ->broadcast($epg->user)
                        ->sendToDatabase($epg->user);

                    $shouldSync = true;
                    if (! $this->force) {
                        // If not forcing, check last modified time
                        $lastModified = Storage::disk('local')->exists($epg->file_path)
                            ? Storage::disk('local')->lastModified($epg->file_path)
                            : null;

                        if ($lastModified) {
                            $lastModifiedTime = Carbon::createFromTimestamp($lastModified);
                            $lastModifiedTime->addMinutes(10); // Add 10 minutes to last modified time
                            if (! $lastModifiedTime->isPast()) { // If modified within the last 10 minutes, skip
                                $shouldSync = false;
                            }
                        }
                    }
                    if ($shouldSync) {
                        $service->syncEpgData($epg);
                    }

                    // Calculate the time taken to complete the import
                    $completedIn = $start->diffInSeconds(now());
                    $completedInRounded = round($completedIn, 2);

                    // Notify user of success
                    Notification::make()
                        ->success()
                        ->title('SchedulesDirect Data Synced')
                        ->body("SchedulesDirect Data Synced successfully for EPG \"{$epg->name}\". Completed in {$completedInRounded} seconds. Now parsing data and generating EPG cache...")
                        ->broadcast($epg->user)
                        ->sendToDatabase($epg->user);

                    // After syncing, the XML file should be available
                    if (Storage::disk('local')->exists($epg->file_path)) {
                        $filePath = Storage::disk('local')->path($epg->file_path);
                    }
                }
            }

            // Update progress
            $epg->update(['progress' => 5]); // set to 5% to start

            if (! $filePath) {
                $this->failImport('Invalid EPG file. Unable to read or download your EPG file. Please check the URL or uploaded file and try again.');

                return;
            }

            // The Rust worker parses and upserts the channels, then queues the completion (or
            // failure) handling back onto the import queue
            $epg->update(['progress' => 10]);
            app(RustWorker::class)->importEpgChannels($epg, $filePath, null, $this->queuedAt ?? microtime(true), $start);

        } catch (SchedulesDirectRateLimitException $e) {
            // Schedules Direct login limit (4009/4010) or server-error backoff.
            // The cooldown is already recorded on the EPG, so do NOT run the
            // 60/120/180s resync ladder: that is exactly what exhausts the
            // provider's daily limit. A server-error backoff instead retries once
            // the backoff ends, when the EPG allows automatic resyncs.
            // Show one actionable notification with the next eligible retry time.
            $retryAt = $e->retryAt;

            logger()->warning("SchedulesDirect paused for \"{$this->epg->name}\" ({$e->reason}); cooldown until {$retryAt->toIso8601String()}");

            // Server and unrecognised errors are real failures, so they keep the
            // danger notification and the opt-in resync; limits are a warning.
            $isFailure = in_array($e->reason, [SchedulesDirectRateLimitException::REASON_SERVER_ERROR, SchedulesDirectRateLimitException::REASON_LOGIN_FAILED], true);

            $this->failSchedulesDirectSync($e->userTitle($this->epg->name), $e->userMessage(), danger: $isFailure);

            if ($isFailure) {
                static::scheduleResyncIfNeeded($this->epg, $retryAt);
            }
        } catch (SchedulesDirectAuthBlockedException $e) {
            // Schedules Direct permanently rejected the login (expired, invalid
            // user, disabled or inactive). Retrying cannot succeed, so scheduled
            // syncs stop until the user updates the credentials or retries.
            logger()->warning("SchedulesDirect login rejected for \"{$this->epg->name}\" (code {$e->getCode()}); scheduled syncs stopped");

            $this->failSchedulesDirectSync("SchedulesDirect login rejected for \"{$this->epg->name}\"", $e->getMessage());
        } catch (Exception $e) {
            $this->failImport($e->getMessage());
        }

    }

    /**
     * Mark a Schedules Direct sync as failed with one notification (a warning,
     * or danger for real failures) and no resync. The caller decides whether a
     * retry is allowed.
     */
    private function failSchedulesDirectSync(string $title, string $error, bool $danger = false): void
    {
        Notification::make()
            ->status($danger ? 'danger' : 'warning')
            ->title($title)
            ->body($error)
            ->broadcast($this->epg->user);
        Notification::make()
            ->status($danger ? 'danger' : 'warning')
            ->title($title)
            ->body($error)
            ->sendToDatabase($this->epg->user);

        $this->epg->update([
            'status' => Status::Failed,
            'synced' => now(),
            'errors' => $error,
            'progress' => 100,
            'processing' => false,
            'processing_started_at' => null,
            'processing_phase' => null,
        ]);

        event(new SyncCompleted($this->epg));
    }

    /**
     * Mark the import as failed, notify the owner and queue a resync when the EPG allows it.
     * The Rust worker fails its own imports the same way (rust-worker/src/epg/import.rs).
     */
    public function failImport(string $error): void
    {
        logger()->error("Error processing \"{$this->epg->name}\": {$error}");

        Notification::make()
            ->danger()
            ->title("Error processing \"{$this->epg->name}\"")
            ->body('Please view your notifications for details.')
            ->broadcast($this->epg->user);
        Notification::make()
            ->danger()
            ->title("Error processing \"{$this->epg->name}\"")
            ->body($error)
            ->sendToDatabase($this->epg->user);

        $this->epg->update([
            'status' => Status::Failed,
            'synced' => now(),
            'errors' => $error,
            'progress' => 100,
            'processing' => false,
            'processing_started_at' => null,
            'processing_phase' => null,
        ]);

        event(new SyncCompleted($this->epg));

        static::scheduleResyncIfNeeded($this->epg);
    }

    /**
     * Schedule an automatic resync with linear backoff if the EPG is configured for it.
     * Returns true if a retry was dispatched (caller should skip further processing).
     *
     * @param  CarbonInterface|null  $at  run the retry at this time instead of the linear backoff delay
     */
    public static function scheduleResyncIfNeeded(Epg $epg, ?CarbonInterface $at = null): bool
    {
        $epg->refresh();

        if (! $epg->auto_resync_on_failure || $epg->resync_attempt >= $epg->auto_resync_retries) {
            return false;
        }

        $newAttempt = $epg->resync_attempt + 1;
        $delaySeconds = $at ? max(1, (int) ceil(now()->diffInSeconds($at, false))) : $newAttempt * 60;

        $epg->update(['resync_attempt' => $newAttempt]);

        Log::info("ProcessEpgImport: scheduling resync attempt {$newAttempt}/{$epg->auto_resync_retries} for EPG {$epg->id} in {$delaySeconds}s");

        Notification::make()
            ->warning()
            ->title('EPG resync queued')
            ->body("Retry {$newAttempt} of {$epg->auto_resync_retries} scheduled for \"{$epg->name}\" (delay: {$delaySeconds}s).")
            ->sendToDatabase($epg->user);

        self::queueResync($epg, $delaySeconds);

        return true;
    }

    /**
     * Queue a forced re-import of the EPG after `$delaySeconds` (the worker's
     * `epg.process-import`, timed now so a reset in the meantime drops it).
     */
    public static function queueResync(Epg $epg, int $delaySeconds): void
    {
        app(RustWorker::class)->processEpgImport($epg, force: true, delaySeconds: $delaySeconds);
    }
}
