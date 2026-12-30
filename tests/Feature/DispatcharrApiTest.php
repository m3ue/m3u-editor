<?php

use App\Http\Middleware\DispatcharrAuthMiddleware;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\PlaylistAlias;
use App\Models\PlaylistAuth;
use App\Models\User;
use App\Services\DispatcharrLoginService;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Http;
use Spatie\Tags\Tag;

beforeEach(function () {
    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->createQuietly();
    $this->username = 'dispatcharr_test_'.fake()->word();
    $this->password = fake()->password();

    $playlistAuth = PlaylistAuth::create([
        'name' => 'Dispatcharr Test Auth',
        'username' => $this->username,
        'password' => $this->password,
        'enabled' => true,
        'user_id' => $this->user->id,
    ]);
    $this->playlist->playlistAuths()->attach($playlistAuth);
});

// ──────────────────────────────────────────────────────────────────────────────
// POST /api/accounts/token/ — Login
// ──────────────────────────────────────────────────────────────────────────────

it('returns access and refresh tokens with valid credentials', function () {
    $response = $this->postJson('/api/accounts/token/', [
        'username' => $this->username,
        'password' => $this->password,
    ]);

    $response->assertOk()
        ->assertJsonStructure(['access', 'refresh']);

    // Verify access token is valid
    $payload = DispatcharrAuthMiddleware::verifyToken($response->json('access'));
    expect($payload)->not->toBeNull()
        ->and($payload['playlist_id'])->toBe($this->playlist->id)
        ->and($payload['user_id'])->toBe($this->user->id);
});

it('rejects invalid credentials', function () {
    $response = $this->postJson('/api/accounts/token/', [
        'username' => 'wrong',
        'password' => 'wrong',
    ]);

    $response->assertStatus(401)
        ->assertJsonPath('detail', 'No active account found with the given credentials');
});

it('validates required fields on login', function () {
    $this->postJson('/api/accounts/token/', [])
        ->assertStatus(422);
});

// ──────────────────────────────────────────────────────────────────────────────
// POST /api/accounts/token/refresh/ — Token Refresh
// ──────────────────────────────────────────────────────────────────────────────

it('refreshes an access token from a valid refresh token', function () {
    $loginResponse = $this->postJson('/api/accounts/token/', [
        'username' => $this->username,
        'password' => $this->password,
    ]);

    $refreshToken = $loginResponse->json('refresh');

    $response = $this->postJson('/api/accounts/token/refresh/', [
        'refresh' => $refreshToken,
    ]);

    $response->assertOk()
        ->assertJsonStructure(['access', 'refresh']);

    // Verify new access token is valid
    $payload = DispatcharrAuthMiddleware::verifyToken($response->json('access'));
    expect($payload)->not->toBeNull()
        ->and($payload['playlist_id'])->toBe($this->playlist->id);
});

it('rejects an invalid refresh token', function () {
    $this->postJson('/api/accounts/token/refresh/', [
        'refresh' => 'garbage.token',
    ])->assertStatus(401);
});

it('rejects an access token used as refresh', function () {
    $loginResponse = $this->postJson('/api/accounts/token/', [
        'username' => $this->username,
        'password' => $this->password,
    ]);

    $this->postJson('/api/accounts/token/refresh/', [
        'refresh' => $loginResponse->json('access'),
    ])->assertStatus(401);
});

it('stops refreshing once the login no longer works', function (array $change) {
    $refreshToken = $this->postJson('/api/accounts/token/', [
        'username' => $this->username,
        'password' => $this->password,
    ])->json('refresh');

    PlaylistAuth::where('username', $this->username)->firstOrFail()->update($change);

    $this->postJson('/api/accounts/token/refresh/', ['refresh' => $refreshToken])
        ->assertStatus(401)
        ->assertJsonPath('detail', 'Token is invalid or expired');
})->with([
    'disabled' => [['enabled' => false]],
    'new password' => [['password' => 'changed-password']],
    'expired' => [['expires_at' => '2020-01-01 00:00:00']],
]);

it('refuses a refresh token that carries no login', function () {
    $refreshToken = DispatcharrAuthMiddleware::createToken([
        'playlist_id' => $this->playlist->id,
        'playlist_type' => Playlist::class,
        'user_id' => $this->user->id,
        'type' => 'refresh',
    ], 3600);

    $this->postJson('/api/accounts/token/refresh/', ['refresh' => $refreshToken])->assertStatus(401);
});

it('does not expose the login in the refresh token', function () {
    $refreshToken = $this->postJson('/api/accounts/token/', [
        'username' => $this->username,
        'password' => $this->password,
    ])->json('refresh');

    expect(json_encode(DispatcharrAuthMiddleware::verifyToken($refreshToken)))->not->toContain($this->username);
});

it('rejects a refresh token used as an access token', function () {
    $refreshToken = $this->postJson('/api/accounts/token/', [
        'username' => $this->username,
        'password' => $this->password,
    ])->json('refresh');

    $this->getJson('/api/channels/channels/', ['Authorization' => "Bearer {$refreshToken}"])
        ->assertStatus(401);
});

// ──────────────────────────────────────────────────────────────────────────────
// GET /api/channels/profiles/ — Profiles
// ──────────────────────────────────────────────────────────────────────────────

it('returns groups as profiles with channel IDs', function () {
    $group1 = Group::factory()->for($this->playlist)->for($this->user)->create(['name' => 'News', 'sort_order' => 1]);
    $group2 = Group::factory()->for($this->playlist)->for($this->user)->create(['name' => 'Sports', 'sort_order' => 2]);

    $ch1 = Channel::factory()->for($this->playlist)->for($this->user)->create([
        'group_id' => $group1->id,
        'enabled' => true,
        'is_vod' => false,
    ]);
    $ch2 = Channel::factory()->for($this->playlist)->for($this->user)->create([
        'group_id' => $group1->id,
        'enabled' => true,
        'is_vod' => false,
    ]);
    $ch3 = Channel::factory()->for($this->playlist)->for($this->user)->create([
        'group_id' => $group2->id,
        'enabled' => true,
        'is_vod' => false,
    ]);

    $accessToken = getAccessToken();

    $response = $this->getJson('/api/channels/profiles/', [
        'Authorization' => "Bearer {$accessToken}",
    ]);

    $response->assertOk()
        ->assertJsonCount(2);

    $profiles = $response->json();
    expect($profiles[0]['name'])->toBe('News')
        ->and($profiles[0]['channels'])->toContain($ch1->id, $ch2->id)
        ->and($profiles[1]['name'])->toBe('Sports')
        ->and($profiles[1]['channels'])->toContain($ch3->id);
});

it('excludes disabled channels and VOD from profiles', function () {
    $group = Group::factory()->for($this->playlist)->for($this->user)->create(['name' => 'Mixed']);

    Channel::factory()->for($this->playlist)->for($this->user)->create([
        'group_id' => $group->id,
        'enabled' => false,
        'is_vod' => false,
    ]);
    Channel::factory()->for($this->playlist)->for($this->user)->create([
        'group_id' => $group->id,
        'enabled' => true,
        'is_vod' => true,
    ]);

    $accessToken = getAccessToken();

    $this->getJson('/api/channels/profiles/', [
        'Authorization' => "Bearer {$accessToken}",
    ])->assertOk()->assertJsonCount(0);
});

it('rejects unauthenticated profile requests', function () {
    $this->getJson('/api/channels/profiles/')
        ->assertStatus(401);
});

it('returns profiles for a Custom Playlist with a custom group tag', function () {
    // CustomPlaylist groups are Spatie tags, not Group models (see #1713):
    // the enabled live channel is added to the playlist and tagged with a
    // custom group name through the same taggables mechanism the real
    // AddItemsToCustomPlaylist flow uses.
    $customPlaylist = CustomPlaylist::factory()->for($this->user)->create();
    $customUsername = 'dispatcharr_custom_'.fake()->word();
    $customPassword = fake()->password();
    $playlistAuth = PlaylistAuth::create([
        'name' => 'Custom Playlist Dispatcharr Auth',
        'username' => $customUsername,
        'password' => $customPassword,
        'enabled' => true,
        'user_id' => $this->user->id,
    ]);
    $playlistAuth->assignTo($customPlaylist);

    $channel = Channel::factory()->for($this->playlist)->for($this->user)->create([
        'enabled' => true,
        'is_vod' => false,
    ]);
    $customPlaylist->channels()->attach($channel->id);

    $tag = Tag::findOrCreate('My News', $customPlaylist->uuid);
    $customPlaylist->attachTag($tag);
    DB::table('taggables')->insert([
        'tag_id' => $tag->id,
        'taggable_id' => $channel->id,
        'taggable_type' => Channel::class,
    ]);

    $accessToken = test()->postJson('/api/accounts/token/', [
        'username' => $customUsername,
        'password' => $customPassword,
    ])->json('access');

    $response = $this->getJson('/api/channels/profiles/', [
        'Authorization' => "Bearer {$accessToken}",
    ]);

    $response->assertOk()->assertJsonCount(1);

    $profiles = $response->json();
    expect($profiles[0]['name'])->toBe('My News')
        ->and($profiles[0]['channels'])->toBe([$channel->id]);
});

it('returns profiles for an alias of a Custom Playlist with a custom group tag', function () {
    // #1740: a PlaylistAlias wrapping a CustomPlaylist fell through to the Group-model
    // branch (its own channels()/groupTags() already delegate to the effective
    // CustomPlaylist, same as the direct-access case above), calling whereHas('channels')
    // on a Spatie Tag, which has no such relation.
    $customPlaylist = CustomPlaylist::factory()->for($this->user)->create();
    $alias = PlaylistAlias::create([
        'name' => 'Custom Alias',
        'uuid' => fake()->uuid(),
        'user_id' => $this->user->id,
        'custom_playlist_id' => $customPlaylist->id,
    ]);

    $aliasUsername = 'dispatcharr_alias_'.fake()->word();
    $aliasPassword = fake()->password();
    $playlistAuth = PlaylistAuth::create([
        'name' => 'Custom Playlist Alias Dispatcharr Auth',
        'username' => $aliasUsername,
        'password' => $aliasPassword,
        'enabled' => true,
        'user_id' => $this->user->id,
    ]);
    $playlistAuth->assignTo($alias);

    $channel = Channel::factory()->for($this->playlist)->for($this->user)->create([
        'enabled' => true,
        'is_vod' => false,
    ]);
    $customPlaylist->channels()->attach($channel->id);

    $tag = Tag::findOrCreate('My News', $customPlaylist->uuid);
    $customPlaylist->attachTag($tag);
    DB::table('taggables')->insert([
        'tag_id' => $tag->id,
        'taggable_id' => $channel->id,
        'taggable_type' => Channel::class,
    ]);

    $accessToken = test()->postJson('/api/accounts/token/', [
        'username' => $aliasUsername,
        'password' => $aliasPassword,
    ])->json('access');

    $response = $this->getJson('/api/channels/profiles/', [
        'Authorization' => "Bearer {$accessToken}",
    ]);

    $response->assertOk()->assertJsonCount(1);

    $profiles = $response->json();
    expect($profiles[0]['name'])->toBe('My News')
        ->and($profiles[0]['channels'])->toBe([$channel->id]);
});

// ──────────────────────────────────────────────────────────────────────────────
// GET /api/channels/channels/ — Channels
// ──────────────────────────────────────────────────────────────────────────────

it('returns channels in dispatcharr format with stable uuid', function () {
    $group = Group::factory()->for($this->playlist)->for($this->user)->create();

    $channel = Channel::factory()->for($this->playlist)->for($this->user)->create([
        'group_id' => $group->id,
        'enabled' => true,
        'is_vod' => false,
        'name' => 'Test Channel',
        'channel' => 42,
        'source_id' => '393573',
    ]);

    $accessToken = getAccessToken();

    $response = $this->getJson('/api/channels/channels/?include_streams=true', [
        'Authorization' => "Bearer {$accessToken}",
    ]);

    $response->assertOk()->assertJsonCount(1);

    $data = $response->json(0);
    expect($data['id'])->toBe($channel->id)
        ->and($data['uuid'])->not->toBe($channel->uuid)
        ->and($data['uuid'])->toMatch('/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/')
        ->and($data['name'])->toBe('Test Channel')
        ->and($data['channel_number'])->toBe(42)
        ->and($data['tvc_guide_stationid'])->toBe('')
        ->and($data['streams'])->toBeArray()->toHaveCount(1)
        ->and($data['streams'][0]['id'])->toBe($channel->id)
        ->and($data['streams'][0]['stream_id'])->toBe(393573);
});

it('returns stable uuid that persists across requests', function () {
    $group = Group::factory()->for($this->playlist)->for($this->user)->create();

    $channel = Channel::factory()->for($this->playlist)->for($this->user)->create([
        'group_id' => $group->id,
        'enabled' => true,
        'is_vod' => false,
    ]);

    $accessToken = getAccessToken();

    $response1 = $this->getJson('/api/channels/channels/', [
        'Authorization' => "Bearer {$accessToken}",
    ]);
    $response2 = $this->getJson('/api/channels/channels/', [
        'Authorization' => "Bearer {$accessToken}",
    ]);

    expect($response1->json('0.uuid'))->not->toBeNull()->toBe($response2->json('0.uuid'));
});

it('includes stream_stats when probed', function () {
    $group = Group::factory()->for($this->playlist)->for($this->user)->create();

    Channel::factory()->for($this->playlist)->for($this->user)->create([
        'group_id' => $group->id,
        'enabled' => true,
        'is_vod' => false,
        'stream_stats' => [
            ['stream' => [
                'codec_type' => 'video',
                'codec_name' => 'h264',
                'width' => 1920,
                'height' => 1080,
                'avg_frame_rate' => '30/1',
                'bit_rate' => '5000000',
                'profile' => 'High',
                'level' => 41,
                'bits_per_raw_sample' => '8',
                'refs' => 4,
            ]],
            ['stream' => [
                'codec_type' => 'audio',
                'codec_name' => 'aac',
                'channels' => 2,
                'sample_rate' => '48000',
                'bit_rate' => '128000',
                'tags' => ['language' => 'eng'],
            ]],
        ],
    ]);

    $accessToken = getAccessToken();

    $response = $this->getJson('/api/channels/channels/?include_streams=true', [
        'Authorization' => "Bearer {$accessToken}",
    ]);

    $stats = $response->json('0.streams.0.stream_stats');
    expect($stats)->not->toBeNull()
        ->and($stats['resolution'])->toBe('1920x1080')
        ->and($stats['video_codec'])->toBe('h264')
        ->and($stats['video_ref_frames'])->toBe(4)
        ->and($stats['audio_codec'])->toBe('aac')
        ->and($stats['audio_language'])->toBe('eng');
});

it('excludes streams when include_streams is false', function () {
    $group = Group::factory()->for($this->playlist)->for($this->user)->create();

    Channel::factory()->for($this->playlist)->for($this->user)->create([
        'group_id' => $group->id,
        'enabled' => true,
        'is_vod' => false,
    ]);

    $accessToken = getAccessToken();

    $response = $this->getJson('/api/channels/channels/', [
        'Authorization' => "Bearer {$accessToken}",
    ]);

    $response->assertOk();
    expect($response->json('0'))->not->toHaveKey('streams');
});

it('excludes disabled and VOD channels', function () {
    $group = Group::factory()->for($this->playlist)->for($this->user)->create();

    Channel::factory()->for($this->playlist)->for($this->user)->create([
        'group_id' => $group->id,
        'enabled' => true,
        'is_vod' => false,
        'name' => 'Live Channel',
    ]);
    Channel::factory()->for($this->playlist)->for($this->user)->create([
        'group_id' => $group->id,
        'enabled' => false,
        'is_vod' => false,
    ]);
    Channel::factory()->for($this->playlist)->for($this->user)->create([
        'group_id' => $group->id,
        'enabled' => true,
        'is_vod' => true,
    ]);

    $accessToken = getAccessToken();

    $response = $this->getJson('/api/channels/channels/?include_streams=true', [
        'Authorization' => "Bearer {$accessToken}",
    ]);

    $response->assertOk()->assertJsonCount(1);
    expect($response->json('0.name'))->toBe('Live Channel');
});

it('returns X-Total-Count header for pagination', function () {
    $group = Group::factory()->for($this->playlist)->for($this->user)->create();

    Channel::factory()->count(5)->for($this->playlist)->for($this->user)->create([
        'group_id' => $group->id,
        'enabled' => true,
        'is_vod' => false,
    ]);

    $accessToken = getAccessToken();

    $response = $this->getJson('/api/channels/channels/?limit=2', [
        'Authorization' => "Bearer {$accessToken}",
    ]);

    $response->assertOk()
        ->assertJsonCount(2)
        ->assertHeader('X-Total-Count', '5');
});

it('paginates with offset parameter', function () {
    $group = Group::factory()->for($this->playlist)->for($this->user)->create();

    Channel::factory()->count(5)->for($this->playlist)->for($this->user)->create([
        'group_id' => $group->id,
        'enabled' => true,
        'is_vod' => false,
        'channel' => 1,
    ]);

    $accessToken = getAccessToken();

    $page1 = $this->getJson('/api/channels/channels/?limit=2&offset=0', [
        'Authorization' => "Bearer {$accessToken}",
    ]);
    $page2 = $this->getJson('/api/channels/channels/?limit=2&offset=2', [
        'Authorization' => "Bearer {$accessToken}",
    ]);

    $page1->assertJsonCount(2);
    $page2->assertJsonCount(2);

    // IDs should not overlap between pages
    $ids1 = collect($page1->json())->pluck('id');
    $ids2 = collect($page2->json())->pluck('id');
    expect($ids1->intersect($ids2))->toBeEmpty();
});

// ──────────────────────────────────────────────────────────────────────────────
// GET /proxy/ts/stream/{uuid} — Proxy Stream
// ──────────────────────────────────────────────────────────────────────────────

it('redirects to stream URL with a valid dispatcharr uuid', function () {
    $group = Group::factory()->for($this->playlist)->for($this->user)->create();

    $channel = Channel::factory()->for($this->playlist)->for($this->user)->create([
        'group_id' => $group->id,
        'enabled' => true,
        'is_vod' => false,
        'url' => 'http://provider.example.com/live/stream/123.ts',
    ]);

    $response = $this->get(dispatcharrStreamUrl($channel));

    $response->assertRedirect('http://provider.example.com/live/stream/123.ts');
});

it('streams through the playlist of the login the channel was listed to', function () {
    config()->set('proxy.m3u_proxy_host', 'http://test-proxy.example');
    config()->set('proxy.m3u_proxy_port', null);
    Http::fake(['*/streams*' => Http::response(['stream_id' => 'den1'], 200)]);
    $this->user->update(['permissions' => ['use_proxy']]);

    $channel = Channel::factory()->for($this->playlist)->for($this->user)->create([
        'enabled' => true,
        'is_vod' => false,
        'url' => 'http://provider.example.com/live/stream/123.ts',
    ]);
    $custom = CustomPlaylist::factory()->for($this->user)->create(['enable_proxy' => true]);
    $custom->channels()->attach($channel);
    $auth = PlaylistAuth::create(['name' => 'Den', 'username' => 'den', 'password' => 'secret', 'enabled' => true, 'user_id' => $this->user->id]);
    $custom->playlistAuths()->attach($auth);

    $this->get(dispatcharrStreamUrl($channel))->assertRedirect('http://provider.example.com/live/stream/123.ts');

    $response = $this->get(dispatcharrStreamUrl($channel, 'den', 'secret'))->assertRedirect();
    expect($response->headers->get('Location'))->toContain('den1')->toContain('username=den');
    Http::assertSent(fn ($request) => str_contains($request->url(), '/streams')
        && ($request['metadata']['playlist_auth_id'] ?? null) == $auth->id);

    $url = dispatcharrStreamUrl($channel, 'den', 'secret');
    $custom->channels()->detach($channel);
    $this->get($url)->assertNotFound();
});

it('stops streaming and listing once the login no longer works', function (array $change) {
    $channel = Channel::factory()->for($this->playlist)->for($this->user)->create([
        'enabled' => true,
        'is_vod' => false,
        'url' => 'http://provider.example.com/live/stream/123.ts',
    ]);
    $url = dispatcharrStreamUrl($channel);
    $headers = ['Authorization' => 'Bearer '.getAccessToken()];
    $this->get($url)->assertRedirect();
    $this->getJson('/api/channels/channels/', $headers)->assertOk();

    PlaylistAuth::where('username', $this->username)->firstOrFail()->update($change);

    $this->get($url)->assertNotFound()->assertExactJson(['error' => 'Channel not found']);
    $this->getJson('/api/channels/channels/', $headers)->assertUnauthorized();
})->with([
    'disabled' => [['enabled' => false]],
    'new password' => [['password' => 'changed-password']],
    'expired' => [['expires_at' => '2020-01-01 00:00:00']],
]);

it('streams for default and alias logins while they work', function () {
    $channel = Channel::factory()->for($this->playlist)->for($this->user)->create([
        'enabled' => true,
        'is_vod' => false,
        'url' => 'http://provider.example.com/live/stream/123.ts',
    ]);
    $alias = PlaylistAlias::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'name' => 'Alias',
        'uuid' => fake()->uuid(),
        'username' => 'alias',
        'password' => 'secret',
    ]);

    $default = dispatcharrStreamUrl($channel, $this->user->name, $this->playlist->uuid);
    $aliased = dispatcharrStreamUrl($channel, 'alias', 'secret');
    expect($default)->not->toBe($aliased);
    $this->get($default)->assertRedirect();
    $this->get($aliased)->assertRedirect();

    $this->playlist->updateQuietly(['default_auth_mode' => 'disabled']);
    $alias->updateQuietly(['expires_at' => '2020-01-01 00:00:00']);

    $this->get($default)->assertNotFound();
    $this->get($aliased)->assertNotFound();
});

it('does not stream a channel by its own uuid', function () {
    $channel = Channel::factory()->for($this->playlist)->for($this->user)->create(['enabled' => true, 'is_vod' => false]);

    $this->getJson("/proxy/ts/stream/{$channel->uuid}")->assertNotFound();
});

it('gives the stream ids the Rust app gives', function () {
    config()->set('app.key', str_repeat('k', 32));

    $login = [$this->playlist, 'playlist_auth', 'den', 'secret', 7];

    expect(app(DispatcharrLoginService::class)->streamId($login, 42))->toBe('1ff06db7-b57d-ec4f-4d6d-545f57f0f901');
});

it('returns 404 for non-existent dispatcharr uuid', function () {
    $this->getJson('/proxy/ts/stream/00000000-0000-0000-0000-000000000000')
        ->assertStatus(404);
});

it('returns 404 for disabled channel uuid', function () {
    $group = Group::factory()->for($this->playlist)->for($this->user)->create();

    $channel = Channel::factory()->for($this->playlist)->for($this->user)->create([
        'group_id' => $group->id,
        'enabled' => true,
        'is_vod' => false,
    ]);
    $url = dispatcharrStreamUrl($channel);
    $channel->updateQuietly(['enabled' => false]);

    $this->getJson($url)
        ->assertStatus(404);
});

// ──────────────────────────────────────────────────────────────────────────────
// GET /api/vod/movies/{streamId}/ — VOD Movie Detail
// ──────────────────────────────────────────────────────────────────────────────

it('returns VOD movie detail with uuid', function () {
    $group = Group::factory()->for($this->playlist)->for($this->user)->create();

    $channel = Channel::factory()->for($this->playlist)->for($this->user)->create([
        'group_id' => $group->id,
        'enabled' => true,
        'is_vod' => true,
        'source_id' => '12345',
    ]);

    $accessToken = getAccessToken();

    $response = $this->getJson('/api/vod/movies/12345/', [
        'Authorization' => "Bearer {$accessToken}",
    ]);

    $response->assertOk()
        ->assertJsonPath('id', $channel->id);
    $this->get('/proxy/ts/stream/'.$response->json('uuid'))->assertRedirect();
});

it('resolves by internal id instead of a colliding provider source_id', function () {
    // Movie Alpha's internal id equals Movie Beta's provider source_id -
    // requesting Beta's own stream_id must resolve Beta, not Alpha (#1714).
    $group = Group::factory()->for($this->playlist)->for($this->user)->create();

    $alpha = Channel::factory()->for($this->playlist)->for($this->user)->create([
        'group_id' => $group->id,
        'enabled' => true,
        'is_vod' => true,
        'source_id' => '2',
        'name' => 'Movie Alpha',
    ]);
    $beta = Channel::factory()->for($this->playlist)->for($this->user)->create([
        'group_id' => $group->id,
        'enabled' => true,
        'is_vod' => true,
        'source_id' => '90002',
        'name' => 'Movie Beta',
    ]);

    expect($beta->id)->toBe($alpha->id + 1);

    $accessToken = getAccessToken();

    $this->getJson("/api/vod/movies/{$beta->id}/", [
        'Authorization' => "Bearer {$accessToken}",
    ])->assertOk()->assertJsonPath('id', $beta->id);

    $this->getJson("/api/vod/movies/{$beta->id}/providers/", [
        'Authorization' => "Bearer {$accessToken}",
    ])->assertOk()->assertJsonPath('0.stream_id', 90002)->assertJsonPath('0.name', 'Movie Beta');
});

it('returns 404 for non-existent VOD movie', function () {
    $accessToken = getAccessToken();

    $this->getJson('/api/vod/movies/99999/', [
        'Authorization' => "Bearer {$accessToken}",
    ])->assertStatus(404);
});

// ──────────────────────────────────────────────────────────────────────────────
// GET /api/vod/movies/{streamId}/providers/ — VOD Movie Providers
// ──────────────────────────────────────────────────────────────────────────────

it('returns VOD movie providers', function () {
    $group = Group::factory()->for($this->playlist)->for($this->user)->create();

    $channel = Channel::factory()->for($this->playlist)->for($this->user)->create([
        'group_id' => $group->id,
        'enabled' => true,
        'is_vod' => true,
        'source_id' => '12345',
        'name' => 'Test Movie',
    ]);

    $accessToken = getAccessToken();

    $response = $this->getJson('/api/vod/movies/12345/providers/', [
        'Authorization' => "Bearer {$accessToken}",
    ]);

    $response->assertOk()
        ->assertJsonCount(1);

    $provider = $response->json(0);
    expect($provider['id'])->toBe($channel->id)
        ->and($provider['stream_id'])->toBe(12345)
        ->and($provider['name'])->toBe('Test Movie');
});

it('returns empty array for non-existent VOD providers', function () {
    $accessToken = getAccessToken();

    $this->getJson('/api/vod/movies/99999/providers/', [
        'Authorization' => "Bearer {$accessToken}",
    ])->assertOk()->assertJsonCount(0);
});

// ──────────────────────────────────────────────────────────────────────────────
// Auto-generation of uuid
// ──────────────────────────────────────────────────────────────────────────────

it('auto-generates uuid on channel creation', function () {
    $group = Group::factory()->for($this->playlist)->for($this->user)->create();

    $channel = Channel::factory()->for($this->playlist)->for($this->user)->create([
        'group_id' => $group->id,
        'uuid' => null,
    ]);

    expect($channel->uuid)->not->toBeNull()
        ->and($channel->uuid)->toMatch('/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/');
});

it('preserves explicitly set uuid', function () {
    $group = Group::factory()->for($this->playlist)->for($this->user)->create();
    $customUuid = 'aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee';

    $channel = Channel::factory()->for($this->playlist)->for($this->user)->create([
        'group_id' => $group->id,
        'uuid' => $customUuid,
    ]);

    expect($channel->uuid)->toBe($customUuid);
});

// ──────────────────────────────────────────────────────────────────────────────
// Helper
// ──────────────────────────────────────────────────────────────────────────────

function dispatcharrStreamUrl(Channel $channel, ?string $username = null, ?string $password = null): string
{
    $access = test()->postJson('/api/accounts/token/', [
        'username' => $username ?? test()->username,
        'password' => $password ?? test()->password,
    ])->json('access');
    $channels = test()->getJson('/api/channels/channels/', ['Authorization' => "Bearer {$access}"])->json();

    return '/proxy/ts/stream/'.collect($channels)->firstWhere('id', $channel->id)['uuid'];
}

function getAccessToken(): string
{
    return test()->postJson('/api/accounts/token/', [
        'username' => test()->username,
        'password' => test()->password,
    ])->json('access');
}
