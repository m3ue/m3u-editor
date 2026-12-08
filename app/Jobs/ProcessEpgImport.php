<?php

namespace App\Jobs;

use App\Enums\EpgSourceType;
use App\Enums\Status;
use App\Events\SyncCompleted;
use App\Exceptions\SchedulesDirectAuthBlockedException;
use App\Exceptions\SchedulesDirectRateLimitException;
use App\Jobs\Middleware\SkipIfSyncReset;
use App\Models\Epg;
use App\Models\EpgChannel;
use App\Services\RustWorker;
use App\Services\SchedulesDirectService;
use App\Traits\ProviderRequestDelay;
use Carbon\Carbon;
use Carbon\CarbonInterface;
use Exception;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\File;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\Storage;
use Illuminate\Support\Str;
use XMLReader;
use XMLWriter;

class ProcessEpgImport implements ShouldQueue
{
    use ProviderRequestDelay;
    use Queueable;

    // Don't retry the job on failure
    public $tries = 1;

    // Default user agent to use for HTTP requests
    // Used when user agent is not set in the EPG
    public $userAgent = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/115.0.0.0 Safari/537.36';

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

        // Path of a fresh URL download that hasn't replaced the guide file yet
        $downloadPath = null;

        // Resolve the XMLTV file (https://wiki.xmltv.org/index.php/XMLTVFormat) for the worker
        try {
            $epg = $this->epg;

            if ($epg->isMerged()) {
                $this->processMergedEpg($epg, $start);

                return;
            }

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
            } elseif ($epg->url && str_starts_with($epg->url, 'http')) {
                // Normalize the EPG url and get the filename
                $url = str($epg->url)->replace(' ', '%20');

                // We need to grab the file contents first and set to temp file
                $verify = ! $epg->disable_ssl_verification;
                $userAgent = empty($epg->user_agent) ? $this->userAgent : $epg->user_agent;

                // Make sure the directory exists
                Storage::disk('local')->makeDirectory($epg->folder_path);

                // Download next to the current guide file. It only replaces that file once the
                // import has found channels in it, so a failed, truncated or non-XMLTV download
                // never overwrites the last good guide data (and its cache stays valid).
                $downloadPath = "{$epg->file_path}.download";
                Storage::disk('local')->delete($downloadPath);
                $response = $this->withProviderThrottling(fn () => Http::withUserAgent($userAgent)
                    ->sink(Storage::disk('local')->path($downloadPath))
                    ->withOptions(['verify' => $verify])
                    ->timeout(config('dev.epg_download_timeout', 900)) // set timeout based on config
                    ->throw()->get($url->toString()));

                if ($response->ok() && Storage::disk('local')->exists($downloadPath)) {
                    $filePath = Storage::disk('local')->path($downloadPath);
                } else {
                    $filePath = null;
                }
            } else {
                // Get uploaded file contents
                $uploadPath = is_array($epg->uploads) ? ($epg->uploads[0] ?? null) : $epg->uploads;
                if ($uploadPath && Storage::disk('local')->exists($uploadPath)) {
                    $filePath = Storage::disk('local')->path($uploadPath);
                } elseif ($epg->url) {
                    $filePath = $epg->url;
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
            app(RustWorker::class)->importEpgChannels($epg, $filePath, $downloadPath, $this->queuedAt ?? microtime(true), $start);

            // The worker's completion now owns the download: it becomes the guide file or is dropped
            $downloadPath = null;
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
        } finally {
            // Drop a download that never became the guide file (failed, truncated or not XMLTV)
            if ($downloadPath !== null) {
                Storage::disk('local')->delete($downloadPath);
            }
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
     * Also used by App\Jobs\RustWorker\EpgChannelsImportFailed for the Rust worker's import.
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
     * Queue a forced re-import of the EPG after `$delaySeconds`. The Rust worker waits out
     * the delay, then hands it back (PanelJobRequested's `process_epg_import`) with the time
     * it was queued, so a reset in the meantime still drops it.
     */
    public static function queueResync(Epg $epg, int $delaySeconds): void
    {
        app(RustWorker::class)->requestEditorJob('process_epg_import', [
            'epg_id' => $epg->id,
            'queued_at' => microtime(true),
        ], $delaySeconds);
    }

    private function resolveEpgSourceFilePath(Epg $epg): ?string
    {
        if ($epg->isMerged() || $epg->source_type === EpgSourceType::SCHEDULES_DIRECT || ($epg->url && str_starts_with($epg->url, 'http'))) {
            return Storage::disk('local')->exists($epg->file_path)
                ? Storage::disk('local')->path($epg->file_path)
                : null;
        }

        $uploadPath = is_array($epg->uploads) ? ($epg->uploads[0] ?? null) : $epg->uploads;
        if ($uploadPath && Storage::disk('local')->exists($uploadPath)) {
            return Storage::disk('local')->path($uploadPath);
        }

        if ($epg->url && file_exists($epg->url)) {
            return $epg->url;
        }

        return null;
    }

    private function processMergedEpg(Epg $epg, Carbon $start): void
    {
        $sourceEpgs = $epg->sourceEpgs()
            ->where('epgs.id', '!=', $epg->id)
            ->where('epgs.is_merged', false)
            ->orderBy('merged_epg_epg.sort_order')
            ->get();

        $merged = $sourceEpgs->isNotEmpty() ? $this->buildMergedEpgFile($epg, $sourceEpgs) : null;

        if (! $merged) {
            $error = $sourceEpgs->isEmpty()
                ? 'Invalid merged EPG configuration. Please ensure you selected at least 2 valid source EPGs and try again.'
                : 'Unable to build merged EPG. Ensure the selected sources have readable, valid XMLTV files and try again. The existing merged guide was kept.';

            Notification::make()
                ->danger()
                ->title("Error processing \"{$epg->name}\"")
                ->body($error)
                ->broadcast($epg->user);
            Notification::make()
                ->danger()
                ->title("Error processing \"{$epg->name}\"")
                ->body($error)
                ->sendToDatabase($epg->user);

            $epg->update([
                'status' => Status::Failed,
                'synced' => now(),
                'errors' => $error,
                'progress' => 100,
                'processing' => false,
                'processing_started_at' => null,
                'processing_phase' => null,
            ]);

            event(new SyncCompleted($epg));

            return;
        }

        EpgChannel::where('epg_id', $epg->id)->delete();

        $completedIn = $start->diffInSeconds(now());
        $completedInRounded = round($completedIn, 2);

        $epg->update([
            'status' => Status::Completed,
            'synced' => now(),
            'errors' => null,
            'progress' => 100,
            'processing' => false,
            'processing_started_at' => null,
            'processing_phase' => null,
            'sync_time' => $completedIn,
            'channel_count' => $merged['channel_count'],
            'programme_count' => $merged['programme_count'],
        ]);

        Notification::make()
            ->success()
            ->title('EPG Synced')
            ->body("\"{$epg->name}\" has been synced successfully. Import completed in {$completedInRounded} seconds.")
            ->broadcast($epg->user)
            ->sendToDatabase($epg->user);

        // Re-run any recurring EPG maps now that the merged EPG has been rebuilt
        $epg->epgMaps()->where('recurring', true)->get()->each(function ($map) {
            dispatch(new MapPlaylistChannelsToEpg(
                epg: $map->epg_id,
                playlist: $map->playlist_id,
                epgMapId: $map->id,
            ));
        });

        event(new SyncCompleted($epg));
    }

    /**
     * @param  Collection<int, Epg>  $sourceEpgs
     */
    private function buildMergedEpgFile(Epg $epg, Collection $sourceEpgs): ?array
    {
        Storage::disk('local')->makeDirectory($epg->folder_path);

        // Build beside the current guide so failed imports never replace a working download.
        $temporaryPath = $epg->file_path.'.'.Str::uuid7().'.tmp';
        $mergedFilePath = Storage::disk('local')->path($epg->file_path);
        $writer = new XMLWriter;
        $reader = null;

        try {
            if (! $writer->openURI(Storage::disk('local')->path($temporaryPath))) {
                return null;
            }
            $writer->startDocument('1.0', 'utf-8');
            $writer->writeDTD('tv', null, 'xmltv.dtd');
            $writer->startElement('tv');
            $writer->writeAttribute('generator-info-name', 'Generated by m3u editor');
            $writer->writeAttribute('generator-info-url', url(''));

            $seenChannelIds = [];
            $channelCount = 0;
            $programmeCount = 0;
            $sourceCount = 0;

            foreach ($sourceEpgs as $sourceEpg) {
                $sourcePath = $this->resolveEpgSourceFilePath($sourceEpg);
                if (! $sourcePath) {
                    continue;
                }

                $reader = new XMLReader;
                if (! $reader->open('compress.zlib://'.$sourcePath)) {
                    $reader = null;

                    continue;
                }
                $readToEnd = false;

                while (@$reader->read()) {
                    if ($reader->depth === 0 && $reader->name === 'tv'
                        && ($reader->nodeType === XMLReader::END_ELEMENT
                            || ($reader->nodeType === XMLReader::ELEMENT && $reader->isEmptyElement))) {
                        $readToEnd = true;
                    }

                    if ($reader->nodeType !== XMLReader::ELEMENT) {
                        continue;
                    }

                    if ($reader->name === 'channel') {
                        $channelId = trim((string) $reader->getAttribute('id'));
                        // "0" is a valid nonempty XMLTV channel id, so this must check for an
                        // empty string rather than PHP truthiness, or it would be deduplicated
                        // and counted incorrectly.
                        if ($channelId !== '' && array_key_exists($channelId, $seenChannelIds)) {
                            $reader->readOuterXml();

                            continue;
                        }

                        if ($channelId !== '') {
                            $seenChannelIds[$channelId] = true;
                            $channelCount++;
                        }

                        $writer->writeRaw($reader->readOuterXml());

                        continue;
                    }

                    if ($reader->name === 'programme') {
                        $programmeCount++;
                        $writer->writeRaw($reader->readOuterXml());
                    }
                }

                $reader->close();
                $reader = null;

                // Like a missing source, one that isn't complete XMLTV (an empty file or an HTML
                // error page) doesn't stop the merge, but only complete sources count towards
                // replacing the guide.
                if ($readToEnd) {
                    $sourceCount++;
                }
            }

            if ($sourceCount === 0) {
                return null;
            }

            $writer->endElement();
            $writer->endDocument();
            $writer->flush();
            $writer = null;

            if (! File::move(Storage::disk('local')->path($temporaryPath), $mergedFilePath)) {
                return null;
            }

            return [
                'path' => $mergedFilePath,
                'channel_count' => $channelCount,
                'programme_count' => $programmeCount,
            ];
        } finally {
            $reader?->close();
            $writer = null;
            Storage::disk('local')->delete($temporaryPath);
        }
    }
}
