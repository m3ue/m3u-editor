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
use App\Models\Job;
use App\Services\SchedulesDirectService;
use App\Support\PrivateNetworkGuard;
use App\Traits\ProviderRequestDelay;
use App\Traits\StopsAfterSyncReset;
use Carbon\Carbon;
use Carbon\CarbonInterface;
use Exception;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\File;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\Storage;
use Illuminate\Support\LazyCollection;
use Illuminate\Support\Str;
use Throwable;
use XMLReader;
use XMLWriter;

class ProcessEpgImport implements ShouldQueue
{
    use ProviderRequestDelay;
    use Queueable;
    use StopsAfterSyncReset;

    // To prevent errors when processing large files, limit imported channels to 50,000
    // NOTE: this only applies to M3U+ files
    //       Xtream API files are not limited
    public $maxItems = 50000;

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
     * Sanitize UTF-8 string to remove invalid sequences
     */
    private function sanitizeUtf8(?string $value): ?string
    {
        if ($value === null) {
            return null;
        }

        // Convert to UTF-8, replacing invalid sequences
        $sanitized = mb_convert_encoding($value, 'UTF-8', 'UTF-8');

        // Remove control characters except newlines and tabs
        $sanitized = preg_replace('/[\x00-\x08\x0B\x0C\x0E-\x1F\x7F]/u', '', $sanitized);

        return $sanitized;
    }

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

        // Import batch, so a failed import can drop the chunk rows it already queued
        $batchNo = null;

        // Process EPG XMLTV based on standard format
        // Info: https://wiki.xmltv.org/index.php/XMLTVFormat
        try {
            $epg = $this->epg;
            $epgId = $epg->id;
            $userId = $epg->user_id;
            $batchNo = Str::uuid7()->toString();

            if ($epg->isMerged()) {
                $this->processMergedEpg($epg, $start);

                return;
            }

            $channelReader = null;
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
                        $service->syncEpgData($epg, fn (): bool => $this->syncResetGuard()->wasResetSinceQueued());
                        $this->stopIfSyncReset();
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
                $guardOptions = PrivateNetworkGuard::sourceRequestOptions($url->toString(), $epg->user);
                $response = $this->withProviderThrottling(fn () => Http::withUserAgent($userAgent)
                    ->sink(Storage::disk('local')->path($downloadPath))
                    ->withOptions(['verify' => $verify, ...$guardOptions])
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
                    $filePath = $epg->readableLocalPath();
                }
            }

            // Update progress
            $this->stopIfSyncReset();
            $epg->update(['progress' => 5]); // set to 5% to start

            // If we have XML data, let's process it
            if ($filePath) {
                // Setup the XML readers
                $channelReader = new XMLReader;
                $channelReader->open('compress.zlib://'.$filePath);
            } else {
                $this->failImport('Invalid EPG file. Unable to read or download your EPG file. Please check the URL or uploaded file and try again.');

                return;
            }

            // If reader valid, process the data!
            if ($channelReader) {
                // Default data structures
                $defaultChannelData = [
                    'name' => null,
                    'display_name' => null,
                    'lang' => null,
                    'icon' => null,
                    'channel_id' => null,
                    'epg_id' => $epgId,
                    'user_id' => $userId,
                    'import_batch_no' => $batchNo,
                    'additional_display_names' => null,
                ];

                // Update progress
                $epg->update(['progress' => 10]);
                $channelCount = 0;
                $programmeCount = 0;
                $seen = [];

                // Read errors are suppressed below, so a file cut off or broken partway through
                // just stops reading. Track whether the reader got to the end of the guide.
                $readToEnd = false;
                libxml_clear_errors();

                // Create a lazy collection to process the XML data
                LazyCollection::make(function () use (&$programmeCount, &$channelCount, &$seen, &$readToEnd, $channelReader, $defaultChannelData) {
                    // Loop through the XML data
                    $channelCount = 0;
                    while (@$channelReader->read()) {
                        // Limit the number of items to process
                        if ($channelCount >= $this->maxItems) {
                            $readToEnd = true;
                            break;
                        }

                        if ($channelReader->name === 'tv'
                            && ($channelReader->nodeType == XMLReader::END_ELEMENT
                                || ($channelReader->nodeType == XMLReader::ELEMENT && $channelReader->isEmptyElement))
                        ) {
                            $readToEnd = true;
                        }

                        // Only consider XML elements and channel nodes
                        if ($channelReader->nodeType == XMLReader::ELEMENT && $channelReader->name === 'channel') {
                            // Get the channel id
                            $channelId = trim($channelReader->getAttribute('id'));

                            // Setup parser for inner nodes
                            $innerXML = $channelReader->readOuterXml();
                            $innerReader = new XMLReader;
                            $innerReader->xml($innerXML);

                            // Set the default data
                            $elementData = [
                                ...$defaultChannelData,
                            ];

                            // Get the node data
                            $additionalDisplayNames = [];
                            while (@$innerReader->read()) {
                                if ($innerReader->nodeType == XMLReader::ELEMENT) {
                                    switch ($innerReader->name) {
                                        case 'channel':
                                            $elementData['channel_id'] = $this->sanitizeUtf8($channelId);
                                            break;
                                        case 'display-name':
                                            if (! $elementData['display_name']) {
                                                // Only use the first display-name element (could be multiple)
                                                $rawDisplayName = trim($innerReader->readString());
                                                $elementData['name'] = $this->sanitizeUtf8(Str::limit($rawDisplayName, 500, ''));
                                                $elementData['display_name'] = $this->sanitizeUtf8($rawDisplayName);
                                                $elementData['lang'] = trim($innerReader->getAttribute('lang'));
                                            } else {
                                                // If we already have a display name, add to additional display names
                                                $additionalDisplayNames[] = $this->sanitizeUtf8(trim($innerReader->readString()));
                                            }
                                            break;
                                        case 'icon':
                                            $elementData['icon'] = trim($innerReader->getAttribute('src'));
                                            break;
                                    }
                                }
                            }
                            if (count($additionalDisplayNames) > 0) {
                                $elementData['additional_display_names'] = json_encode($additionalDisplayNames);
                            }

                            // Close the inner XMLReader
                            $innerReader->close();

                            // Only return valid channels. The XMLTV DTD allows any nonempty
                            // string as a channel id, including "0", so this must check for an
                            // empty string rather than PHP truthiness.
                            if ($elementData['channel_id'] !== '' && $elementData['channel_id'] !== null) {
                                // Collision-relative hashing: first occurrence gets the base md5;
                                // duplicates in the same feed get a :dup:N suffix so all survive
                                // as distinct records. epg_id/user_id are included in the hash for
                                // global DB uniqueness but excluded from the $seen tracking key
                                // because they are constant within a single import.
                                $globalKey = "{$elementData['channel_id']}|{$elementData['epg_id']}|{$elementData['user_id']}";
                                $count = $seen[$elementData['channel_id']] ?? 0;
                                $elementData['source_id'] = $count === 0
                                    ? md5($globalKey)
                                    : md5("{$globalKey}:dup:{$count}");
                                $seen[$elementData['channel_id']] = $count + 1;
                                $channelCount++;
                                yield $elementData;
                            }
                        }
                        if ($channelReader->nodeType == XMLReader::ELEMENT && $channelReader->name === 'programme') {
                            // Increment the programme count
                            $programmeCount++;
                        }
                    }
                })->chunk(50)->each(function (LazyCollection $chunk) use ($epg, $batchNo) {
                    Job::create([
                        'title' => "Processing import for EPG: {$epg->name}",
                        'batch_no' => $batchNo,
                        'payload' => $chunk->toArray(),
                        'variables' => [
                            'epgId' => $epg->id,
                        ],
                    ]);
                });

                // Close the XMLReaders, all done!
                $channelReader->close();

                // Before the guide file is replaced and the channels are imported
                $this->stopIfSyncReset();

                // Parse errors are suppressed above, so an HTML error page or other non-XMLTV
                // body reads as zero channels. Completing that import would delete every
                // existing EPG channel and its mappings, so fail and keep the current data.
                $hasExistingChannels = $epg->channels()->exists();
                if ($channelCount === 0 && $hasExistingChannels) {
                    $this->failImport('No channels found in the EPG file. The source may have returned an error page instead of XMLTV guide data. The existing EPG data was kept.', $batchNo);

                    return;
                }

                // A file that stops partway through would replace the guide with a shorter one.
                // Keep the existing guide when there is one; a new EPG still imports what parsed,
                // so a feed that is always malformed at some point still gives a partial guide.
                if (! $readToEnd && $hasExistingChannels) {
                    $xmlError = libxml_get_last_error();
                    $detail = $xmlError ? " (line {$xmlError->line}: ".trim($xmlError->message).')' : '';
                    $this->failImport("The EPG file ended early or is malformed{$detail}. The existing EPG data was kept.", $batchNo);

                    return;
                }

                // The download parsed as XMLTV, so it becomes the EPG's guide file
                if ($downloadPath !== null) {
                    Storage::disk('local')->move($downloadPath, $epg->file_path);
                }

                // Update progress
                $epg->update([
                    'progress' => 15,
                    'channel_count' => $channelCount,
                    'programme_count' => $programmeCount,
                ]);

                // Get the jobs for the batch
                $jobs = [];
                $batchCount = Job::where('batch_no', $batchNo)->count();
                $jobsBatch = Job::where('batch_no', $batchNo)->select('id')->cursor();
                $jobsBatch->chunk(100)->each(function ($chunk) use (&$jobs, $batchCount) {
                    $jobs[] = new ProcessEpgImportChunk($chunk->pluck('id')->toArray(), $batchCount);
                });

                // Run completion after channels imported
                $jobs[] = new ProcessEpgImportComplete($userId, $epgId, $batchNo, $start);
                $syncResetGuard = $this->syncResetGuard();
                Bus::chain($syncResetGuard->guard($jobs))
                    ->onConnection('redis') // force to use redis connection
                    ->onQueue('import')
                    ->catch(function (Throwable $e) use ($epg, $syncResetGuard) {
                        // The reset already left the EPG ready for the next sync
                        if ($syncResetGuard->wasResetSinceQueued()) {
                            return;
                        }

                        $error = "Error processing \"{$epg->name}\": {$e->getMessage()}";
                        Notification::make()
                            ->danger()
                            ->title("Error processing \"{$epg->name}\"")
                            ->body('Please view your notifications for details.')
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
                        ProcessEpgImport::scheduleResyncIfNeeded($epg);
                    })->dispatch();
            } else {
                $this->failImport('Invalid EPG file. Unable to read or download your EPG file. Please check the URL or uploaded file and try again.');
            }
        } catch (SchedulesDirectRateLimitException $e) {
            if ($this->ignoresFailureAfterReset()) {
                return;
            }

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
            if ($this->ignoresFailureAfterReset()) {
                return;
            }

            // Schedules Direct permanently rejected the login (expired, invalid
            // user, disabled or inactive). Retrying cannot succeed, so scheduled
            // syncs stop until the user updates the credentials or retries.
            logger()->warning("SchedulesDirect login rejected for \"{$this->epg->name}\" (code {$e->getCode()}); scheduled syncs stopped");

            $this->failSchedulesDirectSync("SchedulesDirect login rejected for \"{$this->epg->name}\"", $e->getMessage());
        } catch (Exception $e) {
            $this->failImport($e->getMessage(), $batchNo);
        } finally {
            // Drop a download that never became the guide file (failed, truncated or not XMLTV).
            // After a reset the file may be the next sync's; if not, that sync removes it.
            if ($downloadPath !== null && ! $this->syncResetGuard()->wasResetSinceQueued()) {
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
     * Chunk rows already queued for $batchNo are dropped, since no chain will process them.
     */
    private function failImport(string $error, ?string $batchNo = null): void
    {
        if ($batchNo !== null) {
            Job::where('batch_no', $batchNo)->delete();
        }

        if ($this->ignoresFailureAfterReset()) {
            return;
        }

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

        dispatch(new self($epg, force: true))->delay(now()->addSeconds($delaySeconds));

        return true;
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

        $localPath = $epg->readableLocalPath();
        if ($localPath && file_exists($localPath)) {
            return $localPath;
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
        $this->stopIfSyncReset();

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

            $this->stopIfSyncReset();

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
