<?php

namespace Tests\Support;

use App\Enums\EpgSourceType;
use App\Models\Epg;
use App\Models\EpgProgramme;
use App\Services\EpgCacheService;
use App\Services\EpgProgrammeStore;
use App\Services\EpisodeNumberNormalizer;
use App\Support\EpgProgrammeArtwork;
use App\Support\EpgProgrammeNormalizer;
use App\Support\EpisodeNumberParser;
use Carbon\Carbon;
use Exception;
use Generator;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\Storage;
use XMLReader;

/**
 * The PHP EPG cache build (the XMLTV parse into channels.json and programmes.sqlite) and DVR
 * epg_programmes population, kept from EpgCacheService when both moved to the Rust worker so
 * tests can build real caches for the readers they cover. EpgCacheParityTest and
 * EpgDvrProgrammesParityTest hold it to the golden files the worker's own tests read, so the
 * caches it builds are the ones the worker writes.
 */
class PhpEpgCacheBuilder extends EpgCacheService
{
    private const MAX_PROGRAMMES = 10000000; // Safety limit

    /**
     * cache_progress value at which XML parsing hands off to the DVR epg_programmes
     * population, for EPGs consumed by a DVR-enabled playlist. Parsing reports
     * 0-60%, the DVR phase 60-99%, and 100% only once both are done.
     */
    protected const DVR_PROGRESS_START = 60;

    /**
     * The XMLTV file a cache build reads, or null (logged) when it is missing.
     */
    public function sourceFilePath(Epg $epg): ?string
    {
        $filePath = null;
        if ($epg->source_type === EpgSourceType::SCHEDULES_DIRECT || ($epg->url && str_starts_with($epg->url, 'http'))) {
            $filePath = Storage::disk('local')->path($epg->file_path);
        } elseif ($epg->uploads && Storage::disk('local')->exists($epg->uploads)) {
            $filePath = Storage::disk('local')->path($epg->uploads);
        } elseif ($epg->url) {
            $filePath = $epg->url;
        }
        if (! file_exists($filePath)) {
            Log::error("EPG file not found: {$filePath}");

            return null;
        }

        return $filePath;
    }

    /**
     * Progress tracking for a cache build. When DVR is enabled on a consuming playlist, the
     * epg_programmes population runs after parsing, so part of the progress bar is reserved
     * for it instead of reporting 100% before the job is actually done.
     *
     * @return array{has_dvr: bool, progress_ceiling: int, total_channels: int, total_programmes: int}
     */
    public function cacheBuildPlan(Epg $epg): array
    {
        $hasDvr = $epg->hasDvrEnabled();

        return [
            'has_dvr' => $hasDvr,
            'progress_ceiling' => $hasDvr ? self::DVR_PROGRESS_START : 99,
            'total_channels' => $epg->channel_count ?? $epg->channels()->count(),
            'total_programmes' => $epg->programme_count ?? 150000, // Default estimate
        ];
    }

    /**
     * Absolute path of an EPG's cache root (every version's directory lives under it).
     */
    public function cacheRootPath(Epg $epg): string
    {
        return Storage::disk('local')->path("epg-cache/{$epg->uuid}");
    }

    /**
     * Everything after the Rust worker's parse (the Rust worker's epg.generate-cache):
     * metadata.json and the EPG's cache fields and counts. With DVR, the worker then populates
     * the epg_programmes rows and its epg.populate-dvr job finishes it.
     *
     * @param  array{channels: int, programmes: int, date_range: array{min_date: ?string, max_date: ?string}}  $stats
     */
    public function finishCacheBuild(Epg $epg, array $stats, bool $hasDvr): void
    {
        // Drop any read handle memoized before this rebuild so the freshly
        // swapped-in SQLite store (not the pre-rebuild file, or a cached
        // "no store, use JSONL" null) is what later reads on this instance pick up.
        $this->forgetProgrammeStore($epg);

        // Save metadata
        $metadata = [
            'cache_created' => time(),
            'cache_version' => self::CACHE_VERSION,
            'epg_uuid' => $epg->uuid,
            'total_channels' => $stats['channels'],
            'total_programmes' => $stats['programmes'],
            'programme_date_range' => $stats['date_range'],
        ];

        Storage::disk('local')->put(
            $this->getCacheFilePath($epg, self::METADATA_FILE),
            json_encode($metadata, JSON_PRETTY_PRINT)
        );

        // Flag EPG as cached
        $epg->update([
            'is_cached' => true,
            'cache_progress' => $hasDvr ? self::DVR_PROGRESS_START : 100,
            'cache_meta' => $metadata,
            // Update counts
            'channel_count' => $stats['channels'],
            'programme_count' => $stats['programmes'],
        ]);

        Log::debug('EPG cache generated successfully', $metadata);
    }

    /**
     * Completes the cache progress once the DVR epg_programmes rows are written.
     */
    public function finishDvrPopulation(Epg $epg): void
    {
        $epg->update(['cache_progress' => 100]);

        // Release the read handle opened while populating DVR so a long-lived
        // service instance (a command caching several EPGs) does not hold one
        // open PDO connection per EPG for the rest of its life.
        $this->forgetProgrammeStore($epg);
    }

    /**
     * Cache EPG data from XML file, then (with DVR) populate the epg_programmes rows
     */
    public function cacheEpgData(Epg $epg): bool
    {
        $filePath = $this->sourceFilePath($epg);
        if ($filePath === null) {
            return false;
        }
        try {
            Log::debug("Starting EPG cache generation for {$epg->name}");
            set_time_limit(60 * 120); // 120 minutes

            $plan = $this->cacheBuildPlan($epg);

            // Start by clearing existing cache
            $this->clearCache($epg);
            $cacheDir = $this->getCacheDir($epg);
            Storage::disk('local')->makeDirectory($cacheDir);

            // Parse and save channels and programmes in a single pass
            Log::debug("Parsing EPG data for {$epg->name}");
            $stats = $this->parseAndSaveEpgDataSinglePass($epg, $filePath, $plan['total_channels'], $plan['total_programmes'], $plan['progress_ceiling']);
            Log::debug("Processed {$stats['channels']} channels and {$stats['programmes']} programmes across {$stats['date_count']} dates");

            $this->finishCacheBuild($epg, $stats, $plan['has_dvr']);

            // Populate epg_programmes DB table for DVR-enabled playlists
            if ($plan['has_dvr']) {
                $this->writeDvrProgrammes($epg, trackProgress: true, estimatedTotal: $stats['programmes']);
                $this->finishDvrPopulation($epg);
            }

            return true;
        } catch (\Throwable $e) {
            // \Throwable, not Exception: a TypeError/Error mid-parse (or a failed
            // store swap) must still leave the EPG flagged as a failed cache
            // rather than propagating past a "success" metadata write.
            Log::error("Failed to cache EPG data for {$epg->name}: {$e->getMessage()}");

            return false;
        }
    }

    /**
     * Apply a single XMLTV programme child element's value to the $programme array.
     *
     * Shared by both the single-pass writer and the stream generator to avoid
     * maintaining two identical switch blocks.
     *
     * @param  array<string, mixed>  $programme
     */
    protected function applyProgrammeElement(XMLReader $reader, string $elementName, array &$programme): void
    {
        switch ($elementName) {
            case 'title':
                $programme['title'] = trim($reader->readString() ?: '');
                break;
            case 'sub-title':
                $programme['subtitle'] = trim($reader->readString() ?: '');
                break;
            case 'desc':
                $programme['desc'] = trim($reader->readString() ?: '');
                break;
            case 'category':
                if (! $programme['category']) {
                    $programme['category'] = trim($reader->readString() ?: '');
                }
                break;
            case 'icon':
                // Only the programme's own <icon>, not ones nested in <rating>,
                // <star-rating> or <credits>.
                if ($reader->depth !== 1) {
                    break;
                }
                $imageUrl = trim($reader->getAttribute('src') ?: '');
                $firstIcon = ! $programme['icon'];
                if ($firstIcon) {
                    $programme['icon'] = $imageUrl;
                }
                $hasMetadata = $reader->getAttribute('type') !== null
                    || $reader->getAttribute('orient') !== null
                    || $reader->getAttribute('width') !== null
                    || $reader->getAttribute('height') !== null
                    || $reader->getAttribute('size') !== null;
                if ($imageUrl && (! $firstIcon || $hasMetadata)) {
                    // No role, orientation or geometry is assumed when the source omits it.
                    $programme['images'][] = [
                        'url' => $imageUrl,
                        'type' => strtolower(trim($reader->getAttribute('type') ?: '')),
                        'width' => (int) ($reader->getAttribute('width') ?: 0),
                        'height' => (int) ($reader->getAttribute('height') ?: 0),
                        'orient' => strtoupper(trim($reader->getAttribute('orient') ?: '')),
                        'size' => (int) ($reader->getAttribute('size') ?: 0),
                    ];
                }
                break;
            case 'image':
                // XMLTV <image type="poster" orient="P" size="3">URL</image>. Credits
                // can nest <image> for actor headshots, so only direct children count.
                if ($reader->depth !== 1) {
                    break;
                }
                $type = strtolower(trim($reader->getAttribute('type') ?: ''));
                $imageUrl = trim($reader->readString() ?: '');
                if ($imageUrl !== '' && in_array($type, EpgProgrammeArtwork::ROLES, true)) {
                    $programme['images'][] = [
                        'url' => $imageUrl,
                        'type' => $type,
                        'width' => 0,
                        'height' => 0,
                        'orient' => strtoupper(trim($reader->getAttribute('orient') ?: '')),
                        'size' => (int) ($reader->getAttribute('size') ?: 0),
                    ];
                }
                break;
            case 'new':
                $programme['new'] = true;
                break;
            case 'previously-shown':
                // The <previously-shown> element may carry start/channel attributes;
                // only the boolean presence is recorded - attributes are intentionally ignored.
                $programme['previously_shown'] = true;
                break;
            case 'premiere':
                // The <premiere> element may carry text content (a description);
                // only the boolean presence is recorded - content is intentionally ignored.
                $programme['premiere'] = true;
                break;
            case 'episode-num':
                $episodeNumbers = EpisodeNumberNormalizer::normalize([[
                    'system' => $reader->getAttribute('system'),
                    'value' => $reader->readString(),
                ]]);
                if ($episodeNumbers !== []) {
                    $episodeNumber = $episodeNumbers[0];
                    if ($programme['episode_num'] === '') {
                        $programme['episode_num'] = $episodeNumber['value'];
                    }
                    $programme['episode_nums'][] = $episodeNumber;
                }
                break;
            case 'url':
                $urlValue = trim($reader->readString() ?: '');
                $urlSystem = mb_strtolower(trim((string) ($reader->getAttribute('system') ?: '')));
                // Validate to prevent storing malformed or unsafe URL values from untrusted EPG feeds.
                if ($urlValue !== '' && filter_var($urlValue, FILTER_VALIDATE_URL)) {
                    $programme['urls'][] = [
                        'system' => $urlSystem,
                        'value' => $urlValue,
                    ];
                }
                break;
            case 'date':
                $dateValue = trim($reader->readString() ?: '');
                if ($programme['production_year'] === null && preg_match('/^(\d{4})/', $dateValue, $matches)) {
                    $programme['production_year'] = (int) $matches[1];
                }
                break;
            case 'rating':
                while (@$reader->read()) {
                    if ($reader->nodeType == XMLReader::ELEMENT && $reader->name === 'value') {
                        $programme['rating'] = trim($reader->readString() ?: '');
                        break;
                    } elseif ($reader->nodeType == XMLReader::END_ELEMENT && $reader->name === 'rating') {
                        break;
                    }
                }
                break;
        }
    }

    /**
     * Parse and save EPG data in a single pass (optimized for performance)
     * This method parses both channels and programmes in one pass through the file,
     * reducing processing time by ~50% compared to double parsing.
     */
    protected function parseAndSaveEpgDataSinglePass(Epg $epg, string $filePath, int $totalChannels, int $totalProgrammes, int $progressCeiling = 99): array
    {
        $reader = new XMLReader;
        $reader->open('compress.zlib://'.$filePath);

        $channelCount = 0;
        $programmeCount = 0;
        $channelBatchSize = 5000; // Larger batch for fewer writes
        $channelBatch = [];
        $dateRangeTracker = ['min_date' => null, 'max_date' => null];
        $processedDates = [];
        $lastProgressUpdate = 0;
        $progressUpdateInterval = 5000; // Update progress every 5000 items instead of 50

        $duplicatesRemoved = 0;

        $store = new EpgProgrammeStore;
        $store->beginWrite(Storage::disk('local')->path($this->getCacheFilePath($epg, self::PROGRAMMES_DB_FILE)));

        try {
            while (@$reader->read()) {
                // Process channels
                if ($reader->nodeType == XMLReader::ELEMENT && $reader->name === 'channel') {
                    // "0" is a valid XMLTV channel id and must not be coerced away by `?:`,
                    // which treats the string "0" as falsy.
                    $channelId = trim($reader->getAttribute('id') ?? '');
                    $innerXML = $reader->readOuterXml();
                    $innerReader = new XMLReader;
                    $innerReader->xml($innerXML);

                    $channel = [
                        'id' => $channelId,
                        'display_name' => '',
                        'icon' => '',
                        'lang' => 'en',
                    ];

                    while (@$innerReader->read()) {
                        if ($innerReader->nodeType == XMLReader::ELEMENT) {
                            switch ($innerReader->name) {
                                case 'display-name':
                                    if (! $channel['display_name']) {
                                        $channel['display_name'] = trim($innerReader->readString() ?: '');
                                        $channel['lang'] = trim($innerReader->getAttribute('lang') ?: '') ?: 'en';
                                    }
                                    break;
                                case 'icon':
                                    $channel['icon'] = trim($innerReader->getAttribute('src') ?: '');
                                    break;
                            }
                        }
                    }
                    $innerReader->close();

                    // "0" is a valid nonempty XMLTV channel id, so this must check for an empty
                    // string rather than PHP truthiness.
                    if ($channelId !== '') {
                        $channelBatch[$channelId] = $channel;
                        $channelCount++;

                        // Save in larger batches for better performance
                        if (count($channelBatch) >= $channelBatchSize) {
                            $this->saveChannelBatchOptimized($epg, $channelBatch, $channelCount <= $channelBatchSize);
                            $channelBatch = [];
                        }
                    }
                }
                // Process programmes
                elseif ($reader->nodeType == XMLReader::ELEMENT && $reader->name === 'programme') {
                    $programmeCount++;

                    // Safety limit
                    if ($programmeCount > self::MAX_PROGRAMMES) {
                        Log::warning("Programme processing limit reached at {$programmeCount}");
                        break;
                    }

                    // "0" is a valid XMLTV channel id and must not be coerced away by `?:`,
                    // which treats the string "0" as falsy.
                    $channelId = trim($reader->getAttribute('channel') ?? '');
                    $start = trim($reader->getAttribute('start') ?? '');
                    $stop = trim($reader->getAttribute('stop') ?? '');

                    // "0" is a valid nonempty XMLTV channel id, so this must check for an empty
                    // string rather than PHP truthiness.
                    if ($channelId === '' || $start === '') {
                        continue;
                    }

                    $startDateTime = $this->parseXmltvDateTime($start);
                    $stopDateTime = $stop ? $this->parseXmltvDateTime($stop) : null;

                    if (! $startDateTime) {
                        continue;
                    }

                    // Bucket by the app's default timezone day, not the source feed's own
                    // offset, so lookups keyed off "today"/"tomorrow" (also app-timezone based)
                    // find programmes regardless of how the source spelled its UTC offset.
                    $date = $startDateTime->copy()->setTimezone(date_default_timezone_get())->format('Y-m-d');

                    // Track date range
                    if ($dateRangeTracker['min_date'] === null || $date < $dateRangeTracker['min_date']) {
                        $dateRangeTracker['min_date'] = $date;
                    }
                    if ($dateRangeTracker['max_date'] === null || $date > $dateRangeTracker['max_date']) {
                        $dateRangeTracker['max_date'] = $date;
                    }

                    $innerXML = $reader->readOuterXml();
                    $innerReader = new XMLReader;
                    $innerReader->xml($innerXML);

                    $programme = EpgProgrammeStore::EMPTY_PROGRAMME;
                    $programme['channel'] = $channelId;
                    $programme['start'] = $startDateTime->toISOString();
                    $programme['stop'] = $stopDateTime ? $stopDateTime->toISOString() : null;

                    while (@$innerReader->read()) {
                        if ($innerReader->nodeType == XMLReader::ELEMENT) {
                            $this->applyProgrammeElement($innerReader, $innerReader->name, $programme);
                        }
                    }
                    $innerReader->close();

                    if ($programme['title']) {
                        $store->insert(
                            $channelId,
                            $date,
                            $startDateTime->getTimestamp(),
                            $stopDateTime?->getTimestamp(),
                            $programme,
                        );
                        $processedDates[$date] = true;
                    }

                    // Update progress less frequently (every 5000 items instead of 50)
                    $totalProcessed = $channelCount + $programmeCount;
                    if ($totalProcessed - $lastProgressUpdate >= $progressUpdateInterval) {
                        $estimatedTotal = $totalChannels + $totalProgrammes;
                        $progress = $estimatedTotal > 0
                            ? min($progressCeiling, round(($totalProcessed / $estimatedTotal) * $progressCeiling))
                            : $progressCeiling;
                        $epg->update(['cache_progress' => $progress]);
                        $lastProgressUpdate = $totalProcessed;

                        // Garbage collection less frequently
                        if (function_exists('gc_collect_cycles')) {
                            gc_collect_cycles();
                        }
                    }
                }
            }

            // Save any remaining channels
            if (! empty($channelBatch)) {
                $this->saveChannelBatchOptimized($epg, $channelBatch, $channelCount <= $channelBatchSize);
            }

            // Commit, index, drop exact duplicate programmes, and atomically swap the SQLite store into place.
            $duplicatesRemoved = $store->finish();
            if ($duplicatesRemoved > 0) {
                Log::info("Removed {$duplicatesRemoved} exact duplicate programmes from EPG cache for {$epg->name}");
            }
        } catch (\Throwable $e) {
            $store->discard();
            throw $e;
        } finally {
            $reader->close();
        }

        return [
            'channels' => $channelCount,
            // Duplicates never reach the store, so they don't count towards the EPG's programmes
            'programmes' => $programmeCount - $duplicatesRemoved,
            'date_count' => count($processedDates),
            'date_range' => $dateRangeTracker,
        ];
    }

    /**
     * Optimized channel batch save using JSONL append instead of merge
     */
    protected function saveChannelBatchOptimized(Epg $epg, array $channelBatch, bool $isFirst): void
    {
        $channelsPath = $this->getCacheFilePath($epg, self::CHANNELS_FILE);
        $fullPath = Storage::disk('local')->path($channelsPath);

        // Ensure directory exists
        $dir = dirname($fullPath);
        if (! is_dir($dir)) {
            mkdir($dir, 0755, true);
        }

        // Check if file already exists to determine if this is truly the first write
        $fileExists = file_exists($fullPath);

        if (! $fileExists) {
            // First write - create new file
            file_put_contents($fullPath, json_encode($channelBatch, JSON_UNESCAPED_UNICODE), LOCK_EX);
        } else {
            // Subsequent batches - append using simple merge
            // This is acceptable for channels as there are usually only thousands, not millions
            try {
                $existing = json_decode(file_get_contents($fullPath), true) ?: [];
                $merged = array_merge($existing, $channelBatch);
                file_put_contents($fullPath, json_encode($merged, JSON_UNESCAPED_UNICODE), LOCK_EX);
            } catch (Exception $e) {
                Log::error("Failed to merge channel batch: {$e->getMessage()}");
                // Fallback: create new file if merge fails
                file_put_contents($fullPath, json_encode($channelBatch, JSON_UNESCAPED_UNICODE), LOCK_EX);
            }
        }
    }

    /**
     * Stream parse programmes from EPG file using generators.
     *
     * Visibility is protected (not private) to allow subclassing in tests
     * without resorting to reflection.
     */
    protected function parseProgrammesStream(string $filePath): Generator
    {
        $programReader = new XMLReader;
        $programReader->open('compress.zlib://'.$filePath);
        $processedCount = 0;

        while (@$programReader->read()) {
            if ($programReader->nodeType == XMLReader::ELEMENT && $programReader->name === 'programme') {
                $processedCount++;

                // Safety limit
                if ($processedCount > self::MAX_PROGRAMMES) {
                    Log::warning("Programme processing limit reached at {$processedCount}");
                    break;
                }

                // "0" is a valid XMLTV channel id and must not be coerced away by `?:`,
                // which treats the string "0" as falsy.
                $channelId = trim($programReader->getAttribute('channel') ?? '');
                $start = trim($programReader->getAttribute('start') ?? '');
                $stop = trim($programReader->getAttribute('stop') ?? '');

                // "0" is a valid nonempty XMLTV channel id, so this must check for an empty
                // string rather than PHP truthiness.
                if ($channelId === '' || $start === '') {
                    continue;
                }

                $startDateTime = $this->parseXmltvDateTime($start);
                $stopDateTime = $stop ? $this->parseXmltvDateTime($stop) : null;

                if (! $startDateTime) {
                    continue;
                }

                $innerXML = $programReader->readOuterXml();
                $innerReader = new XMLReader;
                $innerReader->xml($innerXML);

                $programme = [
                    'channel' => $channelId,
                    'start' => $startDateTime->toISOString(),
                    'stop' => $stopDateTime ? $stopDateTime->toISOString() : null,
                    'title' => '',
                    'subtitle' => '',
                    'desc' => '',
                    'category' => '',
                    'episode_num' => '',
                    'episode_nums' => [],
                    'rating' => '',
                    'icon' => '',
                    'images' => [], // New: store program artwork
                    'new' => false,
                    'previously_shown' => false,
                    'premiere' => false,
                    'urls' => [],
                    'production_year' => null,
                ];

                while (@$innerReader->read()) {
                    if ($innerReader->nodeType == XMLReader::ELEMENT) {
                        $this->applyProgrammeElement($innerReader, $innerReader->name, $programme);
                    }
                }
                $innerReader->close();

                if ($programme['title']) {
                    yield $programme;
                }
            }
        }
        $programReader->close();
    }

    /**
     * Parse XMLTV datetime format
     */
    protected function parseXmltvDateTime(string $datetime): ?Carbon
    {
        try {
            // The XMLTV DTD allows an initial substring of YYYYMMDDhhmmss, so hour/minute/second
            // precision below full seconds is valid and must not be discarded.
            if (preg_match('/(\d{8,14})\s*([+-]\d{4})?/', $datetime, $matches) && strlen($matches[1]) % 2 === 0) {
                $digits = str_pad($matches[1], 14, '0');
                $year = substr($digits, 0, 4);
                $month = substr($digits, 4, 2);
                $day = substr($digits, 6, 2);
                $hour = substr($digits, 8, 2);
                $minute = substr($digits, 10, 2);
                $second = substr($digits, 12, 2);
                $timezone = $matches[2] ?? '+0000';

                $dateString = "{$year}-{$month}-{$day} {$hour}:{$minute}:{$second}";

                if (preg_match('/([+-])(\d{2})(\d{2})/', $timezone, $tzMatches)) {
                    $tzString = $tzMatches[1].$tzMatches[2].':'.$tzMatches[3];
                    $dateString .= ' '.$tzString;
                }

                return Carbon::parse($dateString);
            }
        } catch (Exception $e) {
            Log::warning("Failed to parse XMLTV datetime: {$datetime}");
        }

        return null;
    }

    /**
     * Populate the epg_programmes DB table from the JSONL cache for DVR-enabled playlists.
     *
     * Public so it can be called directly (e.g. from an artisan command) when a DVR
     * mapping is added after an EPG was last cached.
     */
    public function populateDvrProgrammes(Epg $epg): void
    {
        if (! $epg->hasDvrEnabled()) {
            return;
        }

        $this->writeDvrProgrammes($epg);
    }

    /**
     * Refresh the epg_programmes rows for an EPG within the DVR lookahead window.
     *
     * When $trackProgress is set, cache_progress is advanced from DVR_PROGRESS_START
     * towards 99 as rows are written, using $estimatedTotal (the cached programme
     * count, an upper bound for the window) as the denominator.
     */
    protected function writeDvrProgrammes(Epg $epg, bool $trackProgress = false, int $estimatedTotal = 0): void
    {
        Log::debug("Populating epg_programmes for EPG {$epg->name} (id={$epg->id})");

        // Delete stale rows for this EPG so we do a clean refresh
        EpgProgramme::where('epg_id', $epg->id)->delete();

        $now = now();
        $from = $now->copy()->subDay()->startOfDay();
        $to = $now->copy()->addDays(30)->endOfDay();

        $batch = [];
        $inserted = 0;
        $skipped = 0;

        $processed = 0;
        $lastProgressUpdate = 0;
        $progressRange = 99 - self::DVR_PROGRESS_START;
        $advanceProgress = function () use ($epg, $trackProgress, $estimatedTotal, $progressRange, &$processed, &$lastProgressUpdate): void {
            $processed++;
            if (! $trackProgress || $estimatedTotal <= 0 || $processed - $lastProgressUpdate < 5000) {
                return;
            }
            $lastProgressUpdate = $processed;
            $epg->update([
                'cache_progress' => min(99, self::DVR_PROGRESS_START + round(($processed / $estimatedTotal) * $progressRange)),
            ]);
        };

        $store = $this->programmeStore($epg);
        if ($store !== null) {
            foreach ($store->readForDvr($from->format('Y-m-d'), $to->format('Y-m-d')) as [$channelId, $programme]) {
                $this->bufferDvrProgramme($epg, $channelId, $programme, $batch, $inserted, $skipped);
                $advanceProgress();
            }
        } else {
            // Legacy JSONL scan: v1 caches, or v2 caches written before the SQLite switch.
            $current = $from->copy();
            while ($current->lte($to)) {
                $date = $current->format('Y-m-d');
                $filePath = $this->getActiveCacheFilePath($epg, "programmes-{$date}.jsonl");

                if (! Storage::disk('local')->exists($filePath)) {
                    $current->addDay();

                    continue;
                }

                $handle = fopen(Storage::disk('local')->path($filePath), 'r');
                if (! $handle) {
                    $current->addDay();

                    continue;
                }

                while (($line = fgets($handle)) !== false) {
                    $line = trim($line);
                    if (empty($line)) {
                        continue;
                    }

                    $record = json_decode($line, true);
                    if (! $record || ! isset($record['channel'], $record['programme'])) {
                        continue;
                    }

                    $this->bufferDvrProgramme($epg, (string) $record['channel'], $record['programme'], $batch, $inserted, $skipped);
                    $advanceProgress();
                }

                fclose($handle);
                $current->addDay();
            }
        }

        // Flush remaining
        if (! empty($batch)) {
            try {
                EpgProgramme::insert($batch);
                $inserted += count($batch);
            } catch (Exception $e) {
                Log::error("DVR programme final batch insert failed (EPG {$epg->id}): {$e->getMessage()}");
                $skipped += count($batch);
            }
        }

        Log::debug("EPG programmes populated for DVR: {$inserted} inserted, {$skipped} skipped", [
            'epg_id' => $epg->id,
            'epg_name' => $epg->name,
        ]);
    }

    /**
     * Normalize one cached programme into an `epg_programmes` row and append it
     * to $batch, flushing to the DB every 500 rows. Shared by the SQLite and
     * legacy-JSONL code paths in {@see writeDvrProgrammes()}.
     *
     * @param  array<string, mixed>  $p  programme payload (canonical shape)
     * @param  list<array<string, mixed>>  $batch
     */
    protected function bufferDvrProgramme(Epg $epg, string $epgChannelId, array $p, array &$batch, int &$inserted, int &$skipped): void
    {
        try {
            $appTz = config('app.timezone', 'UTC');
            $startTime = isset($p['start']) ? Carbon::parse($p['start'])->setTimezone($appTz) : null;
            $endTime = isset($p['stop']) ? Carbon::parse($p['stop'])->setTimezone($appTz) : null;

            if (! $startTime || ! $endTime) {
                $skipped++;

                return;
            }

            // Parse season/episode from all episode-num entries in the programme.
            [$season, $episode] = $this->parseEpisodeNumbers($p);

            // Normalize provider-quirky free-text fields. Some feeds smuggle a
            // "ᴺᵉʷ" superscript marker into the title and prefix descriptions
            // with "S## E### Subtitle\nDescription" instead of using proper
            // <new/> / <episode-num> / <subtitle> elements.
            $titleNorm = EpgProgrammeNormalizer::normalizeTitle($p['title'] ?? null);
            $subtitle = $this->nullableString($p['subtitle'] ?? null, 500);
            $description = $this->nullableString($p['desc'] ?? null);
            if ($subtitle === null || $season === null || $episode === null) {
                $extracted = EpgProgrammeNormalizer::extractSeasonEpisodeFromDescription($description);
                if ($extracted['season'] !== null || $extracted['episode'] !== null) {
                    $season ??= $extracted['season'];
                    $episode ??= $extracted['episode'];
                    if ($subtitle === null && $extracted['subtitle'] !== null) {
                        $subtitle = mb_substr($extracted['subtitle'], 0, 500);
                    }
                    $description = $extracted['description'];
                }
            }

            $batch[] = [
                'epg_id' => $epg->id,
                'epg_channel_id' => mb_substr($epgChannelId, 0, 500),
                'title' => mb_substr($titleNorm['title'], 0, 500),
                'subtitle' => $subtitle,
                'description' => $description,
                'category' => $this->nullableString($p['category'] ?? null, 255),
                // Raw insert bypasses Eloquent casts. The `start_time`/`end_time`
                // columns are cast as `datetime` which Eloquent interprets in
                // `app.timezone`. We must therefore write the wall-clock of
                // `app.timezone` (NOT UTC) so round-tripping yields correct UTC.
                'start_time' => $startTime->copy()->tz(config('app.timezone'))->toDateTimeString(),
                'end_time' => $endTime->copy()->tz(config('app.timezone'))->toDateTimeString(),
                'episode_num' => $this->nullableString($p['episode_num'] ?? null, 255),
                'season' => $season,
                'episode' => $episode,
                'is_new' => (bool) ($p['new'] ?? false) || $titleNorm['isNew'],
                'previously_shown' => (bool) ($p['previously_shown'] ?? false),
                'premiere' => (bool) ($p['premiere'] ?? false),
                'icon' => $this->nullableString($p['icon'] ?? null, 500),
                'rating' => $this->nullableString($p['rating'] ?? null, 50),
                'created_at' => now()->toDateTimeString(),
                'updated_at' => now()->toDateTimeString(),
            ];
        } catch (Exception $e) {
            Log::warning("DVR programme parse error (EPG {$epg->id}): {$e->getMessage()}");
            $skipped++;
        }

        // Flush outside the per-record try-catch so a failed insert doesn't
        // leave the batch dirty and cascade failures.
        if (count($batch) >= 500) {
            try {
                EpgProgramme::insert($batch);
                $inserted += count($batch);
            } catch (Exception $e) {
                Log::error("DVR programme batch insert failed (EPG {$epg->id}): {$e->getMessage()}");
                $skipped += count($batch);
            }
            $batch = [];
        }
    }

    /**
     * Return null for blank/empty strings, otherwise truncate to the column limit.
     */
    protected function nullableString(?string $value, ?int $maxLength = null): ?string
    {
        if ($value === null || $value === '') {
            return null;
        }

        return $maxLength !== null ? mb_substr($value, 0, $maxLength) : $value;
    }

    /**
     * Parse season and episode integers from XMLTV episode-num data.
     *
     * Priority order:
     *   1. Explicit `system="xmltv_ns"` entry — 0-indexed dot notation ("S.E.P"),
     *      converted to 1-indexed integers (e.g. "1.2." → season 2, episode 3).
     *   2. Explicit `system="onscreen"` entry — 1-indexed SxxExx literal
     *      (e.g. "S02E05" → season 2, episode 5).
     *   3. Heuristic on the raw `episode_num` string when no explicit system tag:
     *      dots → treated as xmltv_ns (0-indexed); SxxExx → treated as onscreen (1-indexed).
     *
     * @param  array<string, mixed>  $programme  Parsed programme payload from parseProgrammesStream
     * @return array{0: int|null, 1: int|null} [season, episode]
     */
    protected function parseEpisodeNumbers(array $programme): array
    {
        return EpisodeNumberParser::fromProgramme($programme);
    }
}
