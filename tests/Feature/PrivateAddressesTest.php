<?php

/**
 * Servers and streams on private addresses: an admin's always, and other
 * users' only with the allow_private_addresses setting on.
 */

use App\Enums\DvrRecordingStatus;
use App\Exceptions\MediaServerException;
use App\Filament\Clusters\Settings\Pages\ManageGeneralSettings;
use App\Livewire\ArrQueueMonitor;
use App\Models\ArrIntegration;
use App\Models\Channel;
use App\Models\ChannelFailover;
use App\Models\DvrRecording;
use App\Models\DvrSetting;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\User;
use App\Services\AIOStreamsService;
use App\Services\Arr\ArrService;
use App\Services\DvrRecorderService;
use App\Services\EmbyJellyfinService;
use App\Services\M3uProxyService;
use App\Services\MediaServerService;
use App\Services\NetworkBroadcastService;
use App\Services\PlexManagementService;
use App\Settings\GeneralSettings;
use App\Support\PrivateNetworkGuard;
use Illuminate\Http\Client\Factory;
use Illuminate\Http\Client\Request;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Http;
use Livewire\Livewire;

beforeEach(function () {
    setAllowPrivateAddresses(false);
    Bus::fake();
    Http::fake(['*' => Http::response(['ServerName' => 'Den', 'Version' => '4.9'])]);
});

function privateMediaServer(bool $isAdmin, string $type = 'emby', string $host = '192.168.7.7'): MediaServerIntegration
{
    $owner = User::factory()->create(['is_admin' => $isAdmin]);

    return MediaServerIntegration::factory()->for($owner)->create([
        'type' => $type,
        'host' => $host,
        'port' => 8096,
        'ssl' => false,
        'api_key' => 'key',
        'manifest_url' => $type === 'aiostreams' ? "http://{$host}/manifest.json" : null,
    ]);
}

it('is off by default', function () {
    DB::table('settings')->where('name', 'allow_private_addresses')->delete();
    (require database_path('settings/2026_12_28_120000_add_private_addresses_setting.php'))->up();

    expect(app(GeneralSettings::class)->allow_private_addresses)->toBeFalse();
});

it('refuses a non-admin private server before sending anything', function (string $type) {
    $integration = privateMediaServer(false, $type);

    $result = MediaServerService::make($integration)->testConnection();

    expect($result['success'])->toBeFalse()
        ->and($result['message'])->toContain('Settings > General');
    Http::assertNothingSent();
})->with(['emby', 'jellyfin', 'plex', 'webdav']);

it('refuses a non-admin private AIOStreams instance', function () {
    $service = AIOStreamsService::make(privateMediaServer(false, 'aiostreams'));

    expect(fn () => $service->testConnection())->toThrow(MediaServerException::class, 'private addresses')
        ->and(fn () => $service->fetchStreams('movie', 'tt1'))->toThrow(MediaServerException::class);
    Http::assertNothingSent();
});

it('refuses a non-admin sign-in and stream URL', function () {
    $integration = privateMediaServer(false);

    expect(EmbyJellyfinService::authenticateByName($integration, 'ann', 'pw')['success'])->toBeFalse()
        ->and(MediaServerService::make($integration)->getDirectStreamUrl(request(), '9', 'mkv'))->toBe('');
    Http::assertNothingSent();
});

it('holds an unsaved form connection to the signed-in user', function () {
    $form = (new MediaServerIntegration)->forceFill(['type' => 'emby', 'host' => '192.168.7.7', 'port' => 8096]);

    $this->actingAs(User::factory()->create(['is_admin' => false]));
    expect(PrivateNetworkGuard::allowsPrivateServer($form))->toBeFalse();

    $this->actingAs(User::factory()->create(['is_admin' => true]));
    expect(PrivateNetworkGuard::allowsPrivateServer($form))->toBeTrue();
});

it('allows an admin, a public address, and everyone once the setting is on', function () {
    expect(MediaServerService::make(privateMediaServer(true))->testConnection()['success'])->toBeTrue()
        ->and(MediaServerService::make(privateMediaServer(false, host: '93.184.216.34'))->testConnection()['success'])->toBeTrue();

    app(GeneralSettings::class)->fill(['allow_private_addresses' => true])->save();

    $integration = privateMediaServer(false);
    expect(MediaServerService::make($integration)->testConnection()['success'])->toBeTrue()
        ->and(MediaServerService::make($integration)->getDirectStreamUrl(request(), '9', 'mkv'))->toContain('192.168.7.7');
});

it('checks the connected address of a raw handle, and each redirect', function () {
    // A public name can still connect to a private address (DNS rebinding)
    $listener = stream_socket_server('tcp://127.0.0.1:0');
    $port = parse_url('tcp://'.stream_socket_get_name($listener, false), PHP_URL_PORT);
    $handle = curl_init("http://rebind.example:{$port}/");
    curl_setopt_array($handle, [
        CURLOPT_RESOLVE => ["rebind.example:{$port}:127.0.0.1"],
        CURLOPT_RETURNTRANSFER => true,
        CURLOPT_TIMEOUT => 5,
    ]);
    PrivateNetworkGuard::guardServerHandle($handle, privateMediaServer(false), 'http://93.184.216.34/');

    expect(curl_exec($handle))->toBeFalse()
        ->and(curl_errno($handle))->toBe(CURLE_ABORTED_BY_CALLBACK);
    fclose($listener);
});

it('lets an admin turn it on in the general settings', function () {
    $this->actingAs(User::factory()->create(['is_admin' => true]));

    Livewire::test(ManageGeneralSettings::class)
        ->assertFormFieldExists('allow_private_addresses')
        ->fillForm(['allow_private_addresses' => true])
        ->call('save')
        ->assertHasNoFormErrors();

    expect(app(GeneralSettings::class)->refresh()->allow_private_addresses)->toBeTrue();
});

it('lets an admin allow private sources unless the environment decides', function () {
    $this->actingAs(User::factory()->create(['is_admin' => true]));

    config(['proxy.allow_private_source_urls' => true]);
    Livewire::test(ManageGeneralSettings::class)
        ->assertFormFieldDisabled('allow_private_sources')
        ->assertFormSet(['allow_private_sources' => true])
        ->call('save')
        ->assertHasNoFormErrors();
    expect(app(GeneralSettings::class)->refresh()->allow_private_sources)->toBeFalse();

    config(['proxy.allow_private_source_urls' => null]);
    Livewire::test(ManageGeneralSettings::class)
        ->assertFormFieldEnabled('allow_private_sources')
        ->fillForm(['allow_private_sources' => true])
        ->call('save')
        ->assertHasNoFormErrors();
    expect(app(GeneralSettings::class)->refresh()->allow_private_sources)->toBeTrue();
});

function privateArr(bool $isAdmin, string $host = '192.168.7.7', string $type = 'radarr'): ArrIntegration
{
    return ArrIntegration::factory()->for(User::factory()->create(['is_admin' => $isAdmin]))->create([
        'type' => $type,
        'url' => "http://{$host}:7878",
    ]);
}

it('refuses a non-admin private Radarr or Sonarr before sending anything', function (string $type) {
    $result = ArrService::make(privateArr(false, type: $type))->testConnection();

    expect($result['ok'])->toBeFalse()
        ->and($result['error'])->toContain('Only admins can use private addresses');
    Http::assertNothingSent();

    expect(ArrService::make(privateArr(true, type: $type))->testConnection()['ok'])->toBeTrue()
        ->and(ArrService::make(privateArr(false, '93.184.216.34', $type))->testConnection()['ok'])->toBeTrue();

    setAllowPrivateAddresses(true);
    expect(ArrService::make(privateArr(false, type: $type))->testConnection()['ok'])->toBeTrue();
})->with(['radarr', 'sonarr']);

it('leaves a refused server out of the queue without losing the others', function () {
    $refused = privateArr(false);
    $public = ArrIntegration::factory()->for($refused->user)->create(['type' => 'radarr', 'url' => 'http://93.184.216.34:7878']);
    $this->actingAs($refused->user);

    $queues = Livewire::test(ArrQueueMonitor::class)->get('queues');

    expect($queues[$refused->id]['error'])->toBeTrue()
        ->and($queues[$public->id]['error'])->toBeFalse();
    Http::assertNotSent(fn (Request $request) => str_contains($request->url(), '192.168.7.7'));
});

function privateChannel(User $user, string $url): Channel
{
    $playlist = Playlist::factory()->for($user)->createQuietly([
        'profiles_enabled' => false,
        'enable_proxy' => true,
        'available_streams' => 0,
        'xtream' => false,
    ]);

    return Channel::withoutEvents(fn () => Channel::factory()->for($playlist)->create([
        'user_id' => $user->id,
        'enabled' => true,
        'url' => $url,
        'url_custom' => null,
    ]));
}

/**
 * Play a channel and return what the proxy was asked to create.
 */
function playPrivateChannel(Channel $channel): array
{
    app(M3uProxyService::class)->getChannelUrl($channel->playlist, $channel);

    return Http::recorded(fn (Request $request) => $request->method() === 'POST' && str_ends_with($request->url(), '/streams'))
        ->last()[0]
        ->data();
}

describe('streams', function () {
    beforeEach(function () {
        // On for the whole suite, and a source on a private address streams from one
        config([
            'proxy.allow_private_source_urls' => false,
            'proxy.allow_private_stream_checks' => false,
            'proxy.m3u_proxy_host' => 'http://localhost',
            'proxy.m3u_proxy_port' => 8765,
        ]);
        Http::swap(new Factory);
        Http::fake([
            '*/streams/by-metadata*' => Http::response(['matching_streams' => [], 'total_matching' => 0, 'total_clients' => 0]),
            '*/streams' => Http::response(['stream_id' => 'one']),
        ]);
        $this->member = User::factory()->create(['is_admin' => false]);
        $this->admin = User::factory()->create(['is_admin' => true]);
    });

    it('plays a private channel only for an admin until allowed', function () {
        $url = 'http://192.168.7.7/live.ts';
        $channel = privateChannel($this->member, $url);

        expect(fn () => playPrivateChannel($channel))->toThrow(InvalidArgumentException::class, 'Only admins');
        expect(playPrivateChannel(privateChannel($this->admin, $url)))
            ->toHaveKey('url', $url)
            ->not->toHaveKey('private_origins');

        setAllowPrivateAddresses(true);
        expect(playPrivateChannel($channel))->not->toHaveKey('private_origins');
    });

    it('plays a public channel held to public addresses, without its private failover', function () {
        $channel = privateChannel($this->member, 'http://93.184.216.34/live.ts');
        foreach (['http://192.168.7.7/live.ts', 'http://93.184.216.35/live.ts'] as $sort => $url) {
            ChannelFailover::query()->forceCreate([
                'user_id' => $this->member->id,
                'channel_id' => $channel->id,
                'channel_failover_id' => privateChannel($this->member, $url)->id,
                'sort' => $sort,
            ]);
        }

        $payload = playPrivateChannel($channel);
        expect($payload['private_origins'])->toBe(PrivateNetworkGuard::streamOrigins($this->member->id))
            ->and($payload['failover_urls'])->toBe(['http://93.184.216.35/live.ts'])
            ->and(app(M3uProxyService::class)->resolveFailoverUrl($channel->id, '', $channel->url, -1)['next_url'])
            ->toBe('http://93.184.216.35/live.ts');
    });

    it('streams the editor\'s own URLs, whatever address it has', function () {
        config(['app.url' => 'http://192.168.7.5', 'app.port' => 36400, 'dvr.stream_base_url' => 'http://10.0.0.5:8080']);
        $origins = PrivateNetworkGuard::streamOrigins($this->member->id);

        expect(PrivateNetworkGuard::streamSourceAllowed('http://192.168.7.5:36400/dvr/signed/1.ts', $origins))->toBeTrue()
            ->and(PrivateNetworkGuard::streamSourceAllowed('http://10.0.0.5:8080/dvr/signed/1.ts', $origins))->toBeTrue()
            ->and(PrivateNetworkGuard::streamSourceAllowed('http://192.168.7.5:6379/', $origins))->toBeFalse()
            ->and(PrivateNetworkGuard::streamSourceAllowed('http://192.168.7.5:36400@169.254.169.254/', $origins))->toBeFalse();
    });

    it('plays the member\'s own network channel on the Proxy URL Override', function (bool $fromEnvironment) {
        $override = 'http://192.168.7.1:36400';
        if ($fromEnvironment) {
            config(['proxy.url_override' => $override.'/']);
        } else {
            $settings = app(GeneralSettings::class);
            $settings->url_override = $override;
            $settings->save();
        }

        expect(playPrivateChannel(privateChannel($this->member, $override.'/network/one/live.m3u8')))
            ->toHaveKey('url', $override.'/network/one/live.m3u8')
            ->and(fn () => playPrivateChannel(privateChannel($this->member, 'http://192.168.7.1:6379/live.ts')))
            ->toThrow(InvalidArgumentException::class, 'Only admins');
    })->with(['environment' => true, 'setting' => false]);

    it('refuses to record a private channel', function () {
        $channel = privateChannel($this->member, 'http://192.168.7.7/live.ts');
        $setting = DvrSetting::factory()->enabled()->for($this->member)->for($channel->playlist)->create();
        $recording = DvrRecording::factory()->for($setting, 'dvrSetting')->for($this->member)->create([
            'status' => DvrRecordingStatus::Scheduled,
            'channel_id' => $channel->id,
            'stream_url' => null,
        ]);

        expect(fn () => app(DvrRecorderService::class)->start($recording))->toThrow(Exception::class, 'Only admins');
        Http::assertNotSent(fn (Request $request) => str_contains($request->url(), '/broadcast/'));
    });

    it('sends a recording with its owner\'s limits', function (bool $isAdmin, bool $fromProxy) {
        $user = $isAdmin ? $this->admin : $this->member;
        $channel = privateChannel($user, 'http://93.184.216.34/live.ts');
        $active = ['stream_id' => 'live', 'metadata' => ['original_channel_id' => $channel->id]];
        Http::swap(new Factory);
        Http::fake([
            '*/streams/by-metadata*' => Http::response(['matching_streams' => $fromProxy ? [$active] : []]),
            '*/broadcast/*/start' => Http::response(['status' => 'running']),
        ]);
        $setting = DvrSetting::factory()->enabled()->for($user)->for($channel->playlist)->create();
        $recording = DvrRecording::factory()->for($setting, 'dvrSetting')->for($user)->create([
            'status' => DvrRecordingStatus::Scheduled,
            'channel_id' => $channel->id,
            'stream_url' => null,
        ]);

        app(DvrRecorderService::class)->start($recording);

        $payload = Http::recorded(fn (Request $request) => str_ends_with($request->url(), '/start'))->first()[0]->data();
        $own = PrivateNetworkGuard::streamOrigins($user->id);
        expect(str_ends_with($payload['stream_url'], '/stream/live'))->toBe($fromProxy);
        $isAdmin
            ? expect($payload)->not->toHaveKey('private_origins')
            : expect($payload['private_origins'])->toBe($fromProxy ? [...$own, $payload['stream_url']] : $own);
    })->with([
        'a member\'s' => [false, false],
        'a member\'s, from the proxy\'s own stream' => [false, true],
        'an admin\'s' => [true, false],
    ]);
});

it('only finds the content owner\'s own server from a cover URL', function () {
    $integration = privateMediaServer(false);
    $content = fn (User $owner) => (new Channel)->forceFill([
        'user_id' => $owner->id,
        'info' => ['cover_big' => "/media-server/{$integration->id}/image/1"],
    ]);
    $service = app(NetworkBroadcastService::class);

    expect($service->getIntegrationFromContent($content($integration->user))?->id)->toBe($integration->id)
        ->and($service->getIntegrationFromContent($content(User::factory()->create())))->toBeNull();
});

it('only fetches a tuner where the Plex server\'s owner may reach', function () {
    config(['app.url' => 'http://192.168.7.5', 'app.port' => 36400]);
    Http::fake(['*' => Http::response([])]);
    $integration = privateMediaServer(false);
    $integration->forceFill(['type' => 'plex', 'host' => '93.184.216.34'])->save();
    $service = PlexManagementService::make($integration);

    expect($service->fetchDiscoverPayload('http://192.168.7.7:5004/hdhr'))
        ->success->toBeFalse()
        ->message->toContain('Only admins');
    Http::assertNothingSent();

    // The editor's own tuner still is, without following it elsewhere
    expect($service->fetchDiscoverPayload('http://192.168.7.5:36400/one/hdhr'))->success->toBeTrue()
        ->and(PrivateNetworkGuard::tunerRequestOptions($integration, 'http://192.168.7.5:36400/one/hdhr'))
        ->toBe(['allow_redirects' => false]);

    setAllowPrivateAddresses(true);
    expect($service->fetchDiscoverPayload('http://192.168.7.7:5004/hdhr'))->success->toBeTrue();
});
