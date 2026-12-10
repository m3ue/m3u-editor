<?php

/**
 * MDBList as a watch tracking provider: device sign-in from the panel. Its
 * scrobbles, paged history reads and history export are covered by the Rust
 * app's `watch_history` tests.
 */

use App\Models\Channel;
use App\Models\Episode;
use App\Models\Playlist;
use App\Models\PlaylistAuth;
use App\Models\PlaylistViewer;
use App\Models\Series;
use App\Models\User;
use App\Models\WatchHistoryIntegration;
use App\Services\WatchHistory\WatchHistoryClient;
use App\Services\WatchHistory\WatchHistoryException;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Http\Client\Request;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Str;

uses(RefreshDatabase::class);

beforeEach(function () {
    Http::preventStrayRequests();
    config(['services.mdblist.client_id' => 'mdblist-client']);

    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->create();
    $this->playlistAuth = PlaylistAuth::create([
        'name' => 'Den',
        'username' => 'mdbuser',
        'password' => 'mdbpass',
        'enabled' => true,
        'user_id' => $this->user->id,
    ]);
    $this->playlistAuth->assignTo($this->playlist);

    $this->viewer = PlaylistViewer::create([
        'ulid' => (string) Str::ulid(),
        'name' => 'Den',
        'is_admin' => false,
        'playlist_auth_id' => $this->playlistAuth->id,
        'viewerable_type' => $this->playlist->getMorphClass(),
        'viewerable_id' => $this->playlist->id,
    ]);

    $this->mdblist = WatchHistoryIntegration::factory()->mdblist()->for($this->user)->create();
    $this->mdblist->playlistAuths()->attach($this->playlistAuth);

    $this->movie = Channel::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'is_vod' => true,
        'title' => 'The Matrix',
        'year' => 1999,
        'tmdb_id' => 603,
        'info' => ['duration_secs' => 8160],
    ]);
    $this->series = Series::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'name' => 'Breaking Bad',
        'tmdb_id' => 1396,
    ]);
    $this->episode = Episode::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'series_id' => $this->series->id,
        'season' => 1,
        'episode_num' => 2,
        'info' => ['duration_secs' => 2820],
    ]);
});

it('signs in with the device flow and saves the account name', function () {
    $integration = WatchHistoryIntegration::factory()->mdblist()->disconnected()->for($this->user)->create();
    Http::fakeSequence('api.mdblist.com/oauth/token/')
        ->push(['error' => 'authorization_pending'], 400)
        ->push(['access_token' => 'access-1', 'refresh_token' => 'refresh-1', 'expires_in' => 2592000]);
    Http::fake([
        'api.mdblist.com/oauth/device-authorization/' => Http::response([
            'device_code' => 'device-123',
            'user_code' => 'WDJB-MJHT',
            'verification_uri' => 'https://mdblist.com/oauth/device/',
            'verification_uri_complete' => 'https://mdblist.com/oauth/device/?user_code=WDJB-MJHT',
            'expires_in' => 300,
            'interval' => 5,
        ]),
        'api.mdblist.com/user' => Http::response(['username' => 'couchpotato', 'name' => 'Couch Potato']),
    ]);
    $client = WatchHistoryClient::make($integration);

    $start = $client->startDeviceAuth();

    expect($start)->toMatchArray([
        'user_code' => 'WDJB-MJHT',
        'verification_url' => 'https://mdblist.com/oauth/device/?user_code=WDJB-MJHT',
    ])
        ->and($client->pollDeviceAuth('device-123', ''))->toBe('pending')
        ->and($client->pollDeviceAuth('device-123', ''))->toBe('connected')
        ->and($integration->fresh())
        ->access_token->toBe('access-1')
        ->account_name->toBe('couchpotato');
    Http::assertSent(fn (Request $request): bool => $request->url() === 'https://api.mdblist.com/oauth/token/'
        && $request['grant_type'] === 'urn:ietf:params:oauth:grant-type:device_code'
        && $request['client_id'] === 'mdblist-client'
        && $request['device_code'] === 'device-123');
});

it('explains a missing client id instead of calling MDBList', function () {
    config(['services.mdblist.client_id' => '']);

    expect(fn () => WatchHistoryClient::make($this->mdblist)->startDeviceAuth())
        ->toThrow(WatchHistoryException::class, 'MDBLIST_CLIENT_ID');
    Http::assertNothingSent();
});
