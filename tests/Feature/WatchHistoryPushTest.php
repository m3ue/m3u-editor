<?php

/**
 * Server-side Trakt / SIMKL scrobbling: progress saved for a Playlist Auth
 * viewer queues a delayed push in the Rust app (`watch-history.push-progress`)
 * to each account attached to that auth, unless the client says it scrobbles
 * to that provider itself. The pushes themselves are covered by the Rust
 * app's `watch_history` tests.
 */

use App\Models\Channel;
use App\Models\Playlist;
use App\Models\PlaylistAuth;
use App\Models\PlaylistViewer;
use App\Models\User;
use App\Models\ViewerWatchProgress;
use App\Models\WatchHistoryIntegration;
use App\Services\RustWorker;
use App\Settings\GeneralSettings;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Str;

uses(RefreshDatabase::class);

beforeEach(function () {
    Http::preventStrayRequests();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->create();
    $this->playlistAuth = PlaylistAuth::create([
        'name' => 'Living Room',
        'username' => 'whuser',
        'password' => 'whpass',
        'enabled' => true,
        'user_id' => $this->user->id,
    ]);
    $this->playlist->playlistAuths()->attach($this->playlistAuth);

    $this->viewer = PlaylistViewer::create([
        'ulid' => (string) Str::ulid(),
        'name' => 'Living Room',
        'is_admin' => false,
        'playlist_auth_id' => $this->playlistAuth->id,
        'viewerable_type' => $this->playlist->getMorphClass(),
        'viewerable_id' => $this->playlist->id,
    ]);

    $this->trakt = WatchHistoryIntegration::factory()->for($this->user)->create();
    $this->trakt->playlistAuths()->attach($this->playlistAuth);

    $this->movie = Channel::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'is_vod' => true,
        'title' => 'The Matrix',
        'year' => 1999,
        'tmdb_id' => 603,
        'imdb_id' => 'tt0133093',
    ]);
});

function watchHistoryUpdateProgress(array $body): void
{
    test()->postJson(route('xtream.api.player'), [
        'username' => 'whuser',
        'password' => 'whpass',
        'action' => 'update_progress',
        ...$body,
    ])->assertOk();
}

/**
 * The Rust pushes queued so far.
 *
 * @return list<array<string, mixed>>
 */
function watchHistoryPushes(): array
{
    return app(RustWorker::class)->pushedData('watch-history.push-progress');
}

it('queues a delayed push for each attached account when an auth viewer saves progress', function () {
    watchHistoryUpdateProgress([
        'viewer_id' => $this->viewer->ulid,
        'content_type' => 'vod',
        'stream_id' => (string) $this->movie->id,
        'position_seconds' => '600',
        'duration_seconds' => '3600',
    ]);
    $progress = ViewerWatchProgress::sole();

    expect(watchHistoryPushes())->toBe([['integration_id' => $this->trakt->id, 'progress_id' => $progress->id]])
        ->and(collect(app(RustWorker::class)->pushed)->firstWhere('job', 'watch-history.push-progress')['delay_seconds'])->toBe(60);

    // A later save while the push is queued doesn't queue another
    watchHistoryUpdateProgress([
        'viewer_id' => $this->viewer->ulid,
        'content_type' => 'vod',
        'stream_id' => (string) $this->movie->id,
        'position_seconds' => '660',
        'duration_seconds' => '3600',
    ]);
    expect(watchHistoryPushes())->toHaveCount(1);
});

it('skips a provider the client scrobbles to itself', function () {
    $simkl = WatchHistoryIntegration::factory()->simkl()->for($this->user)->create();
    $simkl->playlistAuths()->attach($this->playlistAuth);

    watchHistoryUpdateProgress([
        'viewer_id' => $this->viewer->ulid,
        'content_type' => 'vod',
        'stream_id' => (string) $this->movie->id,
        'position_seconds' => '600',
        'duration_seconds' => '3600',
        'client_scrobblers' => 'trakt',
    ]);

    expect(array_column(watchHistoryPushes(), 'integration_id'))->toBe([$simkl->id]);
});

it('does not queue pushes for live channels, unattached auths or paused accounts', function () {
    $live = Channel::factory()->create(['user_id' => $this->user->id, 'playlist_id' => $this->playlist->id, 'is_vod' => false]);

    watchHistoryUpdateProgress([
        'viewer_id' => $this->viewer->ulid,
        'content_type' => 'live',
        'stream_id' => (string) $live->id,
    ]);
    expect(watchHistoryPushes())->toBe([]);

    $this->trakt->update(['enabled' => false]);
    watchHistoryUpdateProgress([
        'viewer_id' => $this->viewer->ulid,
        'content_type' => 'vod',
        'stream_id' => (string) $this->movie->id,
        'position_seconds' => '600',
        'duration_seconds' => '3600',
    ]);
    expect(watchHistoryPushes())->toBe([]);
});

it('advertises the attached accounts to M3U TV in the m3u_editor payload', function () {
    $settings = app(GeneralSettings::class);
    $settings->app_output_enabled = true;
    $settings->save();

    $this->trakt->update(['account_name' => 'couchpotato']);
    WatchHistoryIntegration::factory()->simkl()->disconnected()->for($this->user)->create()
        ->playlistAuths()->attach($this->playlistAuth);

    $response = $this->getJson(route('xtream.api.player', ['username' => 'whuser', 'password' => 'whpass']));

    $response->assertOk()
        ->assertJsonPath('m3u_editor.watch_history', [
            ['provider' => 'trakt', 'account' => 'couchpotato'],
        ]);
});
