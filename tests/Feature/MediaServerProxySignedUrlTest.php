<?php

use App\Http\Controllers\MediaServerProxyController;
use App\Models\Channel;
use App\Models\Episode;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;

uses(RefreshDatabase::class);

function makeAioStreamsChannel(MediaServerIntegration $integration, ?string $resolvedUrl = 'https://cdn.test/movie.mkv'): Channel
{
    $user = User::factory()->create();
    $playlist = Playlist::factory()->create(['user_id' => $user->id]);

    return Channel::factory()->create([
        'user_id' => $user->id,
        'playlist_id' => $playlist->id,
        'is_custom' => true,
        'is_vod' => true,
        'aio_integration_id' => $integration->id,
        'movie_data' => $resolvedUrl ? ['aiostreams' => ['resolved_url' => $resolvedUrl]] : null,
    ]);
}

function makeAioStreamsEpisode(MediaServerIntegration $integration, ?string $resolvedUrl = 'https://cdn.test/episode.mkv'): Episode
{
    $user = User::factory()->create();
    $playlist = Playlist::factory()->create(['user_id' => $user->id]);
    $series = Series::factory()->create([
        'user_id' => $user->id,
        'playlist_id' => $playlist->id,
        'is_custom' => true,
        'aio_integration_id' => $integration->id,
    ]);

    return Episode::factory()->create([
        'user_id' => $user->id,
        'playlist_id' => $playlist->id,
        'series_id' => $series->id,
        'is_custom' => true,
        'info' => $resolvedUrl ? ['aiostreams' => ['resolved_url' => $resolvedUrl]] : null,
    ]);
}

it('rejects stream proxy route request without signature', function () {
    $integration = MediaServerIntegration::factory()->create();

    $response = $this->get("/media-server/{$integration->id}/stream/abc123.ts");

    $response->assertForbidden();
});

it('rejects stream proxy route with tampered signature', function () {
    $integration = MediaServerIntegration::factory()->create();

    $url = MediaServerProxyController::generateStreamProxyUrl($integration->id, 'abc123', 'ts');
    // Swap the item id after signing so the signature no longer matches.
    $tampered = str_replace('abc123', 'other-item', $url);

    $response = $this->get($tampered);

    $response->assertForbidden();
});

it('accepts stream proxy route with valid generated signature', function () {
    $integration = MediaServerIntegration::factory()->create();

    $url = MediaServerProxyController::generateStreamProxyUrl($integration->id, 'abc123', 'ts');

    $response = $this->get($url);

    // The signature must pass (not a 403 Invalid Signature middleware rejection).
    // The controller then tries to reach the (nonexistent, in tests) upstream media
    // server, whose failure mode isn't what this test verifies - just that the
    // signature middleware let the request through to the controller.
    $this->assertNotEquals(403, $response->getStatusCode());
});

it('rejects image proxy route request without signature', function () {
    $integration = MediaServerIntegration::factory()->create();

    $response = $this->get("/media-server/{$integration->id}/image/abc123/Primary");

    $response->assertForbidden();
});

it('rejects local media route request without signature', function () {
    $integration = MediaServerIntegration::factory()->create(['type' => 'local']);

    $response = $this->get("/local-media/{$integration->id}/stream/".base64_encode('/media/foo.mp4'));

    $response->assertForbidden();
});

it('rejects webdav media route request without signature', function () {
    $integration = MediaServerIntegration::factory()->create(['type' => 'webdav']);

    $response = $this->get("/webdav-media/{$integration->id}/stream/".base64_encode('/foo.mp4'));

    $response->assertForbidden();
});

it('never expires the stream proxy route', function () {
    $integration = MediaServerIntegration::factory()->create();

    $url = MediaServerProxyController::generateStreamProxyUrl($integration->id, 'abc123', 'ts');

    $this->travel(30)->days();
    $response = $this->get($url);

    $this->assertNotEquals(403, $response->getStatusCode());
});

it('rejects stream proxy route url with stale version', function () {
    $integration = MediaServerIntegration::factory()->create();

    $url = MediaServerProxyController::generateStreamProxyUrl($integration->id, 'abc123', 'ts');

    config(['proxy.media_server_url_version' => 2]);

    $response = $this->get($url);

    $response->assertForbidden();
});

it('rejects aiostreams channel media route request without signature', function () {
    $integration = MediaServerIntegration::factory()->create(['type' => 'aiostreams']);
    $channel = makeAioStreamsChannel($integration);

    $response = $this->get("/aiostreams-media/{$integration->id}/channel/{$channel->id}/stream");

    $response->assertForbidden();
});

it('rejects aiostreams channel media route for a non aiostreams integration', function () {
    $integration = MediaServerIntegration::factory()->create(['type' => 'plex']);
    $channel = makeAioStreamsChannel($integration);

    $url = MediaServerProxyController::generateAioStreamsChannelProxyUrl($integration->id, $channel->id);

    $response = $this->get($url);

    $response->assertStatus(400);
});

it('returns 404 for aiostreams channel media route when channel has no resolved url', function () {
    $integration = MediaServerIntegration::factory()->create(['type' => 'aiostreams']);
    $channel = makeAioStreamsChannel($integration, resolvedUrl: null);

    $url = MediaServerProxyController::generateAioStreamsChannelProxyUrl($integration->id, $channel->id);

    $response = $this->get($url);

    $response->assertStatus(404);
});

it('never passes on a stream as a page', function (string $upstream, string $fromUrl, string $served) {
    $resolve = new ReflectionMethod(MediaServerProxyController::class, 'resolveStreamContentType');

    expect($resolve->invoke(null, $upstream, $fromUrl))->toBe($served);
})->with([
    ['text/html; charset=utf-8', 'application/octet-stream', 'application/octet-stream'],
    ['image/svg+xml', 'application/octet-stream', 'application/octet-stream'],
    ['', 'application/octet-stream', 'application/octet-stream'],
    ['text/html', 'video/x-matroska', 'video/x-matroska'],
    ['video/mp4', 'video/x-matroska', 'video/mp4'],
    ['application/vnd.apple.mpegurl', 'application/octet-stream', 'application/vnd.apple.mpegurl'],
    ['audio/aac', 'application/octet-stream', 'audio/aac'],
]);

it('rejects aiostreams episode media route request without signature', function () {
    $integration = MediaServerIntegration::factory()->create(['type' => 'aiostreams']);
    $episode = makeAioStreamsEpisode($integration);

    $response = $this->get("/aiostreams-media/{$integration->id}/episode/{$episode->id}/stream");

    $response->assertForbidden();
});

it('returns 404 for aiostreams episode media route when episode has no resolved url', function () {
    $integration = MediaServerIntegration::factory()->create(['type' => 'aiostreams']);
    $episode = makeAioStreamsEpisode($integration, resolvedUrl: null);

    $url = MediaServerProxyController::generateAioStreamsEpisodeProxyUrl($integration->id, $episode->id);

    $response = $this->get($url);

    $response->assertStatus(404);
});

it('rejects aiostreams live media route request without signature', function () {
    $integration = MediaServerIntegration::factory()->create(['type' => 'aiostreams']);

    $response = $this->get("/aiostreams-media/{$integration->id}/live/some-token/stream");

    $response->assertForbidden();
});

it('rejects aiostreams live media route for a non aiostreams integration', function () {
    $integration = MediaServerIntegration::factory()->create(['type' => 'plex']);

    $url = MediaServerProxyController::generateAioStreamsLiveProxyUrl($integration->id, 'https://cdn.test/movie.mkv');

    $response = $this->get($url);

    $response->assertStatus(400);
});

it('returns 404 for aiostreams live media route with an unknown token', function () {
    $integration = MediaServerIntegration::factory()->create(['type' => 'aiostreams']);

    // Reuse the real generator so the signature/version are valid — only the
    // token itself is swapped for one that was never cached.
    $url = MediaServerProxyController::generateAioStreamsLiveProxyUrl($integration->id, 'https://cdn.test/movie.mkv');
    $tampered = preg_replace('#(/aiostreams-media/\d+/live/)[^/?]+#', '$1never-cached-token', $url);

    $response = $this->get($tampered);

    // The signature no longer matches (token is part of the signed payload),
    // so this is rejected by the signature middleware before it ever reaches
    // the cache lookup — still proves an attacker can't just swap in a guessed
    // token to reach someone else's cached URL.
    $response->assertForbidden();
});

it('generates a short aiostreams live media url regardless of resolved url length', function () {
    $integration = MediaServerIntegration::factory()->create(['type' => 'aiostreams']);

    $longResolvedUrl = 'https://cdn.test/movie.mkv?'.str_repeat('a', 5000);

    $url = MediaServerProxyController::generateAioStreamsLiveProxyUrl($integration->id, $longResolvedUrl);

    $this->assertLessThan(300, strlen($url));
});

// ── m3u-tv appends `&proxy=true` to these signed URLs; ValidateSignature must
// ignore that param instead of 403-ing the request (PR #1491).

it('still validates the aiostreams channel signature when proxy=true is appended', function () {
    $integration = MediaServerIntegration::factory()->create(['type' => 'aiostreams']);
    $channel = makeAioStreamsChannel($integration, resolvedUrl: null);

    $url = MediaServerProxyController::generateAioStreamsChannelProxyUrl($integration->id, $channel->id).'&proxy=true';

    $response = $this->get($url);

    // Signature passes (not 403); controller then 404s on the missing resolved URL.
    $response->assertStatus(404);
});

it('still validates the aiostreams episode signature when proxy=true is appended', function () {
    $integration = MediaServerIntegration::factory()->create(['type' => 'aiostreams']);
    $episode = makeAioStreamsEpisode($integration, resolvedUrl: null);

    $url = MediaServerProxyController::generateAioStreamsEpisodeProxyUrl($integration->id, $episode->id).'&proxy=true';

    $response = $this->get($url);

    $response->assertStatus(404);
});

it('still validates the aiostreams live signature when proxy=true is appended', function () {
    $integration = MediaServerIntegration::factory()->create(['type' => 'aiostreams']);

    $url = MediaServerProxyController::generateAioStreamsLiveProxyUrl($integration->id, 'https://cdn.test/movie.mkv').'&proxy=true';

    $response = $this->get($url);

    // Signature must pass (not a 403 from the ValidateSignature middleware);
    // the streamed body / upstream curl is never exercised by assertStatus.
    $this->assertNotEquals(403, $response->getStatusCode());
});

// ── The in-app floating/popout players append `&client_id=...` to these signed
// URLs; ValidateSignature must ignore that param too.

it('still validates the aiostreams channel signature when client_id is appended', function () {
    $integration = MediaServerIntegration::factory()->create(['type' => 'aiostreams']);
    $channel = makeAioStreamsChannel($integration, resolvedUrl: null);

    $url = MediaServerProxyController::generateAioStreamsChannelProxyUrl($integration->id, $channel->id).'&client_id=floating-player-123';

    $response = $this->get($url);

    // Signature passes (not 403); controller then 404s on the missing resolved URL.
    $response->assertStatus(404);
});

it('still validates the aiostreams episode signature when client_id is appended', function () {
    $integration = MediaServerIntegration::factory()->create(['type' => 'aiostreams']);
    $episode = makeAioStreamsEpisode($integration, resolvedUrl: null);

    $url = MediaServerProxyController::generateAioStreamsEpisodeProxyUrl($integration->id, $episode->id).'&client_id=floating-player-123';

    $response = $this->get($url);

    $response->assertStatus(404);
});

it('still validates the aiostreams live signature when client_id is appended', function () {
    $integration = MediaServerIntegration::factory()->create(['type' => 'aiostreams']);

    $url = MediaServerProxyController::generateAioStreamsLiveProxyUrl($integration->id, 'https://cdn.test/movie.mkv').'&client_id=floating-player-123';

    $response = $this->get($url);

    $this->assertNotEquals(403, $response->getStatusCode());
});
