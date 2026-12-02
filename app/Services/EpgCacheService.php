<?php

namespace App\Services;

use App\Enums\EpgSourceType;
use App\Enums\PlaylistChannelId;
use App\Enums\Status;
use App\Facades\PlaylistFacade;
use App\Models\CustomPlaylist;
use App\Models\Epg;
use App\Models\EpgProgramme;
use App\Models\MergedPlaylist;
use App\Models\Playlist;
use App\Models\PlaylistAlias;
use App\Support\EpgProgrammeArtwork;
use App\Support\EpgProgrammeNormalizer;
use App\Support\EpisodeNumberParser;
use Carbon\Carbon;
use Exception;
use Filament\Actions\Action;
use Filament\Forms\Components\Select;
use Filament\Forms\Components\TextInput;
use Filament\Notifications\Notification;
use Generator;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\Storage;
use JsonMachine\Items;
use JsonMachine\JsonDecoder\ExtJsonDecoder;
use XMLReader;

/**
 * Service to handle EPG caching operations
 */
class EpgCacheService
{
    private const CACHE_VERSION = 'v2';

    /** Older cache versions that are still served for reads until the next sync writes v2. */
    private const PREVIOUS_CACHE_VERSIONS = ['v1'];

    private const CHANNELS_FILE = 'channels.json';

    private const METADATA_FILE = 'metadata.json';

    private const MAX_PROGRAMMES = 10000000; // Safety limit

    /**
     * Single-file SQLite store of all cached programmes for an EPG, written
     * inside the versioned cache dir. Replaces the legacy per-date
     * `programmes-{date}.jsonl` files and their `.index.json` offset index;
     * reads fall back to the JSONL scan when this file is absent (v1 caches, or
     * v2 caches written before the SQLite switch).
     *
     * @see EpgProgrammeStore
     */
    private const PROGRAMMES_DB_FILE = 'programmes.sqlite';

    /**
     * cache_progress value at which XML parsing hands off to the DVR epg_programmes
     * population, for EPGs consumed by a DVR-enabled playlist. Parsing reports
     * 0-60%, the DVR phase 60-99%, and 100% only once both are done.
     */
    private const DVR_PROGRESS_START = 60;

    /**
     * Per-instance memo of opened {@see EpgProgrammeStore} read handles, keyed
     * by EPG id (null = no SQLite store, use the JSONL fallback). A single
     * request reads the same store repeatedly (the batch endpoint alone reads
     * date + next day for up to 100 channels).
     *
     * @var array<int, EpgProgrammeStore|null>
     */
    private array $programmeStores = [];

    /**
     * Get the cache directory path for an EPG
     */
    private function getCacheDir(Epg $epg): string
    {
        return "epg-cache/{$epg->uuid}/".self::CACHE_VERSION;
    }

    /**
     * Get cache file path for write operations (always current version).
     */
    private function getCacheFilePath(Epg $epg, string $filename): string
    {
        return $this->getCacheDir($epg).'/'.$filename;
    }

    /**
     * Returns the directory of the best available cache: current version first,
     * then each legacy version in order. Falls back to the current version path
     * (which may not yet exist) when no cache has been written yet.
     *
     * Used by read operations so existing v1 caches continue to be served until
     * the next scheduled sync writes a fresh v2 cache.
     */
    private function getActiveCacheDir(Epg $epg): string
    {
        $currentDir = $this->getCacheDir($epg);
        if (Storage::disk('local')->exists($currentDir.'/'.self::METADATA_FILE)) {
            return $currentDir;
        }

        foreach (self::PREVIOUS_CACHE_VERSIONS as $version) {
            $legacyDir = "epg-cache/{$epg->uuid}/{$version}";
            if (Storage::disk('local')->exists($legacyDir.'/'.self::METADATA_FILE)) {
                return $legacyDir;
            }
        }

        return $currentDir;
    }

    /**
     * Get cache file path for read operations (uses the active/best available version).
     */
    private function getActiveCacheFilePath(Epg $epg, string $filename): string
    {
        return $this->getActiveCacheDir($epg).'/'.$filename;
    }

    /**
     * Check if cache is valid
     */
    public function isCacheValid(Epg $epg): bool
    {
        // CRITICAL: If EPG is currently being processed, cache is NOT valid
        // This prevents race condition where we try to read a cache being regenerated
        if ($epg->processing_phase === 'cache' || $epg->status === Status::Processing) {
            return false;
        }

        $metadataPath = $this->getActiveCacheFilePath($epg, self::METADATA_FILE);

        if (! Storage::disk('local')->exists($metadataPath)) {
            return false;
        }

        try {
            // Use json_decode for metadata parsing since it will be a small file
            $metadata = json_decode(Storage::disk('local')->get($metadataPath), true);

            // Check if EPG source file has been modified since cache was created.
            // If the source file no longer exists (e.g. cleaned up after caching,
            // or lost on a volume restart), treat the existing cache as still valid.
            $epgFilePath = Storage::disk('local')->path($epg->file_path);
            if (file_exists($epgFilePath)) {
                $epgFileModified = filemtime($epgFilePath);
                $cacheCreated = $metadata['cache_created'] ?? 0;

                return $epgFileModified <= $cacheCreated;
            }

            return true;
        } catch (Exception $e) {
            Log::warning("Invalid cache metadata for EPG {$epg->uuid}: {$e->getMessage()}");

            return false;
        }
    }

    /**
     * Cache EPG data from XML file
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
     * Everything after the parse: metadata.json, the EPG's cache fields and counts, and the DVR
     * epg_programmes population. Shared with the Rust worker's cache build
     * (App\Jobs\RustWorker\EpgCacheGenerated), which does the parse itself.
     *
     * @param  array{channels: int, programmes: int, date_range: array{min_date: ?string, max_date: ?string}}  $stats
     * @param  bool  $populateDvr  false when the Rust worker populates the DVR rows instead
     *                             (App\Jobs\RustWorker\EpgDvrProgrammesPopulated then calls finishDvrPopulation())
     */
    public function finishCacheBuild(Epg $epg, array $stats, bool $hasDvr, bool $populateDvr = true): void
    {
        // Drop any read handle memoized before this rebuild so the freshly
        // swapped-in SQLite store (not the pre-rebuild file, or a cached
        // "no store, use JSONL" null) is what populateDvrProgrammes and
        // later reads on this instance pick up.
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

        // Populate epg_programmes DB table for DVR-enabled playlists
        if ($hasDvr && $populateDvr) {
            $this->writeDvrProgrammes($epg, trackProgress: true, estimatedTotal: $stats['programmes']);
            $this->finishDvrPopulation($epg);

            return;
        }

        // Release the read handle opened while populating DVR so a long-lived
        // service instance (a command caching several EPGs) does not hold one
        // open PDO connection per EPG for the rest of its life.
        $this->forgetProgrammeStore($epg);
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
     * Apply a single XMLTV programme child element's value to the $programme array.
     *
     * Shared by both the single-pass writer and the stream generator to avoid
     * maintaining two identical switch blocks.
     *
     * @param  array<string, mixed>  $programme
     */
    private function applyProgrammeElement(XMLReader $reader, string $elementName, array &$programme): void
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
    private function parseAndSaveEpgDataSinglePass(Epg $epg, string $filePath, int $totalChannels, int $totalProgrammes, int $progressCeiling = 99): array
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
    private function saveChannelBatchOptimized(Epg $epg, array $channelBatch, bool $isFirst): void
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
     * Absolute path of the current-version SQLite programme store, or null when
     * the EPG has no complete current cache (never cached, mid-rebuild, or still
     * on a legacy layout). Used by {@see EpgCacheEnrichmentService} so it never
     * touches anything but a finished current-version store.
     */
    public function getProgrammeStorePath(Epg $epg): ?string
    {
        $disk = Storage::disk('local');
        $path = $this->getCacheFilePath($epg, self::PROGRAMMES_DB_FILE);

        if (! $disk->exists($this->getCacheFilePath($epg, self::METADATA_FILE)) || ! $disk->exists($path)) {
            return null;
        }

        return $disk->path($path);
    }

    /**
     * Open (once per request) the SQLite programme store for an EPG, or null
     * when the active cache predates the SQLite switch (v1 caches, or v2 caches
     * still holding `programmes-{date}.jsonl`) so callers use the JSONL scan.
     */
    private function programmeStore(Epg $epg): ?EpgProgrammeStore
    {
        if (array_key_exists($epg->id, $this->programmeStores)) {
            return $this->programmeStores[$epg->id];
        }

        $path = $this->getActiveCacheFilePath($epg, self::PROGRAMMES_DB_FILE);
        if (! Storage::disk('local')->exists($path)) {
            return $this->programmeStores[$epg->id] = null;
        }

        try {
            return $this->programmeStores[$epg->id] = EpgProgrammeStore::openRead(
                Storage::disk('local')->path($path)
            );
        } catch (Exception $e) {
            Log::warning("Failed to open EPG programme store for {$epg->uuid}: {$e->getMessage()}");

            return $this->programmeStores[$epg->id] = null;
        }
    }

    /**
     * Close and forget the memoized programme store read handle for an EPG.
     * Called after a cache rebuild so the next {@see programmeStore()} reopens
     * against the freshly written SQLite file, and so a long-lived service
     * instance (e.g. a command caching several EPGs) does not accumulate open
     * PDO handles.
     */
    private function forgetProgrammeStore(Epg $epg): void
    {
        if (array_key_exists($epg->id, $this->programmeStores)) {
            $this->programmeStores[$epg->id]?->close();
            unset($this->programmeStores[$epg->id]);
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
     * Get cached channels
     */
    public function getCachedChannels(Epg $epg, int $page = 1, int $perPage = 50): array
    {
        $channelsPath = $this->getActiveCacheFilePath($epg, self::CHANNELS_FILE);

        if (! Storage::disk('local')->exists($channelsPath)) {
            return [
                'channels' => [],
                'pagination' => [
                    'current_page' => $page,
                    'per_page' => $perPage,
                    'total_channels' => 0,
                    'returned_channels' => 0,
                    'has_more' => false,
                    'next_page' => null,
                ],
            ];
        }

        try {
            // Use JsonMachine for memory-efficient parsing - single iteration
            $channelsStream = Items::fromFile(
                Storage::disk('local')->path($channelsPath),
                ['decoder' => new ExtJsonDecoder(true)]
            );

            // Single pass through the data to collect pagination info
            $channels = [];
            $totalChannels = 0;
            $skip = ($page - 1) * $perPage;
            $collected = 0;
            $hasMore = false;

            foreach ($channelsStream as $channelId => $channel) {
                $totalChannels++;

                // Skip to the desired page
                if ($totalChannels <= $skip) {
                    continue;
                }

                // Collect channels for this page
                if ($collected < $perPage) {
                    $channels[$channelId] = $channel;
                    $collected++;
                } else {
                    // We have enough for this page, and there's at least one more
                    $hasMore = true;
                    break;
                }
            }

            return [
                'channels' => $channels,
                'pagination' => [
                    'current_page' => $page,
                    'per_page' => $perPage,
                    'total_channels' => $skip + $collected + ($hasMore ? 1 : 0), // Estimate
                    'returned_channels' => count($channels),
                    'has_more' => $hasMore,
                    'next_page' => $hasMore ? $page + 1 : null,
                ],
            ];
        } catch (Exception $e) {
            Log::error("Error reading cached channels: {$e->getMessage()}");

            return [
                'channels' => [],
                'pagination' => [
                    'current_page' => $page,
                    'per_page' => $perPage,
                    'total_channels' => 0,
                    'returned_channels' => 0,
                    'has_more' => false,
                    'next_page' => null,
                ],
            ];
        }
    }

    /**
     * Offset the start/stop of each programme by a channel's EPG shift (tvg_shift).
     *
     * @param  array<int, array<string, mixed>>  $programmes
     * @return array<int, array<string, mixed>>
     */
    public static function shiftProgrammes(array $programmes, int $hours): array
    {
        if ($hours === 0) {
            return $programmes;
        }

        foreach ($programmes as &$programme) {
            foreach (['start', 'stop'] as $key) {
                if (! empty($programme[$key])) {
                    $programme[$key] = Carbon::parse($programme[$key])->addHours($hours)->toIso8601String();
                }
            }
        }

        return $programmes;
    }

    /**
     * Get cached programmes for a specific date and channels
     */
    public function getCachedProgrammes(Epg $epg, string $date, array $channelIds = []): array
    {
        $store = $this->programmeStore($epg);
        if ($store !== null) {
            try {
                return $store->read($date, array_values($channelIds));
            } catch (Exception $e) {
                Log::error("Error reading programme store for date {$date}: {$e->getMessage()}");

                return [];
            }
        }

        // Legacy JSONL scan: v1 caches, or v2 caches written before the SQLite switch.
        $programmesPath = $this->getActiveCacheFilePath($epg, "programmes-{$date}.jsonl");

        if (! Storage::disk('local')->exists($programmesPath)) {
            return [];
        }

        try {
            $programmes = [];
            $fullPath = Storage::disk('local')->path($programmesPath);

            // Read JSONL file line by line
            if (($handle = fopen($fullPath, 'r')) !== false) {
                while (($line = fgets($handle)) !== false) {
                    $line = trim($line);
                    if (empty($line)) {
                        continue;
                    }

                    try {
                        $record = json_decode($line, true);
                        if (! $record || ! isset($record['channel']) || ! isset($record['programme'])) {
                            continue;
                        }

                        $channelId = $record['channel'];
                        $programme = $record['programme'];

                        // Filter by channel IDs if provided
                        if (! empty($channelIds) && ! in_array($channelId, $channelIds)) {
                            continue;
                        }

                        if (! isset($programmes[$channelId])) {
                            $programmes[$channelId] = [];
                        }
                        $programmes[$channelId][] = $programme;
                    } catch (Exception $lineError) {
                        Log::warning("Failed to parse programme line: {$lineError->getMessage()}");

                        continue;
                    }
                }
                fclose($handle);
            }

            return $programmes;
        } catch (Exception $e) {
            Log::error("Error reading cached programmes for date {$date}: {$e->getMessage()}");

            return [];
        }
    }

    /**
     * Get cached programmes for a date range and channels
     */
    public function getCachedProgrammesRange(Epg $epg, string $startDate, string $endDate, array $channelIds = []): array
    {
        $allProgrammes = [];
        $currentDate = Carbon::parse($startDate);
        $endDateCarbon = Carbon::parse($endDate);

        while ($currentDate <= $endDateCarbon) {
            $dateStr = $currentDate->format('Y-m-d');

            // Stream programmes for this date
            foreach ($this->streamCachedProgrammesForDate($epg, $dateStr, $channelIds) as $channelId => $programmes) {
                if (! isset($allProgrammes[$channelId])) {
                    $allProgrammes[$channelId] = [];
                }
                $allProgrammes[$channelId] = array_merge($allProgrammes[$channelId], $programmes);
            }
            $currentDate->addDay();
        }

        // Sort programmes by start time within each channel using generators
        foreach ($allProgrammes as $channelId => $programmes) {
            usort($allProgrammes[$channelId], function ($a, $b) {
                return strcmp($a['start'], $b['start']);
            });
        }

        return $allProgrammes;
    }

    /**
     * Stream every programme of [$epg] on air at some point in `($fromTs, $toTs)`,
     * across all its channels. Reads the SQLite store only, so a legacy JSONL
     * cache yields nothing until its next rebuild.
     *
     * @return Generator<int, array{channel_id: string, start_ts: int, stop_ts: int|null, title: string, subtitle: string}>
     */
    public function programmesAiring(Epg $epg, int $fromTs, int $toTs): Generator
    {
        $store = $this->programmeStore($epg);
        if ($store === null) {
            return;
        }

        // Buckets are local dates and programmes can start the day before
        $dates = [];
        for ($day = Carbon::createFromTimestampUTC($fromTs)->subDays(2); $day->getTimestamp() <= $toTs + 86400; $day->addDay()) {
            $dates[] = $day->format('Y-m-d');
        }

        try {
            yield from $store->readAiring($dates, $fromTs, $toTs);
        } catch (Exception $e) {
            Log::error("Error reading airing programmes for EPG {$epg->uuid}: {$e->getMessage()}");
        }
    }

    /**
     * Stream cached programmes for a specific date using generators with JSONL format
     */
    private function streamCachedProgrammesForDate(Epg $epg, string $date, array $channelIds = []): Generator
    {
        $store = $this->programmeStore($epg);
        if ($store !== null) {
            try {
                foreach ($store->read($date, array_values($channelIds)) as $channelId => $programmes) {
                    yield $channelId => $programmes;
                }
            } catch (Exception $e) {
                Log::error("Error streaming programme store for date {$date}: {$e->getMessage()}");
            }

            return;
        }

        // Legacy JSONL scan: v1 caches, or v2 caches written before the SQLite switch.
        $programmesPath = $this->getActiveCacheFilePath($epg, "programmes-{$date}.jsonl");
        if (! Storage::disk('local')->exists($programmesPath)) {
            return;
        }

        try {
            $channelProgrammes = [];
            $fullPath = Storage::disk('local')->path($programmesPath);

            // Read JSONL file line by line
            if (($handle = fopen($fullPath, 'r')) !== false) {
                while (($line = fgets($handle)) !== false) {
                    $line = trim($line);
                    if (empty($line)) {
                        continue;
                    }

                    try {
                        $record = json_decode($line, true);
                        if (! $record || ! isset($record['channel']) || ! isset($record['programme'])) {
                            continue;
                        }

                        $channelId = $record['channel'];
                        $programme = $record['programme'];

                        // Filter by channel IDs if provided
                        if (! empty($channelIds) && ! in_array($channelId, $channelIds)) {
                            continue;
                        }

                        if (! isset($channelProgrammes[$channelId])) {
                            $channelProgrammes[$channelId] = [];
                        }
                        $channelProgrammes[$channelId][] = $programme;
                    } catch (Exception $lineError) {
                        Log::warning("Failed to parse programme line: {$lineError->getMessage()}");

                        continue;
                    }
                }
                fclose($handle);
            }

            // Yield each channel's programmes
            foreach ($channelProgrammes as $channelId => $programmes) {
                yield $channelId => $programmes;
            }
        } catch (Exception $e) {
            Log::error("Error streaming cached programmes for date {$date}: {$e->getMessage()}");
        }
    }

    /**
     * Get cache metadata
     */
    public function getCacheMetadata(Epg $epg): ?array
    {
        $metadataPath = $this->getActiveCacheFilePath($epg, self::METADATA_FILE);
        if (! Storage::disk('local')->exists($metadataPath)) {
            return null;
        }
        try {
            $metadata = json_decode(Storage::disk('local')->get($metadataPath), true);

            return $metadata;
        } catch (Exception $e) {
            Log::error("Error reading cache metadata: {$e->getMessage()}");

            return null;
        }
    }

    /**
     * Clear cache for an EPG
     */
    public function clearCache(Epg $epg): bool
    {
        try {
            $this->markCacheCleared($epg);

            // Delete current version directory
            Storage::disk('local')->deleteDirectory($this->getCacheDir($epg));

            // Also delete any legacy version directories so stale data is not left on disk
            foreach (self::PREVIOUS_CACHE_VERSIONS as $version) {
                Storage::disk('local')->deleteDirectory("epg-cache/{$epg->uuid}/{$version}");
            }

            // Log cache clearing
            Log::debug("Cleared cache for EPG {$epg->name}");

            return true;
        } catch (Exception $e) {
            Log::error("Failed to clear cache for EPG {$epg->name}: {$e->getMessage()}");

            return false;
        }
    }

    /**
     * Flag the EPG as not cached. clearCache()'s database half: the Rust worker deletes the
     * cache files itself, under its per-EPG build lock.
     */
    public function markCacheCleared(Epg $epg): void
    {
        $epg->update([
            'is_cached' => false,
            'cache_meta' => null,
            'cache_progress' => 0,
        ]);
    }

    /**
     * Parse XMLTV datetime format
     */
    private function parseXmltvDateTime(string $datetime): ?Carbon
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
     * Get the cache file path for a playlist
     */
    public static function getPlaylistEpgCachePath(
        Playlist|MergedPlaylist|CustomPlaylist|PlaylistAlias $playlist,
        bool $compressed = false
    ): string {
        // Need to ensure unique filenames across all playlist types
        $id = $playlist->getTable().'-'.$playlist->id;
        $filename = "$id-epg";
        if ($compressed) {
            $filename .= '.xml.gz';
        } else {
            $filename .= '.xml';
        }

        return 'playlist-epg-files/'.$filename;
    }

    /**
     * Clear cache for a specific playlist
     */
    public static function clearPlaylistEpgCacheFile($playlist): bool
    {
        $disk = Storage::disk('local');
        $xmlPath = self::getPlaylistEpgCachePath($playlist, false);
        $gzPath = self::getPlaylistEpgCachePath($playlist, true);

        try {
            $cleared = false;
            if ($disk->exists($xmlPath)) {
                $disk->delete($xmlPath);
                $cleared = true;
            }
            if ($disk->exists($gzPath)) {
                $disk->delete($gzPath);
                $cleared = true;
            }
            Log::debug("Cleared EPG file cache for playlist {$playlist->name}");

            return $cleared;
        } catch (Exception $e) {
            Log::error("Failed to clear playlist EPG cache: {$e->getMessage()}");
        }

        return false;
    }

    /**
     * Clear the cached EPG of a just-saved playlist, and of the aliases inheriting
     * its output settings, when the save renumbered its channels in a way that
     * changes their tvg-ids. Otherwise the cached XML would put a channel's
     * programmes on another channel. Numbering changes that leave the tvg-ids
     * alone keep the cache.
     */
    public static function clearIfTvgIdsRenumbered(Playlist|CustomPlaylist|MergedPlaylist $playlist): void
    {
        // Only number-based tvg-ids follow the output numbering.
        if ($playlist->id_channel_by !== PlaylistChannelId::Number) {
            return;
        }

        // Forced numbering renumbers every channel in output order, so toggling it
        // (or reordering while it's on) changes the ids. Without it, sorting by
        // number leaves the ids alone: only unnumbered channels take sequence
        // numbers, and those keep their relative order either way.
        $renumbered = $playlist->wasChanged('force_channel_numbering')
            || ($playlist->force_channel_numbering && $playlist->wasChanged('sort_by_channel_number'));
        if (! $renumbered) {
            return;
        }

        self::clearPlaylistEpgCacheFile($playlist);

        $aliasForeignKey = match (true) {
            $playlist instanceof CustomPlaylist => 'custom_playlist_id',
            $playlist instanceof MergedPlaylist => 'merged_playlist_id',
            default => 'playlist_id',
        };
        // clearPlaylistEpgCacheFile() returns false when there was nothing to clear;
        // Builder::each() stops on the first false return, so the callback must not
        // forward it or later aliases get silently skipped.
        PlaylistAlias::where($aliasForeignKey, $playlist->id)
            ->each(function (PlaylistAlias $alias) {
                self::clearPlaylistEpgCacheFile($alias);
            });
    }

    /**
     * Clear EPG file caches for all playlist types (source, custom, merged, aliases)
     * that contain any of the given channel IDs.
     *
     * Executes 4 DB queries then one bulk Storage::delete - no model hydration, no N+1.
     */
    public static function clearForChannelIds(array $channelIds): void
    {
        if (empty($channelIds)) {
            return;
        }

        // Source playlist IDs from the channels table
        $sourceIds = DB::table('channels')
            ->whereIn('id', $channelIds)
            ->whereNotNull('playlist_id')
            ->distinct()
            ->pluck('playlist_id')
            ->all();

        // Custom playlist IDs via the channel_custom_playlist pivot
        $customIds = DB::table('channel_custom_playlist')
            ->whereIn('channel_id', $channelIds)
            ->distinct()
            ->pluck('custom_playlist_id')
            ->all();

        self::bulkDeleteCacheFiles(self::withDependentPlaylists($sourceIds, $customIds));
    }

    /**
     * Clear EPG file caches for all playlist types that output a channel using the
     * given AED profile, either directly or through the channel's group. AED
     * programmes are built when the EPG file is generated, so a cached file keeps
     * serving the old profile's output until it expires.
     */
    public static function clearForAedProfile(int $aedProfileId): void
    {
        self::bulkDeleteCacheFiles(self::aedProfileCacheTargets($aedProfileId));
    }

    /**
     * Resolve the playlist IDs (by table) whose EPG output uses the given AED profile.
     * Split out from clearForAedProfile() so a profile delete can resolve them before
     * the foreign keys are nulled and clear them after.
     *
     * Uses subqueries rather than loading channel IDs, since a group-level profile
     * can cover thousands of channels.
     *
     * @return array<string, array<int>>
     */
    public static function aedProfileCacheTargets(int $aedProfileId): array
    {
        $profileGroupIds = DB::table('groups')
            ->where('aed_profile_id', $aedProfileId)
            ->select('id');

        // Source playlists owning a channel or group with the profile
        $sourceIds = DB::table('groups')
            ->where('aed_profile_id', $aedProfileId)
            ->whereNotNull('playlist_id')
            ->distinct()
            ->pluck('playlist_id')
            ->merge(DB::table('channels')
                ->where('aed_profile_id', $aedProfileId)
                ->whereNotNull('playlist_id')
                ->distinct()
                ->pluck('playlist_id'))
            ->unique()
            ->values()
            ->all();

        // Custom playlists containing any of those channels
        $customIds = DB::table('channel_custom_playlist as ccp')
            ->join('channels as c', 'c.id', '=', 'ccp.channel_id')
            ->where(fn ($query) => $query
                ->where('c.aed_profile_id', $aedProfileId)
                ->orWhereIn('c.group_id', $profileGroupIds))
            ->distinct()
            ->pluck('ccp.custom_playlist_id')
            ->all();

        return self::withDependentPlaylists($sourceIds, $customIds);
    }

    /**
     * Expand affected source and custom playlist IDs with the merged playlists and
     * aliases that output them, keyed by table for bulkDeleteCacheFiles().
     *
     * @return array<string, array<int>>
     */
    private static function withDependentPlaylists(array $sourceIds, array $customIds): array
    {
        // Merged playlist IDs via the merged_playlist_playlist pivot
        $mergedIds = $sourceIds
            ? DB::table('merged_playlist_playlist')
                ->whereIn('playlist_id', $sourceIds)
                ->distinct()
                ->pluck('merged_playlist_id')
                ->all()
            : [];

        // Alias IDs for any affected source or custom playlist
        $aliasIds = ($sourceIds || $customIds)
            ? DB::table('playlist_aliases')
                ->where(function ($q) use ($sourceIds, $customIds): void {
                    if ($sourceIds) {
                        $q->whereIn('playlist_id', $sourceIds);
                    }
                    if ($customIds) {
                        $q->orWhereIn('custom_playlist_id', $customIds);
                    }
                })
                ->distinct()
                ->pluck('id')
                ->all()
            : [];

        return [
            'playlists' => $sourceIds,
            'custom_playlists' => $customIds,
            'merged_playlists' => $mergedIds,
            'playlist_aliases' => $aliasIds,
        ];
    }

    /**
     * Clear EPG file caches for all playlist types affected by a group channel recount.
     *
     * Uses the group's known playlist_id directly (skips loading channel IDs into PHP)
     * and finds custom playlists via a JOIN on group_id.
     */
    public static function clearForGroup(int $groupId, int $playlistId): void
    {
        // Custom playlists that contain channels from this group
        $customIds = DB::table('channel_custom_playlist as ccp')
            ->join('channels as c', 'c.id', '=', 'ccp.channel_id')
            ->where('c.group_id', $groupId)
            ->distinct()
            ->pluck('ccp.custom_playlist_id')
            ->all();

        // Merged playlists that include this source playlist
        $mergedIds = DB::table('merged_playlist_playlist')
            ->where('playlist_id', $playlistId)
            ->distinct()
            ->pluck('merged_playlist_id')
            ->all();

        // Aliases pointing to this source playlist or any affected custom playlist
        $aliasIds = DB::table('playlist_aliases')
            ->where(function ($q) use ($playlistId, $customIds): void {
                $q->where('playlist_id', $playlistId);
                if ($customIds) {
                    $q->orWhereIn('custom_playlist_id', $customIds);
                }
            })
            ->distinct()
            ->pluck('id')
            ->all();

        self::bulkDeleteCacheFiles([
            'playlists' => [$playlistId],
            'custom_playlists' => $customIds,
            'merged_playlists' => $mergedIds,
            'playlist_aliases' => $aliasIds,
        ]);
    }

    /**
     * Clear EPG file cache for a custom playlist and any playlist aliases pointing to it.
     * Used when pivot channel_number values change (custom playlist channel recount).
     */
    public static function clearForCustomPlaylistId(int $customPlaylistId): void
    {
        $aliasIds = DB::table('playlist_aliases')
            ->where('custom_playlist_id', $customPlaylistId)
            ->pluck('id')
            ->all();

        self::bulkDeleteCacheFiles([
            'custom_playlists' => [$customPlaylistId],
            'playlist_aliases' => $aliasIds,
        ]);
    }

    /**
     * Build EPG cache file paths from a table → IDs map and delete them in one Storage call.
     */
    public static function bulkDeleteCacheFiles(array $tableIdMap): void
    {
        $paths = [];
        foreach ($tableIdMap as $table => $ids) {
            foreach ($ids as $id) {
                $paths[] = "playlist-epg-files/{$table}-{$id}-epg.xml";
                $paths[] = "playlist-epg-files/{$table}-{$id}-epg.xml.gz";
            }
        }
        if ($paths) {
            Storage::disk('local')->delete($paths);
        }
    }

    public static function getEpgTableAction()
    {
        return Action::make('Download EPG')
            ->label('Download EPG')
            ->icon('heroicon-o-arrow-down-tray')
            ->modalHeading('Download EPG')
            ->modalIcon('heroicon-o-arrow-down-tray')
            ->modalDescription('Select the EPG format to download and your download will begin immediately.')
            ->modalWidth('md')
            ->schema(function ($record) {
                $urls = PlaylistFacade::getUrls($record);

                return [
                    Select::make('format')
                        ->label('EPG Format')
                        ->options([
                            'uncompressed' => 'Uncompressed EPG',
                            'compressed' => 'Gzip Compressed EPG',
                        ])
                        ->default('uncompressed')
                        ->required()
                        ->reactive()
                        ->afterStateUpdated(function ($state, $set) use ($urls) {
                            if ($state === 'uncompressed') {
                                $set('download_url', $urls['epg']);
                            } else {
                                $set('download_url', $urls['epg_zip']);
                            }
                        })->hintAction(
                            Action::make('clear_cache')
                                ->icon('heroicon-m-trash')
                                ->label('Clear Cache')
                                ->requiresConfirmation()
                                ->color('warning')
                                ->modalIcon('heroicon-m-trash')
                                ->modalHeading('Clear Playlist EPG File Cache')
                                ->modalDescription('Clear the EPG file cache for this playlist? It will be automatically regenerated on the next download.')
                                ->action(function ($record, $state) {
                                    $status = self::clearPlaylistEpgCacheFile($record);
                                    if ($status) {
                                        Notification::make()
                                            ->title('Cache Cleared')
                                            ->success()
                                            ->send();
                                    } else {
                                        Notification::make()
                                            ->title('File not yet cached')
                                            ->warning()
                                            ->send();
                                    }
                                })
                        ),
                    TextInput::make('download_url')
                        ->label('Download URL')
                        ->default($urls['epg'])
                        ->required()
                        ->disabled()
                        ->dehydrated(fn (): bool => true),
                ];
            })
            ->action(function (array $data): void {
                $url = $data['download_url'] ?? '';
                if ($url) {
                    redirect($url);
                } else {
                    Notification::make()
                        ->title('Download URL not available')
                        ->danger()
                        ->send();
                }
            })
            ->modalSubmitActionLabel('Download EPG');
    }

    public static function getEpgPlaylistAction()
    {
        return Action::make('Download EPG')
            ->label('Download EPG')
            ->icon('heroicon-o-arrow-down-tray')
            ->modalHeading('Download EPG')
            ->modalIcon('heroicon-o-arrow-down-tray')
            ->modalDescription('Select the EPG format to download and your download will begin immediately.')
            ->modalWidth('md')
            ->schema(function ($record) {
                $urls = PlaylistFacade::getUrls($record);

                return [
                    Select::make('format')
                        ->label('EPG Format')
                        ->options([
                            'uncompressed' => 'Uncompressed EPG',
                            'compressed' => 'Gzip Compressed EPG',
                        ])
                        ->default('uncompressed')
                        ->required()
                        ->reactive()
                        ->afterStateUpdated(function ($state, $set) use ($urls) {
                            if ($state === 'uncompressed') {
                                $set('download_url', $urls['epg']);
                            } else {
                                $set('download_url', $urls['epg_zip']);
                            }
                        })
                        ->hintAction(
                            Action::make('clear_cache')
                                ->icon('heroicon-m-trash')
                                ->label('Clear Cache')
                                ->requiresConfirmation()
                                ->color('warning')
                                ->modalIcon('heroicon-m-trash')
                                ->modalHeading('Clear Playlist EPG File Cache')
                                ->modalDescription('Clear the EPG file cache for this playlist? It will be automatically regenerated on the next download.')
                                ->action(function ($record, $state) {
                                    $status = self::clearPlaylistEpgCacheFile($record);
                                    if ($status) {
                                        Notification::make()
                                            ->title('Cache Cleared')
                                            ->success()
                                            ->send();
                                    } else {
                                        Notification::make()
                                            ->title('File not yet cached')
                                            ->warning()
                                            ->send();
                                    }
                                })
                        ),
                    TextInput::make('download_url')
                        ->label('Download URL')
                        ->default($urls['epg'])
                        ->required()
                        ->disabled()
                        ->dehydrated(fn (): bool => true),
                ];
            })
            ->action(function (array $data): void {
                $url = $data['download_url'] ?? '';
                if ($url) {
                    redirect($url);
                } else {
                    Notification::make()
                        ->title('Download URL not available')
                        ->danger()
                        ->send();
                }
            })
            ->modalSubmitActionLabel('Download EPG');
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
    private function writeDvrProgrammes(Epg $epg, bool $trackProgress = false, int $estimatedTotal = 0): void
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
    private function bufferDvrProgramme(Epg $epg, string $epgChannelId, array $p, array &$batch, int &$inserted, int &$skipped): void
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
    private function nullableString(?string $value, ?int $maxLength = null): ?string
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
