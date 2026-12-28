<?php

/**
 * GHSA-mgc8-w788-hqxf: the AIOStreams relay fetched a stored resolved_url (and any
 * redirect it answered with) without the private-network guard, so a non-admin's
 * addon could have it fetch an internal service and return the response.
 */

use App\Http\Controllers\MediaServerProxyController;
use App\Models\Channel;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\User;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Log;

beforeEach(function () {
    setAllowPrivateAddresses(false);
    Bus::fake();
    config(['proxy.allow_private_stream_checks' => false]);

    // A bound loopback listener, so the connection itself succeeds and only the
    // guard can stop the request from being sent.
    $this->listener = stream_socket_server('tcp://127.0.0.1:0', $errno, $errstr);
    $this->internalUrl = 'http://'.stream_socket_get_name($this->listener, false).'/secret.txt';
});

afterEach(function () {
    if (is_resource($this->listener)) {
        fclose($this->listener);
    }
});

it('refuses to relay a non-admin AIOStreams stream from a private address', function () {
    $owner = User::factory()->create(['is_admin' => false]);
    $integration = MediaServerIntegration::factory()->for($owner)->create(['type' => 'aiostreams']);
    $channel = Channel::factory()->for($owner)->for(Playlist::factory()->for($owner))->create([
        'is_vod' => true,
        'aio_integration_id' => $integration->id,
        'movie_data' => ['aiostreams' => ['resolved_url' => $this->internalUrl]],
    ]);

    Log::spy();

    $response = $this->get(MediaServerProxyController::generateAioStreamsChannelProxyUrl($integration->id, $channel->id));

    expect($response->streamedContent())->toContain('Failed to reach the resolved upstream URL');

    Log::shouldHaveReceived('warning')
        ->withArgs(fn (string $message): bool => str_contains($message, 'PrivateNetworkGuard blocked'))
        ->once();
});
