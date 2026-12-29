<?php

use App\Enums\Status;
use App\Jobs\ProcessChannelScrubberChunk;
use App\Models\Channel;
use App\Models\ChannelScrubber;
use App\Models\ChannelScrubberLog;
use App\Models\Playlist;
use App\Models\User;
use App\Support\PrivateNetworkGuard;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Config;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\Queue;

/**
 * GHSA-6r5g-cm2r-vp39: stream checks (availability, stability, ffprobe probes
 * and scrubbers) fetched channel URLs without the SSRF guard. Only admins'
 * checks may reach private/reserved addresses, unless ALLOW_PRIVATE_STREAM_CHECKS
 * opens them to everyone.
 */
beforeEach(function () {
    setAllowPrivateAddresses(false);
    Bus::fake();
    Http::preventStrayRequests();
    Http::fake(['*' => Http::response('', 200)]);

    $this->user = User::factory()->create();
    $this->admin = User::factory()->admin()->create();
});

function streamCheckChannel(User $user, string $url): Channel
{
    $playlist = Playlist::factory()->for($user)->createQuietly();

    return Channel::withoutEvents(fn () => Channel::factory()->for($playlist)->create([
        'user_id' => $user->id,
        'group_id' => null,
        'enabled' => true,
        'url' => $url,
        'url_custom' => null,
    ]));
}

dataset('refused stream urls', [
    'loopback' => 'http://127.0.0.1:6379/',
    'rfc1918' => 'http://192.168.1.10/stream.ts',
    'metadata' => 'http://169.254.169.254/latest/meta-data/',
    'ipv6 loopback' => 'http://[::1]/stream',
    'non-http scheme' => 'file:///etc/passwd',
]);

it('refuses a non-admin\'s availability check of a private address', function (string $url) {
    $channel = streamCheckChannel($this->user, $url);

    $this->actingAs($this->user, 'sanctum')
        ->getJson("/channel/{$channel->id}/availability")
        ->assertOk()
        ->assertJsonPath('data.available', false)
        ->assertJsonPath('data.error', 'Stream checks can only reach public http(s) addresses.')
        ->assertJsonMissingPath('data.http_status');

    Http::assertNothingSent();
})->with('refused stream urls');

it('lets an admin check a private address', function () {
    $channel = streamCheckChannel($this->admin, 'http://192.168.1.10/stream.ts');

    $this->actingAs($this->admin, 'sanctum')
        ->getJson("/channel/{$channel->id}/availability")
        ->assertOk()
        ->assertJsonPath('data.available', true)
        ->assertJsonPath('data.http_status', 200);

    Http::assertSentCount(1);
});

it('lets every user check private addresses when ALLOW_PRIVATE_STREAM_CHECKS is set', function () {
    Config::set('proxy.allow_private_stream_checks', true);
    $channel = streamCheckChannel($this->user, 'http://192.168.1.10/stream.ts');

    $this->actingAs($this->user, 'sanctum')
        ->getJson("/channel/{$channel->id}/availability")
        ->assertOk()
        ->assertJsonPath('data.available', true);

    Http::assertSentCount(1);
});

it('still checks a non-admin\'s public and unresolvable addresses', function (string $url) {
    $channel = streamCheckChannel($this->user, $url);

    $this->actingAs($this->user, 'sanctum')
        ->getJson("/channel/{$channel->id}/availability")
        ->assertOk()
        ->assertJsonMissingPath('data.error');

    Http::assertSentCount(1);
})->with([
    'public ip' => 'http://8.8.8.8/stream.ts',
    'unresolvable host' => 'http://stream.example.invalid/stream.ts',
]);

it('refuses private addresses in a non-admin\'s batch availability check', function () {
    $private = streamCheckChannel($this->user, 'http://10.0.0.1/stream.ts');
    $public = streamCheckChannel($this->user, 'http://8.8.8.8/stream.ts');

    $this->actingAs($this->user, 'sanctum')
        ->postJson('/channel/check-availability', ['channel_ids' => [$private->id, $public->id]])
        ->assertOk()
        ->assertJsonPath('data.online', 1)
        ->assertJsonPath('data.offline', 1);

    Http::assertSentCount(1);
    Http::assertSent(fn ($request): bool => str_contains($request->url(), '8.8.8.8'));
});

it('refuses a non-admin\'s stability test of a private address', function () {
    $channel = streamCheckChannel($this->user, 'http://127.0.0.1:8080/');

    $this->actingAs($this->user, 'sanctum')
        ->postJson("/channel/{$channel->id}/stability-test")
        ->assertOk()
        ->assertJsonPath('data.live', false)
        ->assertJsonPath('data.error', 'Stream checks can only reach public http(s) addresses.');

    Http::assertNothingSent();
});

it('skips ffprobe for a non-admin\'s private channel and episode urls', function () {
    Log::spy();
    $channel = streamCheckChannel($this->user, 'http://127.0.0.1:6379/');

    expect($channel->probeStreamStats())->toBe([]);

    Log::shouldHaveReceived('warning')
        ->withArgs(fn (string $message): bool => str_contains($message, 'Skipped ffprobe for channel'))
        ->once();
});

it('skips a non-admin\'s private channels in the scrubber without marking them dead', function () {
    Queue::fake();
    $channel = streamCheckChannel($this->user, 'http://192.168.1.10/stream.ts');
    $scrubber = ChannelScrubber::withoutEvents(fn () => ChannelScrubber::create([
        'name' => 'Scrubber',
        'uuid' => '00000000-0000-4000-8000-000000000002',
        'status' => Status::Processing,
        'user_id' => $this->user->id,
        'playlist_id' => $channel->playlist_id,
        'progress' => 0,
    ]));
    $log = ChannelScrubberLog::create([
        'channel_scrubber_id' => $scrubber->id,
        'user_id' => $this->user->id,
        'playlist_id' => $channel->playlist_id,
        'status' => 'processing',
    ]);

    Channel::withoutEvents(fn () => (new ProcessChannelScrubberChunk(
        channelIds: [$channel->id],
        scrubberId: $scrubber->id,
        logId: $log->id,
        checkMethod: 'http',
        batchNo: $scrubber->uuid,
        totalChannels: 1,
    ))->handle());

    $channel->refresh();
    expect($channel->enabled)->toBeTrue()
        ->and($channel->last_scrubbed_at)->toBeNull();
    Http::assertNothingSent();
});

it('treats an unresolvable host as reachable so the check reports it offline', function () {
    expect(PrivateNetworkGuard::streamCheckRefusal('http://stream.example.invalid/x', allowPrivate: false))->toBeNull()
        ->and(PrivateNetworkGuard::streamCheckRefusal('http://127.0.0.1/x', allowPrivate: true))->toBeNull()
        ->and(PrivateNetworkGuard::streamCheckRefusal('rtsp://8.8.8.8/x', allowPrivate: false))->not->toBeNull();
});
