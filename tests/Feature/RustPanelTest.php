<?php

/**
 * The panel API (App\Services\RustPanel, routes/panel.php): the PHP actions, the signed
 * routes that serve them, and the client's handling of the Rust app's answers.
 */

use App\Enums\PlaylistSourceType;
use App\Enums\Status;
use App\Enums\SyncRunStatus;
use App\Jobs\DuplicatePlaylist;
use App\Jobs\ProcessM3uImport;
use App\Jobs\ProcessM3uImportSeries;
use App\Jobs\ProcessVodChannels;
use App\Jobs\SyncMediaServer;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use App\Panel\Playlists\DuplicatePlaylists;
use App\Panel\Playlists\ProcessPlaylists;
use App\Panel\Playlists\ProcessPlaylistSeries;
use App\Panel\Playlists\ProcessPlaylistVod;
use App\Panel\Playlists\ResetPlaylistProcessing;
use App\Panel\Playlists\ResetPlaylists;
use App\Services\RustPanel;
use App\Services\RustWorker;
use Illuminate\Auth\Access\AuthorizationException;
use Illuminate\Http\Client\Request as ClientRequest;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Illuminate\Validation\ValidationException;
use Symfony\Component\HttpKernel\Exception\HttpException;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();
    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->createQuietly([
        'status' => Status::Processing,
        'processing' => ['live_processing' => true, 'vod_processing' => true, 'series_processing' => false],
        'progress' => 40,
        'channels' => 12,
        'errors' => 'boom',
    ]);
    $this->run = SyncRun::factory()->create(['playlist_id' => $this->playlist->id, 'status' => SyncRunStatus::Running->value]);
});

function panelRequestHeaders(int $userId, string $path, string $body, ?int $timestamp = null): array
{
    $timestamp = (string) ($timestamp ?? time());

    return [
        'X-Panel-User' => (string) $userId,
        'X-Panel-Timestamp' => $timestamp,
        'X-Panel-Signature' => RustPanel::signature($timestamp, $userId, 'POST', $path, $body),
        'Accept' => 'application/json',
        'Content-Type' => 'application/json',
    ];
}

it('resets a playlist and cancels its running sync in-process when the worker is off', function () {
    $result = app(RustPanel::class)->run(ResetPlaylists::class, ['ids' => [$this->playlist->id]], $this->user);

    expect($result)->toBe(['reset' => [$this->playlist->id]]);
    $playlist = $this->playlist->fresh();
    expect($playlist->status)->toBe(Status::Pending)
        ->and($playlist->processing)->toBe(['live_processing' => false, 'vod_processing' => false, 'series_processing' => false])
        ->and($playlist->channels)->toBe(0)
        ->and($playlist->errors)->toBeNull()
        ->and($this->run->fresh()->status)->toBe(SyncRunStatus::Cancelled->value);
});

it('clears only the processing flags', function () {
    app(RustPanel::class)->run(ResetPlaylistProcessing::class, ['ids' => [$this->playlist->id]], $this->user);

    $playlist = $this->playlist->fresh();
    expect($playlist->status)->toBe(Status::Processing)
        ->and($playlist->channels)->toBe(12)
        ->and($playlist->processing)->toBe(['live_processing' => false, 'vod_processing' => false, 'series_processing' => false]);
});

it('refuses another user\'s playlist, a missing one and bad input before writing anything', function () {
    $other = User::factory()->create();
    expect(fn () => app(RustPanel::class)->run(ResetPlaylists::class, ['ids' => [$this->playlist->id]], $other))
        ->toThrow(AuthorizationException::class)
        ->and(fn () => app(RustPanel::class)->run(ResetPlaylists::class, ['ids' => [$this->playlist->id, 999999]], $this->user))
        ->toThrow(HttpException::class)
        ->and(fn () => app(RustPanel::class)->run(ResetPlaylists::class, ['ids' => []], $this->user))
        ->toThrow(ValidationException::class);

    expect($this->playlist->fresh()->status)->toBe(Status::Processing);
});

it('serves the signed route and refuses unsigned, tampered or stale requests', function () {
    $path = '/internal/panel/'.ResetPlaylists::PATH;
    $body = json_encode(['ids' => [$this->playlist->id]]);

    $this->call('POST', $path, [], [], [], $this->transformHeadersToServerVars(['Accept' => 'application/json']), $body)
        ->assertUnauthorized();
    $this->call('POST', $path, [], [], [], $this->transformHeadersToServerVars(panelRequestHeaders($this->user->id, $path, '{"ids":[]}')), $body)
        ->assertUnauthorized();
    $this->call('POST', $path, [], [], [], $this->transformHeadersToServerVars(panelRequestHeaders($this->user->id, $path, $body, time() - 3600)), $body)
        ->assertUnauthorized();
    expect($this->playlist->fresh()->status)->toBe(Status::Processing);

    $this->call('POST', $path, [], [], [], $this->transformHeadersToServerVars(panelRequestHeaders($this->user->id, $path, $body)), $body)
        ->assertOk()
        ->assertExactJson(['reset' => [$this->playlist->id]]);
    expect($this->playlist->fresh()->status)->toBe(Status::Pending);
});

it('starts a forced import in the playlist\'s running sync run', function () {
    $this->playlist->update(['vod_progress' => 30, 'resync_attempt' => 2]);

    $result = app(RustPanel::class)->run(ProcessPlaylists::class, ['ids' => [$this->playlist->id]], $this->user);

    expect($result)->toBe(['processing' => [$this->playlist->id], 'media_server' => []]);
    $playlist = $this->playlist->fresh();
    expect($playlist->progress)->toEqual(0)
        ->and($playlist->vod_progress)->toEqual(0)
        ->and($playlist->resync_attempt)->toBe(0);
    // The run still going is the one the import joins
    Bus::assertDispatched(ProcessM3uImport::class, fn (ProcessM3uImport $job): bool => $job->force && $job->syncRunId === $this->run->id);
});

it('syncs a media server playlist\'s library, Plex included, and imports one without an integration', function () {
    $plex = Playlist::factory()->for($this->user)->createQuietly(['source_type' => PlaylistSourceType::Plex]);
    $integration = MediaServerIntegration::factory()->for($this->user)->create(['playlist_id' => $plex->id]);
    $emby = Playlist::factory()->for($this->user)->createQuietly(['source_type' => PlaylistSourceType::Emby]);

    $result = app(RustPanel::class)->run(ProcessPlaylists::class, ['ids' => [$plex->id, $emby->id]], $this->user);

    expect($result)->toBe(['processing' => [$emby->id], 'media_server' => [$plex->id]]);
    Bus::assertDispatched(SyncMediaServer::class, fn (SyncMediaServer $job): bool => $job->integrationId === $integration->id);
    Bus::assertDispatched(ProcessM3uImport::class, 1);
    expect(SyncRun::where('playlist_id', $emby->id)->where('trigger', 'filament_refresh')->exists())->toBeTrue();
});

it('fetches series and VOD metadata, overwriting only when asked', function () {
    app(RustPanel::class)->run(ProcessPlaylistSeries::class, ['ids' => [$this->playlist->id], 'overwrite_existing' => true], $this->user);
    app(RustPanel::class)->run(ProcessPlaylistVod::class, ['ids' => [$this->playlist->id]], $this->user);

    Bus::assertDispatched(ProcessM3uImportSeries::class, fn (ProcessM3uImportSeries $job): bool => $job->overwriteExisting);
    Bus::assertDispatched(ProcessVodChannels::class, fn (ProcessVodChannels $job): bool => ! $job->force);
    expect($this->playlist->fresh()->progress)->toEqual(0)
        ->and(fn () => app(RustPanel::class)->run(ProcessPlaylistVod::class, ['ids' => [$this->playlist->id], 'overwrite_existing' => 'yes'], $this->user))
        ->toThrow(ValidationException::class);
});

it('duplicates a playlist under the name given', function () {
    expect(app(RustPanel::class)->run(DuplicatePlaylists::class, ['ids' => [$this->playlist->id], 'name' => 'Copy'], $this->user))
        ->toBe(['duplicating' => $this->playlist->id])
        ->and(fn () => app(RustPanel::class)->run(DuplicatePlaylists::class, ['ids' => [$this->playlist->id]], $this->user))
        ->toThrow(ValidationException::class)
        ->and(fn () => app(RustPanel::class)->run(DuplicatePlaylists::class, ['ids' => [$this->playlist->id], 'name' => 'Copy'], User::factory()->create()))
        ->toThrow(AuthorizationException::class);

    Bus::assertDispatched(DuplicatePlaylist::class, fn (DuplicatePlaylist $job): bool => $job->name === 'Copy' && $job->playlist->is($this->playlist));
    Bus::assertDispatchedTimes(DuplicatePlaylist::class, 1);
});

describe('with the worker enabled', function () {
    beforeEach(function () {
        $worker = Mockery::mock(RustWorker::class)->makePartial();
        $worker->shouldReceive('isEnabled')->andReturnTrue();
        $worker->shouldReceive('recordReset');
        app()->instance(RustWorker::class, $worker);
        config(['services.rust_worker.http_url' => 'http://rust.test']);
    });

    it('signs the call to the Rust app and returns its answer', function () {
        Http::fake(['rust.test/*' => Http::response(['reset' => [$this->playlist->id]])]);

        expect(app(RustPanel::class)->run(ResetPlaylists::class, ['ids' => [$this->playlist->id]], $this->user))
            ->toBe(['reset' => [$this->playlist->id]]);

        Http::assertSent(function (ClientRequest $request): bool {
            $path = '/internal/panel/playlists/reset';

            return $request->url() === 'http://rust.test'.$path
                && hash_equals(RustPanel::signature($request->header('X-Panel-Timestamp')[0], $this->user->id, 'POST', $path, $request->body()), $request->header('X-Panel-Signature')[0]);
        });
        // The Rust app did the work, so PHP didn't
        expect($this->playlist->fresh()->status)->toBe(Status::Processing);
    });

    it('runs the PHP action when the Rust app hands the request back', function () {
        Http::fake(['rust.test/*' => Http::response('', 200, ['X-Accel-Redirect' => '/@php'])]);

        app(RustPanel::class)->run(ResetPlaylists::class, ['ids' => [$this->playlist->id]], $this->user);

        expect($this->playlist->fresh()->status)->toBe(Status::Pending);
    });

    it('turns the Rust app\'s refusals into the PHP action\'s exceptions', function () {
        Http::fakeSequence('rust.test/*')
            ->push(['message' => 'The ids field is required.', 'errors' => ['ids' => ['The ids field is required.']]], 422)
            ->push(['message' => 'This action is unauthorized.'], 403)
            ->push(['message' => 'Playlist not found.'], 404);
        $run = fn () => app(RustPanel::class)->run(ResetPlaylists::class, ['ids' => [1]], $this->user);

        expect($run)->toThrow(ValidationException::class)
            ->and($run)->toThrow(AuthorizationException::class)
            ->and($run)->toThrow(HttpException::class, 'Playlist not found.');
    });
});
