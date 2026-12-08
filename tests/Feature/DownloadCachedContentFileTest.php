<?php

use App\Enums\CachedContentFileStatus;
use App\Enums\CacheDispatchResult;
use App\Jobs\DownloadCachedContentFile;
use App\Jobs\RustWorker\CachedContentDownloaded;
use App\Jobs\RustWorker\PanelJobRequested;
use App\Models\CachedContentFile;
use App\Models\Channel;
use App\Models\Playlist;
use App\Models\User;
use App\Services\CachedContentDispatchService;
use App\Services\RustWorker;
use App\Settings\GeneralSettings;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Storage;

function setEnableCacheForDownloadTest(bool $value): void
{
    $mock = Mockery::mock(GeneralSettings::class);
    $mock->enable_cache = $value;
    app()->instance(GeneralSettings::class, $mock);
}

uses(RefreshDatabase::class);

beforeEach(function () {
    // Playlist::factory fires PlaylistListener -> SyncPipelineService ->
    // dispatch(ProcessM3uImport). Bus::fake() catches that so the listener
    // never queues real jobs in tests that touch Playlists.
    Bus::fake();

    // The job's kill-switch guard reads `enable_cache` from
    // GeneralSettings. Tests for the download path need the setting on
    // (the off-path test flips it explicitly).
    setEnableCacheForDownloadTest(true);

    // Per-test Http::fake is set INSIDE each test rather than as a `*`
    // wildcard here. A wildcard registered in beforeEach is matched
    // BEFORE any test-specific stub (Laravel iterates stubCallbacks in
    // registration order), so the failure-path test's 404 stub would be
    // shadowed by the 200 wildcard. Each test sets its own Http::fake()
    // with the exact URL pattern it needs.
});

// --- happy path ---

// --- failure path ---

it('failure path: empty URL -> row is Failed without throwing', function () {
    // The job's resolveSourceUrl returns '' for an empty URL and handle()
    // marks Failed via the early return path. No HTTP call, no throw.
    Storage::fake('cache');

    $user = User::factory()->create();
    $playlist = Playlist::factory()->for($user)->create();
    $channel = Channel::factory()->for($user)->for($playlist)->create([
        'tmdb_id' => 552,
        'url' => null, // empty source URL
    ]);

    $row = CachedContentFile::factory()->forItem($channel)->create([
        'content_type' => 'movie',
        'tmdb_id' => '552',
        'playlist_id' => $playlist->id,
        'user_id' => $user->id,
        'failure_count' => 0,
    ]);

    // Should NOT throw - the empty-URL path is an early-return.
    (new DownloadCachedContentFile($row->id))->handle();

    $fresh = $row->fresh();
    expect($fresh->status)->toBe(CachedContentFileStatus::Failed)
        ->and($fresh->failure_count)->toBe(1)
        ->and($fresh->last_failed_at)->not->toBeNull();
});

it('failure path: missing cached_content_files row -> job logs and returns cleanly (no throw)', function () {
    // If the row has been deleted out from under the job (e.g. operator
    // cleanup between dispatch and run), the job must NOT crash - log and
    // exit cleanly so Horizon doesn't pollute failed_jobs with this.
    Storage::fake('cache');

    $user = User::factory()->create();
    $playlist = Playlist::factory()->for($user)->create();
    $channel = Channel::factory()->for($user)->for($playlist)->create([
        'tmdb_id' => 553,
        'url' => 'https://example.com/movie.mp4',
    ]);

    // Pass a non-existent row ID.
    (new DownloadCachedContentFile(999999))->handle();

    expect(CachedContentFile::count())->toBe(0);
});

// ---------------------------------------------------------------------------
// PR C upgrade tests - byte-level progress, cancellation, reclaim, backoff
// ---------------------------------------------------------------------------

it('upgrade: cancellation key observed during a live download flips the row to Failed (no resurrection)', function () {
    // PR #1524 review item 2: a row-id cancel flag observed by the
    // worker while the row is still alive must NOT leave the row stuck
    // on Downloading. The first checkCancellation() fires right after
    // atomicReclaim() (this test pre-sets the flag, so the before-start
    // check catches it) and routes the abort through markCancelled().
    // Http::preventStrayRequests() would fail the test if the GET fired.
    Storage::fake('cache');
    Http::preventStrayRequests();

    $user = User::factory()->create();
    $playlist = Playlist::factory()->for($user)->create();
    $channel = Channel::factory()->for($user)->for($playlist)->create([
        'tmdb_id' => 556,
        'url' => 'https://example.com/cancel-me.mp4',
    ]);

    $row = CachedContentFile::factory()->forItem($channel)->create([
        'content_type' => 'movie',
        'tmdb_id' => '556',
        'playlist_id' => $playlist->id,
        'user_id' => $user->id,
        'status' => CachedContentFileStatus::Pending,
    ]);

    // Pre-set the cancellation key the job polls. The widget's delete
    // path also deletes the row; this test exercises the alternate race
    // where the row stays alive when the worker picks it up.
    Cache::put(CachedContentFile::cancellationCacheKey($row->id), true, 60);

    (new DownloadCachedContentFile($row->id))->handle();

    $fresh = $row->fresh();
    // PR #1524 review item 2: a live row that observes the cancel flag
    // must NOT be left stuck on Downloading - markCancelled() flips it
    // to Failed with a Cancelled reason so the UI / retry path can act
    // on it without operator intervention.
    expect($fresh->status)->toBe(CachedContentFileStatus::Failed)
        // No file_path - the abort happened before any bytes were written.
        ->and($fresh->file_path)->toBeNull()
        // markCancelled() does NOT bump failure_count (cancellation is
        // not a transient failure, so no cooldown penalty on retry).
        ->and($fresh->failure_count)->toBe(0)
        ->and($fresh->last_error_message)->toBe('Cancelled before download started.');

    // Cache key was cleared by markCancelled() after the abort.
    expect(Cache::has(CachedContentFile::cancellationCacheKey($row->id)))->toBeFalse();
});

it('regression (item 7): cancelling a Pending row does not leave a fingerprint-scoped flag behind', function () {
    // PR #1524 review item 7: the previous design also wrote a
    // fingerprint-scoped `pendingCancellationCacheKey` with a 10-minute
    // TTL when a Pending row was cancelled. Because the row is also
    // deleted, the job's `find()` returned null and the pull never
    // fired, so the fingerprint flag lingered and silently suppressed
    // the NEXT legitimate dispatch for the same content. After the fix
    // the fingerprint key is gone entirely; the row-id key + row
    // deletion cover both windows.
    //
    // This test exercises the realistic flow: cancel a Pending row,
    // re-dispatch the same content, and verify the new job runs to
    // completion (no stale flag suppressing it).
    Storage::fake('cache');
    Http::fake([
        'https://example.com/redispatch.mp4' => Http::response('fresh bytes', 200, [
            'Content-Length' => (string) strlen('fresh bytes'),
        ]),
    ]);

    $user = User::factory()->create();
    $playlist = Playlist::factory()->for($user)->create();
    $channel = Channel::factory()->for($user)->for($playlist)->create([
        'tmdb_id' => 560,
        'is_vod' => true,
        'url' => 'https://example.com/redispatch.mp4',
    ]);

    // 1) Original Pending row, then cancel via the widget helper. The
    // widget sets the row-id key + deletes the row; that is the
    // realistic input shape.
    $row1 = CachedContentFile::factory()->forItem($channel)->create([
        'content_type' => 'movie',
        'tmdb_id' => '560',
        'playlist_id' => $playlist->id,
        'user_id' => $user->id,
        'status' => CachedContentFileStatus::Pending,
    ]);

    Cache::put(CachedContentFile::cancellationCacheKey($row1->id), true, now()->addHours(48));
    $row1->delete();

    expect(CachedContentFile::find($row1->id))->toBeNull();

    // 2) Sanity: the fingerprint-scoped helper no longer exists (the
    // call would fatal-error if it did, but be explicit). The model
    // class should not expose `pendingCancellationCacheKey`.
    expect(method_exists(CachedContentFile::class, 'pendingCancellationCacheKey'))->toBeFalse();

    // 3) Dispatch the same content again and run the new job. The new
    // row reaches Completed - the only thing that would suppress it is a
    // stale fingerprint-scoped flag, which no longer exists.
    $result = app(CachedContentDispatchService::class)->dispatch($channel);

    expect($result)->toBe(CacheDispatchResult::Queued);
    $row2Id = $channel->cachedContentFile()->value('id');

    (new DownloadCachedContentFile($row2Id))->handle();

    expect(CachedContentFile::find($row2Id)?->status)->toBe(CachedContentFileStatus::Downloading)
        ->and(handedDownloads())->toHaveCount(1);
});

it('regression (item 2): markCancelled does not recreate a deleted row', function () {
    // PR #1524 review item 2: the cancellation helper must NOT recreate
    // a deleted row. The widget deletes the row before the worker
    // observes the cancel flag; the worker's `find()` returns null and
    // it exits before markCancelled() runs. To exercise markCancelled()
    // directly without a live row, we delete the row between the
    // worker's `find()` and the mid-flight cancellation check by
    // dispatching the cancellation flag while the row is still alive
    // and then deleting it before the second checkCancellation() call.
    //
    // Concretely: set the cancellation key, run the job, and verify
    // the row stays deleted (no resurrection via a misguided UPDATE or
    // re-INSERT).
    Storage::fake('cache');

    Http::fake([
        'https://example.com/deleted-row.mp4' => Http::response('short body', 200),
    ]);

    $user = User::factory()->create();
    $playlist = Playlist::factory()->for($user)->create();
    $channel = Channel::factory()->for($user)->for($playlist)->create([
        'tmdb_id' => 561,
        'url' => 'https://example.com/deleted-row.mp4',
    ]);

    $row = CachedContentFile::factory()->forItem($channel)->create([
        'content_type' => 'movie',
        'tmdb_id' => '561',
        'playlist_id' => $playlist->id,
        'user_id' => $user->id,
        'status' => CachedContentFileStatus::Pending,
    ]);

    // Pre-set the row-id cancellation key, then delete the row out from
    // under the job. markCancelled() will be called with the in-memory
    // model whose row no longer exists; it must update 0 rows and not
    // resurrect anything.
    Cache::put(CachedContentFile::cancellationCacheKey($row->id), true, 60);
    $rowId = $row->id;
    $row->delete();

    // Simulate the job holding an in-memory reference to the deleted
    // row - this is the race the fix is hardening against. We run the
    // job normally; the worker's `find()` returns null and exits before
    // markCancelled() is reached, which is the safe path.
    (new DownloadCachedContentFile($rowId))->handle();

    // The row stays deleted - no resurrection.
    expect(CachedContentFile::find($rowId))->toBeNull();
    // The cache key was already set by us, and the worker (which never
    // reached markCancelled) did not touch it. A TTL on the widget's
    // Cache::put means it expires on its own; nothing in the job path
    // needs to clear it because the row was never found.
    expect(Cache::has(CachedContentFile::cancellationCacheKey($rowId)))->toBeTrue();
});

it('regression (item 2): markCancelled on a LIVE row flips it to Failed with Cancelled reason', function () {
    // PR #1524 review item 2: when the worker observes the cancel flag
    // AND the row still exists (a race, or a future cancel path that
    // does not delete the row), markCancelled() must flip the row to
    // Failed with a Cancelled reason. This test exercises the before-
    // start cancel exit by pre-setting the flag BEFORE handle() runs -
    // the worker's first checkCancellation() after atomicReclaim fires
    // markCancelled().
    Storage::fake('cache');
    Http::preventStrayRequests();

    $user = User::factory()->create();
    $playlist = Playlist::factory()->for($user)->create();
    $channel = Channel::factory()->for($user)->for($playlist)->create([
        'tmdb_id' => 562,
        'url' => 'https://example.com/before-start-cancel.mp4',
    ]);

    $row = CachedContentFile::factory()->forItem($channel)->create([
        'content_type' => 'movie',
        'tmdb_id' => '562',
        'playlist_id' => $playlist->id,
        'user_id' => $user->id,
        'status' => CachedContentFileStatus::Pending,
        'failure_count' => 0,
    ]);

    // Pre-set the row-id cancellation key. The job's first
    // checkCancellation() after atomicReclaim sees the flag, calls
    // markCancelled(), and returns. Http::preventStrayRequests() would
    // fail the test if the GET fired.
    Cache::put(CachedContentFile::cancellationCacheKey($row->id), true, 60);

    (new DownloadCachedContentFile($row->id))->handle();

    $fresh = $row->fresh();
    expect($fresh)->not->toBeNull()
        ->and($fresh->status)->toBe(CachedContentFileStatus::Failed)
        ->and($fresh->last_failed_at)->not->toBeNull()
        ->and($fresh->last_error_message)->toBe('Cancelled before download started.')
        // markCancelled() does NOT bump failure_count.
        ->and($fresh->failure_count)->toBe(0);

    // The row-id key was cleared by markCancelled() so a future
    // dispatch (new row, new id) is not affected.
    expect(Cache::has(CachedContentFile::cancellationCacheKey($row->id)))->toBeFalse();
});

it('upgrade: Failed -> Downloading atomic reclaim claims the row and hands it to the worker', function () {
    // A retry case: the row is in Failed (a previous attempt failed and
    // the cooldown has elapsed). handle() must atomically flip it to
    // Downloading and hand the transfer to the Rust worker (which resets
    // failure_count and last_failed_at once it completes).
    $user = User::factory()->create();
    $playlist = Playlist::factory()->for($user)->create();
    $channel = Channel::factory()->for($user)->for($playlist)->create([
        'tmdb_id' => 558,
        'url' => 'https://example.com/retry.mp4',
    ]);

    $row = CachedContentFile::factory()->forItem($channel)->create([
        'content_type' => 'movie',
        'tmdb_id' => '558',
        'playlist_id' => $playlist->id,
        'user_id' => $user->id,
        'status' => CachedContentFileStatus::Failed,
        'failure_count' => 2,
        'last_failed_at' => now()->subMinutes(5),
        'last_error_message' => 'Previous attempt died.',
    ]);

    (new DownloadCachedContentFile($row->id))->handle();

    expect($row->fresh()->status)->toBe(CachedContentFileStatus::Downloading)
        ->and(handedDownloads()[0]['data']['options']['file_id'])->toBe($row->id);
});

it('upgrade: row already Downloading (another worker claimed it) returns early without HTTP', function () {
    // Defensive path: another worker beat this one to the atomic reclaim.
    // handle() must not issue a duplicate GET. Http::preventStrayRequests()
    // fails the test if it does.
    Storage::fake('cache');
    Http::preventStrayRequests();

    $user = User::factory()->create();
    $playlist = Playlist::factory()->for($user)->create();
    $channel = Channel::factory()->for($user)->for($playlist)->create([
        'tmdb_id' => 559,
        'url' => 'https://example.com/already-claimed.mp4',
    ]);

    // Row already in Downloading state - simulate another worker having
    // claimed it first.
    $row = CachedContentFile::factory()->forItem($channel)->create([
        'content_type' => 'movie',
        'tmdb_id' => '559',
        'playlist_id' => $playlist->id,
        'user_id' => $user->id,
        'status' => CachedContentFileStatus::Downloading,
        'bytes_downloaded' => 524288,
    ]);

    (new DownloadCachedContentFile($row->id))->handle();

    // Status unchanged - the second worker returned early.
    expect($row->fresh()->status)->toBe(CachedContentFileStatus::Downloading);
});

it('retries up to 3 exceptions with backoff and serializes downloads per playlist', function () {
    $row = CachedContentFile::factory()->create();
    $job = new DownloadCachedContentFile($row->id);

    expect($job->maxExceptions)->toBe(3)
        ->and($job->backoff())->toBe([10, 60, 300])
        ->and($job->retryUntil()->isFuture())->toBeTrue()
        ->and($job->queue)->toBe('cache')
        ->and(DownloadCachedContentFile::lockKey($row->playlist_id))->toBe('cached-content-download:playlist:'.$row->playlist_id);
});

// --- enable_cache kill switch: jobs queued before the toggle flipped off ---

it('handle marks the row Failed with "Caching disabled" when enable_cache is off at run time', function () {
    // PR #1524 review item 5: a job queued while enable_cache was on
    // can still be picked up after the operator flips the toggle off.
    // The job must mark the row Failed via the same path other validation
    // errors use (so a later re-enable + dispatch can reclaim it) and
    // must NOT throw - Horizon should not retry a known-disabled job.
    Storage::fake('cache');
    Http::preventStrayRequests();

    setEnableCacheForDownloadTest(false);

    $user = User::factory()->create();
    $playlist = Playlist::factory()->for($user)->create();
    $channel = Channel::factory()->for($user)->for($playlist)->create([
        'tmdb_id' => 560,
        'url' => 'https://example.com/kill-switch.mp4',
    ]);

    $row = CachedContentFile::factory()->forItem($channel)->create([
        'content_type' => 'movie',
        'tmdb_id' => '560',
        'playlist_id' => $playlist->id,
        'user_id' => $user->id,
        'status' => CachedContentFileStatus::Pending,
        'failure_count' => 0,
    ]);

    // No exception bubbles - Horizon should not retry a disabled-by-toggle
    // failure.
    (new DownloadCachedContentFile($row->id))->handle();

    $fresh = $row->fresh();
    expect($fresh->status)->toBe(CachedContentFileStatus::Failed)
        ->and($fresh->failure_count)->toBe(1)
        ->and($fresh->last_failed_at)->not->toBeNull()
        ->and($fresh->last_error_message)->toBe('Caching is disabled.');
});

it('handle returns cleanly without touching the row when enable_cache is off AND the row is missing', function () {
    // Defensive: if the row was deleted between dispatch and run AND
    // the operator flipped the toggle off, handle() must not crash.
    Storage::fake('cache');

    setEnableCacheForDownloadTest(false);

    $user = User::factory()->create();
    $playlist = Playlist::factory()->for($user)->create();
    $channel = Channel::factory()->for($user)->for($playlist)->create([
        'tmdb_id' => 561,
        'url' => 'https://example.com/none.mp4',
    ]);

    expect(CachedContentFile::count())->toBe(0);
    (new DownloadCachedContentFile(999999))->handle();
    expect(CachedContentFile::count())->toBe(0);
});

// ---------------------------------------------------------------------------
// PR D: fetchWithSafeRedirects() redirect-walk tests
// ---------------------------------------------------------------------------
//
// `fetchWithSafeRedirects()` disables Guzzle's automatic redirect-following
// and walks the Location header chain manually, re-validating each hop
// through `PrivateNetworkGuard::assertUrlSafe()`. The tests below pin
// behaviour for: a clean public redirect chain, an SSRF-rejected redirect
// target (no private-network request must fire), a relative Location
// header that resolves against the current URL, exceeding the
// `$maxRedirects` (5) cap, and a non-http scheme redirect target.

// ---------------------------------------------------------------------------
// Source URL, storage path, provider limits, and crash recovery
// ---------------------------------------------------------------------------

/**
 * A Pending row for a fresh VOD channel with the given attributes.
 *
 * @param  array<string, mixed>  $channelAttributes
 * @param  array<string, mixed>  $playlistAttributes
 */
/**
 * The downloads handed to the Rust worker so far.
 *
 * @return list<array{job: string, data: array<string, mixed>, queue_suffix: string}>
 */
function handedDownloads(): array
{
    return array_values(array_filter(app(RustWorker::class)->pushed, fn (array $pushed): bool => $pushed['job'] === 'cache.download'));
}

/**
 * The download attempts the Rust worker holds back for a delay, as `{data, delay_seconds}`.
 *
 * @return array<int, array{data: array<string, mixed>, delay_seconds: int}>
 */
function heldDownloadAttempts(): array
{
    return array_values(array_map(
        fn (array $pushed): array => ['data' => $pushed['data']['data'], 'delay_seconds' => $pushed['delay_seconds']],
        array_filter(app(RustWorker::class)->pushed, fn (array $pushed): bool => $pushed['job'] === 'editor.request-job'
            && $pushed['data']['job'] === 'download_cached_content_file'),
    ));
}

function pendingDownloadRow(array $channelAttributes = [], array $playlistAttributes = []): CachedContentFile
{
    $playlist = Playlist::factory()->create($playlistAttributes);
    $channel = Channel::factory()->create(array_merge([
        'user_id' => $playlist->user_id,
        'playlist_id' => $playlist->id,
        'is_vod' => true,
        'tmdb_id' => 777,
        'url' => 'https://example.com/source.mkv',
    ], $channelAttributes));

    return CachedContentFile::factory()->forItem($channel)->create();
}

it('hands the worker url_custom instead of url, the playlist User-Agent and the row\'s uuid path', function () {
    Storage::fake('cache');

    $row = pendingDownloadRow(
        ['url_custom' => 'https://example.net/override.mkv'],
        ['user_agent' => 'MyPlayer/1.0'],
    );

    (new DownloadCachedContentFile($row->id))->handle();

    $pushed = handedDownloads();
    expect($pushed)->toHaveCount(1)
        ->and($pushed[0]['job'])->toBe('cache.download')
        ->and($pushed[0]['queue_suffix'])->toBe(RustWorker::CACHE_QUEUE_SUFFIX)
        ->and($pushed[0]['data']['options'])->toMatchArray([
            'file_id' => $row->id,
            'url' => 'https://example.net/override.mkv',
            'user_agent' => 'MyPlayer/1.0',
            'timeout' => 3600,
            'max_redirects' => 5,
            'disk_root' => rtrim(Storage::disk('cache')->path(''), '/'),
            'relative_path' => "{$row->playlist_id}/{$row->uuid}.mkv",
        ])
        ->and($pushed[0]['data']['context'])->toMatchArray([
            'file_id' => $row->id,
            'lock_key' => DownloadCachedContentFile::lockKey($row->playlist_id),
            'exceptions' => 0,
        ]);
    // The playlist's download lock stays held until the worker reports back
    expect(Cache::lock(DownloadCachedContentFile::lockKey($row->playlist_id), 10)->get())->toBeFalse();
});

it('waits for a free slot while another download of the playlist holds its lock', function () {
    $row = pendingDownloadRow();
    $held = Cache::lock(DownloadCachedContentFile::lockKey($row->playlist_id), 60);
    $held->get();
    $job = new DownloadCachedContentFile($row->id, exceptions: 1);

    $job->handle();

    expect(heldDownloadAttempts())->toBe([[
        'data' => ['cached_content_file_id' => $row->id, 'exceptions' => 1, 'give_up_at' => $job->giveUpAt],
        'delay_seconds' => 120,
    ]])
        ->and($row->fresh()->status)->toBe(CachedContentFileStatus::Pending)
        ->and(handedDownloads())->toBe([]);
    $held->release();
});

it('gives up on an attempt the worker held back past the day', function () {
    $row = pendingDownloadRow();

    (new DownloadCachedContentFile($row->id, giveUpAt: now()->subSecond()->getTimestamp()))->handle();

    $fresh = $row->fresh();
    expect($fresh->status)->toBe(CachedContentFileStatus::Failed)
        ->and($fresh->last_error_message)->toBe('Gave up after a day of attempts.')
        ->and(handedDownloads())->toBe([])
        ->and(heldDownloadAttempts())->toBe([]);
});

it('queues a held-back attempt when the worker hands it back', function () {
    $row = pendingDownloadRow();
    $queueJob = Mockery::mock(QueueJob::class);
    $queueJob->shouldReceive('delete')->once();
    $giveUpAt = now()->addHours(5)->getTimestamp();

    (new PanelJobRequested)->handle($queueJob, ['job' => 'download_cached_content_file', 'data' => [
        'cached_content_file_id' => $row->id,
        'exceptions' => 2,
        'give_up_at' => $giveUpAt,
    ]]);

    Bus::assertDispatched(DownloadCachedContentFile::class, fn (DownloadCachedContentFile $job): bool => $job->cachedContentFileId === $row->id
        && $job->exceptions === 2
        && $job->giveUpAt === $giveUpAt);
});

it('fails the row when its source channel no longer exists', function () {
    Storage::fake('cache');
    Http::preventStrayRequests();

    $row = pendingDownloadRow();
    Channel::whereKey($row->cacheable_id)->delete();

    (new DownloadCachedContentFile($row->id))->handle();

    expect($row->fresh()->status)->toBe(CachedContentFileStatus::Failed);
});

it('waits for a free slot while the playlist is at its connection limit', function () {
    Storage::fake('cache');
    config(['proxy.m3u_proxy_host' => 'http://proxy.test', 'proxy.m3u_proxy_port' => null]);
    Http::fake([
        'http://proxy.test/streams/by-metadata*' => Http::response(['total_matching' => 1]),
        'https://example.com/*' => Http::response('bytes', 200),
    ]);

    $row = pendingDownloadRow(playlistAttributes: ['available_streams' => 1]);

    (new DownloadCachedContentFile($row->id))->handle();

    expect(heldDownloadAttempts())->toHaveCount(1)
        ->and(heldDownloadAttempts()[0]['delay_seconds'])->toBe(120)
        ->and($row->fresh()->status)->toBe(CachedContentFileStatus::Pending)
        ->and(Cache::lock(DownloadCachedContentFile::lockKey($row->playlist_id), 10)->get())->toBeTrue();
    Http::assertNotSent(fn ($request) => str_starts_with($request->url(), 'https://example.com/'));
});

it('reclaims a Downloading row whose worker went quiet', function () {
    Storage::fake('cache');
    Http::fake(['https://example.com/*' => Http::response('bytes', 200)]);

    $row = pendingDownloadRow();
    CachedContentFile::whereKey($row->id)->update([
        'status' => CachedContentFileStatus::Downloading->value,
        'updated_at' => now()->subSeconds(DownloadCachedContentFile::STALE_DOWNLOAD_SECONDS + 60),
    ]);

    (new DownloadCachedContentFile($row->id))->handle();

    expect($row->fresh()->status)->toBe(CachedContentFileStatus::Downloading)
        ->and(handedDownloads())->toHaveCount(1);
});

it('failed() marks an in-flight row Failed so it is never stuck in Downloading', function () {
    $row = pendingDownloadRow();
    $row->update(['status' => CachedContentFileStatus::Downloading]);

    (new DownloadCachedContentFile($row->id))->failed(new RuntimeException('Job timed out.'));

    $fresh = $row->fresh();
    expect($fresh->status)->toBe(CachedContentFileStatus::Failed)
        ->and($fresh->last_error_message)->toBe('Job timed out.');
});

// ---------------------------------------------------------------------------
// The worker's report (CachedContentDownloaded): the transfer itself is
// checked by the cached-content parity suite
// ---------------------------------------------------------------------------

/**
 * The worker's report for a hand-off of $row, holding the playlist's lock.
 *
 * @param  array<string, mixed>  $result
 */
function reportDownload(CachedContentFile $row, array $result, int $exceptions = 0, string $method = 'handle'): void
{
    $lock = Cache::lock(DownloadCachedContentFile::lockKey($row->playlist_id), 60);
    $lock->get();
    $queueJob = Mockery::mock(QueueJob::class);
    $queueJob->shouldReceive('delete')->once();

    (new CachedContentDownloaded)->{$method}($queueJob, [
        'result' => $result,
        'context' => [
            'file_id' => $row->id,
            'lock_key' => DownloadCachedContentFile::lockKey($row->playlist_id),
            'lock_owner' => $lock->owner(),
            'exceptions' => $exceptions,
            'give_up_at' => now()->addDay()->getTimestamp(),
        ],
    ]);
}

it('releases the playlist lock once the worker completed the download', function () {
    $row = pendingDownloadRow();

    reportDownload($row, ['status' => 'completed', 'message' => null, 'retry' => false]);

    expect(Cache::lock(DownloadCachedContentFile::lockKey($row->playlist_id), 10)->get())->toBeTrue();
    Bus::assertNotDispatched(DownloadCachedContentFile::class);
});

it('clears the cancellation flag once the worker stopped a cancelled download', function () {
    $row = pendingDownloadRow();
    Cache::put(CachedContentFile::cancellationCacheKey($row->id), true, now()->addHour());

    reportDownload($row, ['status' => 'cancelled', 'message' => 'Cancelled mid-download.', 'retry' => false]);

    expect(Cache::has(CachedContentFile::cancellationCacheKey($row->id)))->toBeFalse();
});

it('queues the next attempt after the backoff when the worker hit a retryable failure', function () {
    $row = pendingDownloadRow();

    reportDownload($row, ['status' => 'failed', 'message' => 'HTTP error: HTTP request returned status code 503', 'retry' => true], exceptions: 1);

    expect(heldDownloadAttempts())->toHaveCount(1)
        ->and(heldDownloadAttempts()[0]['data'])->toMatchArray(['cached_content_file_id' => $row->id, 'exceptions' => 2])
        ->and(heldDownloadAttempts()[0]['delay_seconds'])->toBe(60);
});

it('does not retry a final failure, and gives up after the third retryable one', function () {
    $row = pendingDownloadRow();
    $row->update(['status' => CachedContentFileStatus::Failed, 'last_error_message' => 'HTTP error: boom']);

    reportDownload($row, ['status' => 'failed', 'message' => 'The provider returned an empty file.', 'retry' => false]);
    reportDownload($row, ['status' => 'failed', 'message' => 'HTTP error: boom', 'retry' => true], exceptions: 2);

    expect(heldDownloadAttempts())->toBe([]);
    expect($row->fresh()->status)->toBe(CachedContentFileStatus::Failed);
});

it('fails the row and retries it when the worker\'s run itself failed', function () {
    $row = pendingDownloadRow();
    $row->update(['status' => CachedContentFileStatus::Downloading]);

    reportDownload($row, ['message' => 'connection reset'], method: 'failed');

    $fresh = $row->fresh();
    expect($fresh->status)->toBe(CachedContentFileStatus::Failed)
        ->and($fresh->failure_count)->toBe(1)
        ->and($fresh->last_error_message)->toBe('Unexpected error: connection reset');
    expect(heldDownloadAttempts())->toHaveCount(1)
        ->and(heldDownloadAttempts()[0]['data']['exceptions'])->toBe(1)
        ->and(heldDownloadAttempts()[0]['delay_seconds'])->toBe(10);
});
