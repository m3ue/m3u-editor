<?php

/**
 * The internal plugin hook route (routes/hooks.php) the Rust worker calls once it finished a
 * sync: signed like the panel API, it hands any hook name to the PluginHookDispatcher.
 */

use App\Models\User;
use App\Plugins\PluginHookDispatcher;
use App\Services\RustPanel;

function pluginHookRequestHeaders(int $userId, string $body, string $signedPath = '/internal/hooks/plugins'): array
{
    $timestamp = (string) time();

    return [
        'X-Panel-User' => (string) $userId,
        'X-Panel-Timestamp' => $timestamp,
        'X-Panel-Signature' => RustPanel::signature($timestamp, $userId, 'POST', $signedPath, $body),
        'Accept' => 'application/json',
        'Content-Type' => 'application/json',
    ];
}

beforeEach(function () {
    $this->user = User::factory()->create();
    $this->dispatcher = Mockery::mock(PluginHookDispatcher::class);
    app()->instance(PluginHookDispatcher::class, $this->dispatcher);
});

it('dispatches the hook the worker signed', function () {
    $body = json_encode([
        'hook' => 'playlist.synced',
        'payload' => ['playlist_id' => 12, 'user_id' => $this->user->id],
        'options' => ['dry_run' => false, 'user_id' => $this->user->id],
    ]);
    $this->dispatcher->shouldReceive('dispatch')
        ->once()
        ->with('playlist.synced', ['playlist_id' => 12, 'user_id' => $this->user->id], ['dry_run' => false, 'user_id' => $this->user->id])
        ->andReturn(collect([(object) ['id' => 4]]));

    $this->call('POST', '/internal/hooks/plugins', [], [], [], $this->transformHeadersToServerVars(pluginHookRequestHeaders($this->user->id, $body)), $body)
        ->assertOk()
        ->assertExactJson(['plugins' => [4]]);
});

it('refuses a hook without a valid signature', function () {
    $body = json_encode(['hook' => 'epg.synced', 'payload' => [], 'options' => []]);
    $this->dispatcher->shouldNotReceive('dispatch');

    $this->call('POST', '/internal/hooks/plugins', [], [], [], $this->transformHeadersToServerVars(pluginHookRequestHeaders($this->user->id, $body, '/internal/panel/plugins')), $body)
        ->assertUnauthorized();
});

it('requires the hook name', function () {
    $body = json_encode(['payload' => [], 'options' => []]);
    $this->dispatcher->shouldNotReceive('dispatch');

    $this->call('POST', '/internal/hooks/plugins', [], [], [], $this->transformHeadersToServerVars(pluginHookRequestHeaders($this->user->id, $body)), $body)
        ->assertUnprocessable()
        ->assertJsonValidationErrors('hook');
});
