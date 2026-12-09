<?php

/**
 * Tests for DvrVodIntegrationService
 *
 * Covers:
 * - Movie recording (TMDB type=movie) → creates VOD Channel with is_vod=true
 * - TV recording (TMDB type=tv) → creates Series / Season / Episode
 * - TV recording with no TMDB but season set → treated as TV (series path)
 * - Recording with no metadata and no season → treated as movie
 * - Idempotency: calling integrate twice does NOT create duplicate Channel
 * - Idempotency: calling integrate twice does NOT create duplicate Episode
 * - Multiple episodes of same series share one Series + Season record
 * - DvrSetting missing → graceful skip (no exception)
 * - VOD channel has dvr_recording_id FK set correctly
 * - Episode has dvr_recording_id FK set correctly
 * - EnrichDvrMetadata dispatches IntegrateDvrRecordingToVod after enrichment
 */

use App\Events\DvrRecordingStatusEvent;
use App\Jobs\EnrichDvrMetadata;
use App\Jobs\IntegrateDvrRecordingToVod;
use App\Models\Channel;
use App\Models\DvrRecording;
use App\Models\DvrSetting;
use App\Models\Episode;
use App\Models\Playlist;
use App\Models\Season;
use App\Models\Series;
use App\Models\User;
use App\Services\DvrMetadataEnricherService;
use App\Services\DvrVodIntegrationService;
use Carbon\Carbon;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Event;
use Illuminate\Support\Facades\Queue;
use Illuminate\Support\Facades\URL;

uses(RefreshDatabase::class);

// ── Helpers ───────────────────────────────────────────────────────────────────

/**
 * Build a completed DvrRecording with a DvrSetting that belongs to a Playlist.
 *
 * @param  array<string, mixed>  $overrides
 */
/**
 * @param  array<string, mixed>  $overrides
 */
function makeCompletedRecording(array $overrides = [], ?DvrSetting $reuseSetting = null): DvrRecording
{
    if ($reuseSetting !== null) {
        $setting = $reuseSetting;
        $user = $setting->user;
    } else {
        $user = User::factory()->create();
        $playlist = Playlist::factory()->for($user)->create();
        $setting = DvrSetting::factory()->enabled()->for($user)->for($playlist)->create();
    }

    return DvrRecording::factory()
        ->completed()
        ->for($setting, 'dvrSetting')
        ->for($user)
        ->create($overrides);
}

beforeEach(function () {
    Queue::fake();

    $this->service = app(DvrVodIntegrationService::class);
});

// ── Movie path ────────────────────────────────────────────────────────────────

it('creates a VOD channel for a recording with TMDB movie metadata', function () {
    $recording = makeCompletedRecording([
        'title' => 'Inception',
        'season' => null,
        'episode' => null,
        'metadata' => [
            'tmdb' => [
                'id' => 27205,
                'type' => 'movie',
                'name' => 'Inception',
                'overview' => 'A thief who steals corporate secrets.',
                'poster_url' => 'https://image.tmdb.org/t/p/w500/poster.jpg',
                'backdrop_url' => 'https://image.tmdb.org/t/p/w500/backdrop.jpg',
                'release_date' => '2010-07-16',
            ],
        ],
    ]);

    $this->service->integrateRecording($recording);

    $channel = Channel::where('dvr_recording_id', $recording->id)->first();

    expect($channel)->not->toBeNull()
        ->and($channel->is_vod)->toBeTrue()
        ->and($channel->name)->toBe('Inception')
        ->and($channel->playlist_id)->toBe($recording->dvrSetting->playlist_id)
        ->and($channel->user_id)->toBe($recording->user_id)
        ->and($channel->container_extension)->toBe('ts')
        ->and($channel->tmdb_id)->toBe(27205)
        ->and($channel->source_id)->toBeNull();
});

it('sets the VOD channel URL to the authenticated dvr stream route', function () {
    $recording = makeCompletedRecording([
        'season' => null,
        'episode' => null,
        'metadata' => ['tmdb' => ['id' => 1, 'type' => 'movie', 'name' => 'Test Movie']],
    ]);

    $this->service->integrateRecording($recording);

    $channel = Channel::where('dvr_recording_id', $recording->id)->firstOrFail();
    $setting = $recording->dvrSetting;
    $expectedUrl = url(URL::signedRoute('dvr.recording.stream.signed', [
        'uuid' => $recording->uuid,
        'format' => $setting->dvr_output_format ?? 'ts',
    ], absolute: false));

    expect($channel->url)->toBe($expectedUrl);
});

it('does not duplicate a VOD channel when integrate is called twice', function () {
    $recording = makeCompletedRecording([
        'season' => null,
        'episode' => null,
        'metadata' => ['tmdb' => ['id' => 1, 'type' => 'movie', 'name' => 'Dupe Movie']],
    ]);

    $this->service->integrateRecording($recording);
    $this->service->integrateRecording($recording);

    expect(Channel::where('dvr_recording_id', $recording->id)->count())->toBe(1);
});

it('creates a VOD channel when there is no TMDB metadata and no season is set', function () {
    $recording = makeCompletedRecording([
        'title' => 'Unknown Show',
        'season' => null,
        'episode' => null,
        'metadata' => null,
        'description' => 'Recorded event description',
        'programme_start' => Carbon::parse('2025-06-15'),
    ]);

    $this->service->integrateRecording($recording);

    $channel = Channel::where('dvr_recording_id', $recording->id)->first();

    expect($channel)->not->toBeNull()
        ->and($channel->is_vod)->toBeTrue()
        ->and($channel->name)->toBe('Unknown Show (Jun 15, 2025)')
        ->and($channel->info)->toBeArray()
        ->and($channel->info['plot'])->toBe('Recorded event description')
        ->and($channel->info['tmdb_id'])->toBeNull();
});

it('uses tvmaze metadata when tmdb metadata is unavailable on movie integration', function () {
    $recording = makeCompletedRecording([
        'title' => 'Unknown Show',
        'season' => null,
        'episode' => null,
        'description' => null,
        'metadata' => [
            'tvmaze' => [
                'id' => 123,
                'name' => 'Unknown Show',
                'overview' => 'TVMaze plot',
                'poster_url' => 'https://tvmaze.test/poster.jpg',
                'premiered' => '2025-01-02',
            ],
        ],
    ]);

    $this->service->integrateRecording($recording);

    $channel = Channel::where('dvr_recording_id', $recording->id)->first();

    expect($channel)->not->toBeNull()
        ->and($channel->logo)->toBe('https://tvmaze.test/poster.jpg')
        ->and($channel->year)->toBe(2025)
        ->and($channel->info['plot'])->toBe('TVMaze plot')
        ->and($channel->info['movie_image'])->toBe('https://tvmaze.test/poster.jpg')
        ->and($channel->info['release_date'])->toBe('2025-01-02')
        ->and($channel->info['tmdb_id'])->toBeNull();
});

// ── TV / Series path ──────────────────────────────────────────────────────────

it('creates Series, Season, and Episode for a recording with TMDB tv metadata', function () {
    $recording = makeCompletedRecording([
        'title' => 'Breaking Bad',
        'season' => 1,
        'episode' => 1,
        'metadata' => [
            'tmdb' => [
                'id' => 1396,
                'type' => 'tv',
                'name' => 'Breaking Bad',
                'overview' => 'A chemistry teacher turns to crime.',
                'poster_url' => 'https://image.tmdb.org/t/p/w500/poster.jpg',
                'first_air_date' => '2008-01-20',
            ],
        ],
    ]);

    $this->service->integrateRecording($recording);

    $episode = Episode::where('dvr_recording_id', $recording->id)->first();

    expect($episode)->not->toBeNull()
        ->and($episode->season)->toBe(1)
        ->and($episode->episode_num)->toBe(1)
        ->and($episode->playlist_id)->toBe($recording->dvrSetting->playlist_id)
        ->and($episode->source_episode_id)->toBeNull();

    $season = Season::find($episode->season_id);
    expect($season)->not->toBeNull()
        ->and($season->season_number)->toBe(1);

    $series = Series::find($episode->series_id);
    expect($series)->not->toBeNull()
        ->and($series->name)->toBe('Breaking Bad')
        ->and($series->tmdb_id)->toBe(1396)
        ->and($series->source_series_id)->toBeNull();
});

it('sets the episode URL to the authenticated dvr stream route', function () {
    $recording = makeCompletedRecording([
        'season' => 1,
        'episode' => 2,
        'metadata' => ['tmdb' => ['id' => 1396, 'type' => 'tv', 'name' => 'Breaking Bad']],
    ]);

    $this->service->integrateRecording($recording);

    $episode = Episode::where('dvr_recording_id', $recording->id)->firstOrFail();
    $setting = $recording->dvrSetting;
    $expectedUrl = url(URL::signedRoute('dvr.recording.stream.signed', [
        'uuid' => $recording->uuid,
        'format' => $setting->dvr_output_format ?? 'ts',
    ], absolute: false));

    expect($episode->url)->toBe($expectedUrl);
});

it('does not duplicate an episode when integrate is called twice', function () {
    $recording = makeCompletedRecording([
        'season' => 1,
        'episode' => 1,
        'metadata' => ['tmdb' => ['id' => 1, 'type' => 'tv', 'name' => 'Dupe Show']],
    ]);

    $this->service->integrateRecording($recording);
    $this->service->integrateRecording($recording);

    expect(Episode::where('dvr_recording_id', $recording->id)->count())->toBe(1);
});

it('takes the series path when season is set but TMDB metadata is absent', function () {
    $recording = makeCompletedRecording([
        'title' => 'No Metadata Show',
        'season' => 2,
        'episode' => 3,
        'metadata' => null,
    ]);

    $this->service->integrateRecording($recording);

    expect(Episode::where('dvr_recording_id', $recording->id)->exists())->toBeTrue();
    expect(Channel::where('dvr_recording_id', $recording->id)->exists())->toBeFalse();
});

it('appends recording date to episode title when no season/episode numbers and no metadata', function () {
    $recording = makeCompletedRecording([
        'title' => 'CNN News',
        'subtitle' => null,
        'season' => 1,
        'episode' => null,
        'metadata' => null,
        'programme_start' => Carbon::parse('2026-04-21'),
    ]);

    $this->service->integrateRecording($recording);

    $episode = Episode::where('dvr_recording_id', $recording->id)->firstOrFail();

    expect($episode->title)->toBe('CNN News (Apr 21, 2026)');
});

it('uses tvmaze metadata as fallback for series name and cover when tmdb is absent', function () {
    $recording = makeCompletedRecording([
        'title' => 'Some TV Show',
        'season' => 1,
        'episode' => 1,
        'metadata' => [
            'tvmaze' => [
                'id' => 456,
                'name' => 'Some TV Show',
                'overview' => 'TVMaze plot for series',
                'poster_url' => 'https://tvmaze.test/show-poster.jpg',
                'premiered' => '2022-03-10',
            ],
        ],
    ]);

    $this->service->integrateRecording($recording);

    $series = Series::whereNull('source_series_id')
        ->where('name', 'Some TV Show')
        ->first();

    expect($series)->not->toBeNull()
        ->and($series->cover)->toBe('https://tvmaze.test/show-poster.jpg')
        ->and($series->plot)->toBe('TVMaze plot for series')
        ->and($series->release_date)->toBe('2022-03-10')
        ->and($series->tmdb_id)->toBeNull();
});

it('reuses the same Series and Season for two episodes of the same show', function () {
    $user = User::factory()->create();
    $playlist = Playlist::factory()->for($user)->create();
    $setting = DvrSetting::factory()->enabled()->for($user)->for($playlist)->create();

    $ep1 = DvrRecording::factory()->completed()->for($setting, 'dvrSetting')->for($user)->create([
        'title' => 'Shared Show',
        'season' => 1,
        'episode' => 1,
        'metadata' => ['tmdb' => ['id' => 999, 'type' => 'tv', 'name' => 'Shared Show']],
    ]);

    $ep2 = DvrRecording::factory()->completed()->for($setting, 'dvrSetting')->for($user)->create([
        'title' => 'Shared Show',
        'season' => 1,
        'episode' => 2,
        'metadata' => ['tmdb' => ['id' => 999, 'type' => 'tv', 'name' => 'Shared Show']],
    ]);

    $this->service->integrateRecording($ep1);
    $this->service->integrateRecording($ep2);

    expect(Series::where('name', 'Shared Show')->where('playlist_id', $playlist->id)->count())->toBe(1);
    expect(Season::where('season_number', 1)->count())->toBe(1);
    expect(Episode::whereIn('dvr_recording_id', [$ep1->id, $ep2->id])->count())->toBe(2);
});

it('sets episode_count to 1 on the season after a single TV recording is integrated', function () {
    $recording = makeCompletedRecording([
        'season' => 1,
        'episode' => 1,
        'metadata' => ['tmdb' => ['id' => 1, 'type' => 'tv', 'name' => 'Count Show']],
    ]);

    $this->service->integrateRecording($recording);

    $episode = Episode::where('dvr_recording_id', $recording->id)->firstOrFail();
    $season = Season::find($episode->season_id);

    expect($season->episode_count)->toBe(1);
});

it('increments episode_count when a second recording is added to the same season', function () {
    $user = User::factory()->create();
    $playlist = Playlist::factory()->for($user)->create();
    $setting = DvrSetting::factory()->enabled()->for($user)->for($playlist)->create();

    $ep1 = DvrRecording::factory()->completed()->for($setting, 'dvrSetting')->for($user)->create([
        'title' => 'Count Show',
        'season' => 1,
        'episode' => 1,
        'metadata' => ['tmdb' => ['id' => 1, 'type' => 'tv', 'name' => 'Count Show']],
    ]);
    $ep2 = DvrRecording::factory()->completed()->for($setting, 'dvrSetting')->for($user)->create([
        'title' => 'Count Show',
        'season' => 1,
        'episode' => 2,
        'metadata' => ['tmdb' => ['id' => 1, 'type' => 'tv', 'name' => 'Count Show']],
    ]);

    $this->service->integrateRecording($ep1);
    $this->service->integrateRecording($ep2);

    $season = Season::where('season_number', 1)->first();

    expect($season->episode_count)->toBe(2);
});

it('keeps episode_count at 1 when the same recording is integrated twice (idempotency)', function () {
    $recording = makeCompletedRecording([
        'season' => 2,
        'episode' => 1,
        'metadata' => ['tmdb' => ['id' => 1, 'type' => 'tv', 'name' => 'Idempotent Show']],
    ]);

    $this->service->integrateRecording($recording);
    $this->service->integrateRecording($recording);

    $episode = Episode::where('dvr_recording_id', $recording->id)->firstOrFail();
    $season = Season::find($episode->season_id);

    expect($season->episode_count)->toBe(1);
});

// ── Edge cases ────────────────────────────────────────────────────────────────

it('skips gracefully when DvrSetting is missing', function () {
    $recording = makeCompletedRecording();

    // Simulate the DvrSetting having been deleted (cascade would delete the
    // recording too, but we test the guard by unsetting the loaded relation).
    $recording->setRelation('dvrSetting', null);

    expect(fn () => $this->service->integrateRecording($recording))->not->toThrow(Exception::class);

    expect(Channel::where('dvr_recording_id', $recording->id)->exists())->toBeFalse();
    expect(Episode::where('dvr_recording_id', $recording->id)->exists())->toBeFalse();
});

// ── Job wiring ────────────────────────────────────────────────────────────────

it('EnrichDvrMetadata dispatches IntegrateDvrRecordingToVod after enrichment', function () {
    $recording = makeCompletedRecording(['metadata' => null]);

    $enricher = Mockery::mock(DvrMetadataEnricherService::class);
    $enricher->shouldReceive('enrich')->once()->with(Mockery::on(fn ($r) => $r->id === $recording->id));

    (new EnrichDvrMetadata($recording->id))->handle($enricher);

    Queue::assertPushed(IntegrateDvrRecordingToVod::class, fn ($job) => $job->recordingId === $recording->id);
});

// ── Issue #1403: re-broadcast status when VOD integration actually finishes ───
//
// Post-processing (the Rust app's) flips status -> Completed (which
// auto-broadcasts via DvrRecording's updated hook) and only then dispatches
// IntegrateDvrRecordingToVod onto the dvr-post queue. Without a second
// broadcast at the end of the job, clients refresh on the first (premature)
// push and never receive a refresh signal that lands after the Series /
// Episode / Channel rows actually exist.
//
// These tests pin the behavior of the fix (single broadcast at end of
// successful handle(), no broadcast on genuine throw, no-spurious-broadcast
// on the skip path).

it('re-broadcasts status exactly once at the end of a successful handle() — issue #1403', function () {
    $recording = makeCompletedRecording([
        'title' => 'Inception',
        'season' => null,
        'episode' => null,
        'metadata' => [
            'tmdb' => [
                'id' => 27205,
                'type' => 'movie',
                'name' => 'Inception',
                'overview' => 'A thief who steals corporate secrets.',
                'poster_url' => 'https://image.tmdb.org/t/p/w500/poster.jpg',
                'release_date' => '2010-07-16',
            ],
        ],
    ]);

    // Event::fake() is installed AFTER the recording was created above, so
    // the factory-driven created-hook broadcast at create-time is not in
    // scope — we are only asserting broadcasts that fire from inside
    // handle().
    Event::fake([DvrRecordingStatusEvent::class]);

    (new IntegrateDvrRecordingToVod($recording->id))->handle($this->service);

    Event::assertDispatchedTimes(DvrRecordingStatusEvent::class, 1);
    Event::assertDispatched(
        DvrRecordingStatusEvent::class,
        fn (DvrRecordingStatusEvent $event) => $event->uuid === $recording->uuid
            && $event->status === 'completed'
            && $event->title === 'Inception'
    );

    // Sanity: the integration itself still ran — Channel row exists.
    expect(Channel::where('dvr_recording_id', $recording->id)->exists())->toBeTrue();
});

it('does not re-broadcast when integrateRecording() throws — retry semantics preserved — issue #1403', function () {
    $recording = makeCompletedRecording([
        'title' => 'Failing Movie',
        'season' => null,
        'episode' => null,
        'metadata' => [
            'tmdb' => ['id' => 999, 'type' => 'movie', 'name' => 'Failing Movie'],
        ],
    ]);

    // Stub the integration service to throw — matches the real behaviour of
    // DvrVodIntegrationService::integrateRecording()'s catch block, which
    // rethrows.
    $failingService = Mockery::mock(DvrVodIntegrationService::class);
    $failingService->shouldReceive('integrateRecording')
        ->once()
        ->andThrow(new Exception('integration failed'));

    Event::fake([DvrRecordingStatusEvent::class]);

    expect(fn () => (new IntegrateDvrRecordingToVod($recording->id))->handle($failingService))
        ->toThrow(Exception::class, 'integration failed');

    // Critical: no second broadcast fires when integration genuinely fails.
    // The job's `tries = 3` retry path is the only path that should retry —
    // a spurious broadcast here would falsely tell clients the library row
    // exists when it doesn't.
    Event::assertNotDispatched(DvrRecordingStatusEvent::class);
});

it('completes handle() without error on the no-resolvable-playlist skip path — issue #1403', function () {
    // Orphaned-recording scenario (same shape as the
    // "skips gracefully when setting has no playlist_id and channel has no
    //  playlist_id" test above, but exercised at the JOB level).  This is
    // the only DB-constructible skip path now that user_id and
    // dvr_setting_id are NOT NULL — they would also early-return from
    // integrateRecording(), but cannot be reproduced in tests.
    $user = User::factory()->create();
    $setting = DvrSetting::factory()->enabled()->for($user)->create([
        'playlist_id' => null,
        'merged_playlist_id' => null,
        'custom_playlist_id' => null,
    ]);
    $channel = Channel::factory()->for($user)->create(['playlist_id' => null]);

    $recording = DvrRecording::factory()
        ->completed()
        ->for($setting, 'dvrSetting')
        ->for($user)
        ->for($channel, 'channel')
        ->create([
            'title' => 'Orphan Recording',
            'season' => 1,
            'episode' => 1,
            'metadata' => null,
        ]);

    Event::fake([DvrRecordingStatusEvent::class]);

    // Critical assertion: handle() reaches its end without throwing even
    // when integrateRecording() early-returns.  The fix's
    // broadcastStatus() call must NOT be guarded on "did integration
    // actually do something?", per the issue.
    expect(fn () => (new IntegrateDvrRecordingToVod($recording->id))->handle($this->service))
        ->not->toThrow(Exception::class);

    // For an orphaned recording (no resolvable playlist), the recording's
    // owner() is null and broadcastStatus() silently no-ops — no event is
    // dispatched, because there is no Reverb channel for a player to
    // subscribe to. The fix preserves this safety: the broadcast call is
    // reached (no exception interrupts it), and the no-op result is the
    // correct safety outcome.
    Event::assertNotDispatched(DvrRecordingStatusEvent::class);

    // Confirm we did reach the broadcastStatus() call (not just that
    // handle() bailed out earlier) by verifying the post_processing_step
    // label was cleared. handle() clears it on the success and skip paths
    // both; only an uncaught throw would leave it set.
    $recording->refresh();
    expect($recording->post_processing_step)->toBeNull();
});
