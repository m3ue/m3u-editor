<?php

use App\Models\Channel;
use App\Models\ChannelFailover;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\PlaylistAuth;
use App\Models\User;
use Illuminate\Database\Schema\Blueprint;
use Illuminate\Http\Client\Request;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Http;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();
    $this->user = User::factory()->create(['name' => 'identity-owner']);
    $this->playlist = Playlist::factory()->for($this->user)->create(['enable_proxy' => false]);
    $group = Group::factory()->for($this->playlist)->for($this->user)->create();
    $fixture = Channel::factory()->for($this->playlist)->for($this->user)->for($group);
    $this->channel = $fixture->create([
        'title' => 'Synthetic One', 'source_id' => 'one', 'enabled' => true, 'is_vod' => false,
        'enable_proxy' => false, 'url' => 'http://streams.example.test/original.ts',
    ]);
    $this->control = $fixture->create([
        'title' => 'Synthetic Control', 'source_id' => 'control', 'enabled' => true, 'is_vod' => false,
        'enable_proxy' => false, 'url' => 'http://streams.example.test/control.ts',
    ]);
    $this->credentials = ['username' => $this->user->name, 'password' => $this->playlist->uuid];
    $this->listLive = fn (array $credentials, bool $optIn = true): array => $this->getJson(route('xtream.api.player', [
        ...$credentials, 'action' => 'get_live_streams', ...($optIn ? ['m3u_editor_live_identity' => '1'] : []),
    ]))->assertOk()->json();
    $this->openLive = fn (array $credentials, string $identity, array $query = []) => $this->get('/live-identity/v1/'.rawurlencode($credentials['username']).'/'.rawurlencode($credentials['password']).'/'.$identity.($query ? '?'.http_build_query($query) : ''));
});

it('rejects a replaced live channel without affecting the control or legacy lookup', function () {
    $legacy = ($this->listLive)($this->credentials, false);
    $listed = collect(($this->listLive)($this->credentials))->keyBy('stream_id');
    $saved = $listed[$this->channel->id]['m3u_editor_live_identity'] ?? null;
    expect($saved)->toBeString()->not->toBeEmpty();
    $control = $listed[$this->control->id]['m3u_editor_live_identity'];
    ($this->openLive)($this->credentials, $saved)->assertRedirect('http://streams.example.test/original.ts');

    $original = (array) DB::table('channels')->where('id', $this->channel->id)->first();
    DB::table('channels')->where('id', $this->channel->id)->delete();
    DB::table('channels')->insert(array_replace($original, ['url' => 'http://streams.example.test/replacement.ts']));

    expect(($this->listLive)($this->credentials, false))->toBe($legacy);
    ($this->openLive)($this->credentials, $saved)->assertNotFound();
    ($this->openLive)($this->credentials, $control)->assertRedirect('http://streams.example.test/control.ts');
    $this->get('/live/'.$this->user->name.'/'.$this->playlist->uuid.'/'.$this->channel->id.'.ts')
        ->assertRedirect('http://streams.example.test/replacement.ts');
    $replacement = collect(($this->listLive)($this->credentials))->firstWhere('stream_id', $this->channel->id);
    expect($replacement['m3u_editor_live_identity'])->not->toBe($saved);
    ($this->openLive)($this->credentials, $replacement['m3u_editor_live_identity'])->assertRedirect('http://streams.example.test/replacement.ts');
    Http::assertNothingSent();
});

it('allows listed references through the bundled Xtream-only listener', function () {
    $reference = collect(($this->listLive)($this->credentials))->firstWhere('stream_id', $this->channel->id)['m3u_editor_live_identity'];
    $path = route('xtream.stream.live.identity', [...$this->credentials, 'reference' => $reference], absolute: false);
    $template = file_get_contents(base_path('docker/8.4/nginx/xtream.conf'));

    expect(preg_match('~^\h*location \~ "(\^/live-identity/[^"\n]+)" \{(.*?)^\h*\}~ms', $template, $location))->toBe(1);
    expect($path)->toMatch('~'.$location[1].'~D');
    expect($location[2])->toContain('proxy_pass http://127.0.0.1:${APP_PORT};', 'proxy_set_header X-Xtream-Request true;');
});

it('keeps a reference across edits and a numeric ID change but not an ambiguous reimport', function () {
    $identityForChannel = fn () => collect(($this->listLive)($this->credentials))->firstWhere('stream_id', $this->channel->id)['m3u_editor_live_identity'];
    $saved = $identityForChannel();
    $this->channel->update(['title_custom' => 'Renamed', 'url_custom' => 'http://streams.example.test/verified-edit.ts']);
    $previousId = $this->channel->id;
    $this->channel->id += 100;
    DB::table('channels')->where('id', $previousId)->update(['id' => $this->channel->id]);

    expect($identityForChannel())->toBe($saved);
    ($this->openLive)($this->credentials, $saved)->assertRedirect('http://streams.example.test/verified-edit.ts');

    $row = (array) DB::table('channels')->where('id', $this->channel->id)->first();
    unset($row['id'], $row['uuid'], $row['xtream_live_id']);
    $row['url'] = 'http://streams.example.test/unverified-provider-change.ts';
    Channel::upsert([$row], uniqueBy: ['source_id', 'playlist_id', 'is_vod'], update: ['url']);
    expect(DB::table('channels')->where('id', $this->channel->id)->value('url'))->toBe($row['url']);
    ($this->openLive)($this->credentials, $saved)->assertNotFound();
    expect($identityForChannel())->not->toBe($saved);
    $row['url'] = 'http://streams.example.test/original.ts';
    Channel::upsert([$row], uniqueBy: ['source_id', 'playlist_id', 'is_vod'], update: ['url']);
    ($this->openLive)($this->credentials, $saved)->assertNotFound();
});

it('binds references to the authenticated playlist account, not just shared channel access', function () {
    $credentials = ['username' => 'fixture-guest', 'password' => 'fixture-password'];
    $auth = PlaylistAuth::create([...$credentials, 'name' => 'Fixture Guest', 'enabled' => true, 'user_id' => $this->user->id]);
    $this->playlist->playlistAuths()->attach($auth);

    $ownerIdentity = collect(($this->listLive)($this->credentials))->firstWhere('stream_id', $this->channel->id)['m3u_editor_live_identity'];
    $guestIdentity = collect(($this->listLive)($credentials))->firstWhere('stream_id', $this->channel->id)['m3u_editor_live_identity'];
    expect($guestIdentity)->not->toBe($ownerIdentity);
    ($this->openLive)($credentials, $guestIdentity)->assertRedirect('http://streams.example.test/original.ts');
    ($this->openLive)($credentials, $ownerIdentity)->assertNotFound();
    ($this->openLive)($this->credentials, $guestIdentity)->assertNotFound();
    ($this->openLive)([...$credentials, 'password' => 'invalid'], $guestIdentity)->assertNotFound();

    $other = Playlist::factory()->for(User::factory())->create();
    ($this->openLive)(['username' => $other->user->name, 'password' => $other->uuid], $ownerIdentity)->assertNotFound();
    $auth->update(['enabled' => false]);
    ($this->openLive)($credentials, $guestIdentity)->assertNotFound();
    $this->playlist->update(['xapi_enabled' => false]);
    ($this->openLive)($this->credentials, $ownerIdentity)->assertNotFound();
    $this->playlist->update(['xapi_enabled' => true]);
    $this->channel->update(['enabled' => false]);
    ($this->openLive)($this->credentials, $ownerIdentity)->assertNotFound();
    ($this->openLive)($this->credentials, (string) $this->channel->id)->assertNotFound();
});

it('passes the verified source to the proxy without numeric pool reuse or failovers', function () {
    $this->user->update(['permissions' => ['use_proxy']]);
    $this->playlist->update(['enable_proxy' => true, 'available_streams' => 0]);
    ChannelFailover::create(['channel_id' => $this->channel->id, 'channel_failover_id' => $this->control->id, 'user_id' => $this->user->id]);
    config()->set([
        'proxy.m3u_proxy_host' => 'http://proxy.example.test',
        'proxy.m3u_proxy_public_url' => 'http://proxy.example.test',
        'proxy.m3u_resolver_url' => 'http://editor.example.test',
    ]);
    $saved = collect(($this->listLive)($this->credentials))->firstWhere('stream_id', $this->channel->id)['m3u_editor_live_identity'];
    $this->channel->update(['url_custom' => 'http://streams.example.test/verified-edit.ts']);

    Http::fake(['http://proxy.example.test:8085/streams' => function (Request $request) use ($saved) {
        expect($request->method())->toBe('POST')
            ->and($request['url'])->toBe('http://streams.example.test/verified-edit.ts#m3u-editor-live-v1-'.hash('sha256', $saved))
            ->and($request['metadata']['bound_live_source'])->toBe('true')
            ->and($request->data())->not->toHaveKeys(['failover_urls', 'failover_resolver_url']);

        return Http::response(['stream_id' => 'verified-stream']);
    }]);
    $response = ($this->openLive)($this->credentials, $saved)->assertRedirect();
    expect($response->headers->get('Location'))->toContain('verified-stream');
    expect($response->headers->get('Cache-Control'))->toContain('no-store');

    $this->channel->update(['url' => 'http://streams.example.test/wrong.ts']);
    ($this->openLive)($this->credentials, $saved)->assertNotFound();
    Http::assertSentCount(1);
});

it('assigns new identities to existing live rows on upgrade and persists them across connections', function () {
    $connection = DB::getDefaultConnection();
    $database = tempnam(sys_get_temp_dir(), 'xtream-live-upgrade-');
    expect($database)->toBeString();
    config()->set('database.connections.xtream_upgrade', ['driver' => 'sqlite', 'database' => $database]);

    try {
        DB::setDefaultConnection('xtream_upgrade');
        DB::connection()->getSchemaBuilder()->create('channels', function (Blueprint $table): void {
            $table->id();
            $table->boolean('is_vod');
            $table->string('url');
            $table->string('source_id');
            foreach (['playlist_id', 'custom_playlist_id', 'user_id', 'network_id', 'aio_integration_id'] as $column) {
                $table->unsignedBigInteger($column)->nullable();
            }
        });
        DB::table('channels')->insert([
            ['id' => 1, 'is_vod' => false, 'source_id' => 'legacy-one', 'url' => 'http://streams.example.test/legacy.ts'],
            ['id' => 2, 'is_vod' => false, 'source_id' => 'legacy-two', 'url' => 'http://streams.example.test/other.ts'],
            ['id' => 3, 'is_vod' => true, 'source_id' => 'legacy-vod', 'url' => 'http://streams.example.test/movie.mp4'],
        ]);
        $migration = require database_path('migrations/2026_12_29_180001_add_xtream_live_identity_to_channels.php');
        $migration->up();
        $ids = DB::table('channels')->orderBy('id')->pluck('xtream_live_id')->all();
        expect($ids[0])->toMatch('/^[0-9a-f]{32}$/')->not->toBe($ids[1]);
        expect($ids[1])->toMatch('/^[0-9a-f]{32}$/');
        expect($ids[2])->toBeNull();

        DB::purge('xtream_upgrade');
        expect(DB::table('channels')->orderBy('id')->pluck('xtream_live_id')->all())->toBe($ids);
        expect(DB::table('channels')->where('id', 1)->value('url'))->toBe('http://streams.example.test/legacy.ts');
    } finally {
        DB::purge('xtream_upgrade');
        DB::setDefaultConnection($connection);
        unlink($database);
    }
});
