<?php

namespace App\Jobs;

use App\Enums\CachedContentFileStatus;
use App\Models\CachedContentFile;
use App\Models\Channel;
use App\Models\Episode;
use App\Models\Playlist;
use App\Services\CachedContentDispatchService;
use App\Services\M3uProxyService;
use App\Services\RustWorker;
use App\Support\PrivateNetworkGuard;
use Illuminate\Bus\Queueable;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Bus\Dispatchable;
use Illuminate\Queue\InteractsWithQueue;
use Illuminate\Support\Carbon;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\Storage;
use InvalidArgumentException;
use RuntimeException;
use Throwable;

/**
 * Download one cached_content_files row's source (a VOD channel or series
 * episode) onto the `cache` disk.
 *
 * - One download per playlist at a time (a lock keyed by playlist, held until
 *   the download ends), and the job waits while the playlist is at its
 *   `available_streams` limit, so background downloads don't take the
 *   provider connections live viewers need.
 * - The job claims the row (moving it to Downloading) and hands the transfer
 *   to the Rust worker with the playlist's User-Agent and the item's custom
 *   URL override. The worker checks every hop (initial URL and each redirect)
 *   with the private network guard and pins it to the checked address,
 *   streams into `<path>.part` on the cache disk, then moves it into place.
 *   Byte progress is written every 1 MiB; cancelling (which deletes the row)
 *   stops it. App\Jobs\RustWorker\CachedContentDownloaded releases the lock
 *   and queues another attempt after a failure that warrants one.
 * - Waiting and backoff run on the Rust worker: it holds the next attempt for
 *   the delay, then hands it back (PanelJobRequested's
 *   `download_cached_content_file`). Attempts stop a day after the first.
 * - `failed()` marks the row Failed when the job runs out of attempts, so rows
 *   are never left stuck in Downloading.
 */
class DownloadCachedContentFile implements ShouldQueue
{
    use Dispatchable, InteractsWithQueue, Queueable;

    /**
     * Real failures (exceptions) allowed before giving up. Waits for a free
     * playlist slot don't count toward this.
     */
    public int $maxExceptions = 3;

    /**
     * Movie files can be multi-GB.
     */
    public int $timeout = 3600;

    /**
     * A Downloading row with no progress for this long is treated as
     * abandoned (worker crashed) and can be reclaimed.
     */
    public const STALE_DOWNLOAD_SECONDS = 600;

    /**
     * Seconds to wait before trying again when the playlist is busy.
     */
    private const BUSY_RELEASE_SECONDS = 120;

    private const DEFAULT_USER_AGENT = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/115.0.0.0 Safari/537.36';

    private const ALLOWED_EXTENSIONS = ['mp4', 'm4v', 'mkv', 'ts', 'avi', 'webm'];

    private const MAX_REDIRECTS = 5;

    /**
     * Seconds to wait before the next attempt after the first and second failure.
     */
    private const BACKOFF_SECONDS = [10, 60, 300];

    /**
     * @param  int  $exceptions  Failures of earlier attempts, counting toward $maxExceptions.
     * @param  int|null  $giveUpAt  When to stop attempting (a day after the first one was queued).
     */
    public function __construct(
        public int $cachedContentFileId,
        public int $exceptions = 0,
        public ?int $giveUpAt = null,
    ) {
        $this->onQueue('cache');
        $this->giveUpAt ??= now()->addDay()->getTimestamp();
    }

    /**
     * Keep attempting (through waits for a busy playlist) for a day.
     */
    public function retryUntil(): Carbon
    {
        return Carbon::createFromTimestamp($this->giveUpAt ?? now()->addDay()->getTimestamp());
    }

    /**
     * Backoff between attempts that failed with an exception.
     *
     * @return array<int, int>
     */
    public function backoff(): array
    {
        return self::BACKOFF_SECONDS;
    }

    /**
     * The lock that serializes downloads per playlist, held from the claim until the worker
     * reports back (or expires after the job's timeout).
     */
    public static function lockKey(?int $playlistId): string
    {
        return 'cached-content-download:playlist:'.($playlistId ?? 'none');
    }

    public function handle(): void
    {
        $file = CachedContentFile::find($this->cachedContentFileId);
        if (! $file) {
            // Deleted (or cancelled while Pending) before we got to it.
            return;
        }

        // retryUntil() for an attempt the Rust worker held back
        if (now()->getTimestamp() >= $this->giveUpAt) {
            $this->failed(new RuntimeException('Gave up after a day of attempts.'));

            return;
        }

        if (! app(CachedContentDispatchService::class)->isEnabled()) {
            $this->markFailed($file, 'Caching is disabled.');

            return;
        }

        $item = $file->cacheable;
        if (! $item instanceof Channel && ! $item instanceof Episode) {
            $this->markFailed($file, 'The source channel or episode no longer exists.');

            return;
        }

        $playlist = $file->playlist;
        if (! $playlist instanceof Playlist) {
            $this->markFailed($file, 'The source playlist no longer exists.');

            return;
        }

        $lock = Cache::lock(self::lockKey($file->playlist_id), $this->timeout + 300);
        if (! $lock->get()) {
            $this->waitForFreeSlot();

            return;
        }

        $handedOff = false;
        try {
            $handedOff = $this->handOff($file, $item, $playlist, $lock->owner());
        } finally {
            if (! $handedOff) {
                $lock->release();
            }
        }
    }

    /**
     * Claim the row and hand its transfer to the Rust worker. False when the job stopped
     * short of that (busy playlist, someone else's row, cancelled, bad URL).
     */
    private function handOff(CachedContentFile $file, Channel|Episode $item, Playlist $playlist, string $lockOwner): bool
    {
        if ($this->playlistAtCapacity($playlist)) {
            $this->waitForFreeSlot();

            return false;
        }

        $file = $this->claim($file);
        if ($file === null) {
            return false;
        }

        if (Cache::has(CachedContentFile::cancellationCacheKey($file->id))) {
            $this->markCancelled($file, 'Cancelled before download started.');

            return false;
        }

        $url = $item->cacheSourceUrl();
        if ($url === '') {
            $this->markFailed($file, 'Source URL is empty.');

            return false;
        }

        try {
            PrivateNetworkGuard::assertUrlSafe($url);
        } catch (InvalidArgumentException $e) {
            $this->markFailed($file, 'Source URL rejected (private network guard): '.$e->getMessage());

            return false;
        }

        app(RustWorker::class)->downloadCachedContent([
            'file_id' => $file->id,
            'url' => $url,
            'user_agent' => $playlist->user_agent ?: self::DEFAULT_USER_AGENT,
            'timeout' => $this->timeout,
            'max_redirects' => self::MAX_REDIRECTS,
            'disk_root' => rtrim(Storage::disk(CachedContentFile::DISK)->path(''), '/'),
            'relative_path' => $file->storagePathFor($this->resolveExtension($url, $item)),
        ], [
            'file_id' => $file->id,
            'lock_key' => self::lockKey($file->playlist_id),
            'lock_owner' => $lockOwner,
            'exceptions' => $this->exceptions,
            'give_up_at' => $this->giveUpAt,
        ]);

        return true;
    }

    /**
     * After a failed attempt the queue would have retried (the worker hit an HTTP or
     * unexpected error): queue the next attempt after the backoff, or give up once
     * $maxExceptions failures are reached or the day is over.
     */
    public static function afterFailedAttempt(int $cachedContentFileId, int $exceptions, ?int $giveUpAt, string $message): void
    {
        $job = new self($cachedContentFileId, $exceptions + 1, $giveUpAt);
        if ($job->exceptions >= $job->maxExceptions || now()->getTimestamp() >= $job->giveUpAt) {
            $job->failed(new RuntimeException($message));

            return;
        }

        self::queueAttempt($job, self::BACKOFF_SECONDS[$job->exceptions - 1]);
    }

    /**
     * Try again once the playlist's other download or live viewers leave a slot free.
     */
    private function waitForFreeSlot(): void
    {
        self::queueAttempt($this, self::BUSY_RELEASE_SECONDS);
    }

    /**
     * Queue $job's attempt after $delaySeconds. The Rust worker holds it for the delay, then
     * hands it back (PanelJobRequested's `download_cached_content_file`).
     */
    private static function queueAttempt(self $job, int $delaySeconds): void
    {
        app(RustWorker::class)->requestEditorJob('download_cached_content_file', [
            'cached_content_file_id' => $job->cachedContentFileId,
            'exceptions' => $job->exceptions,
            'give_up_at' => $job->giveUpAt,
        ], $delaySeconds);
    }

    /**
     * Called by the queue when the job times out or exhausts its attempts.
     */
    public function failed(?Throwable $exception): void
    {
        $file = CachedContentFile::find($this->cachedContentFileId);
        if (! $file || $file->status === CachedContentFileStatus::Completed) {
            return;
        }

        $file->deleteStoredFile();
        Storage::disk(CachedContentFile::DISK)->delete($file->storagePathFor($this->resolveExtensionFromFile($file)).'.part');

        if ($file->status !== CachedContentFileStatus::Failed) {
            $this->markFailed($file, $exception?->getMessage() ?: 'Download job failed.');
        }
    }

    /**
     * Whether the playlist's connection limit is already used up by live
     * streams. Unlimited playlists (available_streams = 0) never are.
     */
    private function playlistAtCapacity(Playlist $playlist): bool
    {
        $limit = (int) ($playlist->available_streams ?? 0);
        if ($limit <= 0) {
            return false;
        }

        return M3uProxyService::getPlaylistActiveStreamsCount($playlist) >= $limit;
    }

    /**
     * Atomically move the row to Downloading. Pending and Failed rows can be
     * claimed; so can a Downloading row whose worker went quiet for
     * STALE_DOWNLOAD_SECONDS. Returns null if someone else owns it.
     */
    private function claim(CachedContentFile $file): ?CachedContentFile
    {
        $staleBefore = now()->subSeconds(self::STALE_DOWNLOAD_SECONDS);

        $claimed = DB::table('cached_content_files')
            ->where('id', $file->id)
            // Arr-tracked rows are still the arr's to deliver.
            ->where('source', '!=', 'arr')
            ->where(function ($q) use ($staleBefore): void {
                $q->whereIn('status', [CachedContentFileStatus::Pending->value, CachedContentFileStatus::Failed->value])
                    ->orWhere(function ($stale) use ($staleBefore): void {
                        $stale->where('status', CachedContentFileStatus::Downloading->value)
                            ->where('updated_at', '<', $staleBefore);
                    });
            })
            ->update([
                'status' => CachedContentFileStatus::Downloading->value,
                'bytes_downloaded' => 0,
                'bytes_per_second' => null,
                'updated_at' => now(),
            ]);

        if ($claimed === 0) {
            Log::info("DownloadCachedContentFile: row {$file->id} is already Downloading/Completed or was deleted.");

            return null;
        }

        return $file->fresh();
    }

    /**
     * Move the row to Failed and record why.
     */
    public function markFailed(CachedContentFile $file, string $reason): void
    {
        try {
            $file->forceFill([
                'status' => CachedContentFileStatus::Failed,
                'failure_count' => ($file->failure_count ?? 0) + 1,
                'last_failed_at' => now(),
                'last_error_message' => mb_substr($reason, 0, 8000),
            ])->save();
            Log::warning("DownloadCachedContentFile failed for row {$file->id}: {$reason}");
        } catch (Throwable $e) {
            Log::error("DownloadCachedContentFile: markFailed itself failed for {$file->id}: {$e->getMessage()}");
        }
    }

    /**
     * Clear the cancellation flag and, if the row still exists, mark it
     * Failed ("Cancelled") without counting it as a failure.
     */
    private function markCancelled(CachedContentFile $file, string $reason): void
    {
        Cache::forget(CachedContentFile::cancellationCacheKey($file->id));

        CachedContentFile::whereKey($file->id)->update([
            'status' => CachedContentFileStatus::Failed->value,
            'last_failed_at' => now(),
            'last_error_message' => mb_substr($reason, 0, 8000),
        ]);
    }

    /**
     * Pick the file extension: the URL's, then the item's container
     * extension, then mp4.
     */
    private function resolveExtension(string $url, Channel|Episode $item): string
    {
        $fromUrl = strtolower(pathinfo((string) parse_url($url, PHP_URL_PATH), PATHINFO_EXTENSION));
        if (in_array($fromUrl, self::ALLOWED_EXTENSIONS, true)) {
            return $fromUrl;
        }

        $container = strtolower((string) $item->container_extension);

        return in_array($container, self::ALLOWED_EXTENSIONS, true) ? $container : 'mp4';
    }

    /**
     * Best-effort extension for cleaning up a partial file in failed().
     */
    private function resolveExtensionFromFile(CachedContentFile $file): string
    {
        $item = $file->cacheable;

        return $item instanceof Channel || $item instanceof Episode
            ? $this->resolveExtension($item->cacheSourceUrl(), $item)
            : 'mp4';
    }
}
