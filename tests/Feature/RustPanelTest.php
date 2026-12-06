<?php

/**
 * The panel API (App\Services\RustPanel, routes/panel.php): the PHP actions, the signed
 * routes that serve them, and the client's handling of the Rust app's answers.
 */

use App\Enums\Status;
use App\Enums\SyncRunStatus;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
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
