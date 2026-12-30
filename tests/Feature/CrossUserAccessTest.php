<?php

/**
 * A signed-in user, or someone with only a playlist login, must not reach another user's
 * channels, playlists or logins by sending an id the page never offered them.
 */

use App\Filament\Resources\Channels\Pages\ListChannels;
use App\Filament\Resources\CustomPlaylists\Pages\EditCustomPlaylist;
use App\Filament\Resources\CustomPlaylists\RelationManagers\ChannelsRelationManager;
use App\Filament\Resources\CustomPlaylists\RelationManagers\SeriesRelationManager;
use App\Filament\Resources\CustomPlaylists\RelationManagers\VodRelationManager;
use App\Filament\Resources\PlaylistAuths\Pages\ListPlaylistAuths;
use App\Filament\Resources\Playlists\Pages\EditPlaylist;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\Episode;
use App\Models\Playlist;
use App\Models\PlaylistAuth;
use App\Models\Series;
use App\Models\User;
use App\Models\ViewerWatchProgress;
use App\Services\M3uProxyService;
use Filament\Actions\Testing\TestAction;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Queue;
use Illuminate\Testing\TestResponse;
use Livewire\Livewire;

uses(RefreshDatabase::class);

beforeEach(function () {
    Bus::fake();
    Queue::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->createQuietly();
    $this->other = User::factory()->create();
    $this->otherPlaylist = Playlist::factory()->for($this->other)->createQuietly();

    $this->actingAs($this->user);
});

function crossUserChannel(Playlist $playlist, array $attributes = []): Channel
{
    return Channel::factory()->for($playlist)->createQuietly([
        'user_id' => $playlist->user_id,
        'url' => 'http://provider.test/live/provider-user/provider-pass/1.ts',
        'group_id' => null,
        ...$attributes,
    ]);
}

function crossUserLogin(User $user, Playlist $playlist, string $name = 'viewer'): PlaylistAuth
{
    $auth = PlaylistAuth::create([
        'name' => $name, 'username' => $name, 'password' => 'secret', 'enabled' => true, 'user_id' => $user->id,
    ]);
    $auth->assignTo($playlist);

    return $auth;
}

function crossUserSaveProgress(string $type, int $id, array $extra = []): TestResponse
{
    return test()->postJson(route('xtream.api.player'), [
        'username' => 'viewer', 'password' => 'secret', 'action' => 'update_progress',
        'content_type' => $type, 'stream_id' => $id, 'position_seconds' => 60, 'duration_seconds' => 600, ...$extra,
    ]);
}

// ── Custom playlists (GHSA-9rjv-m8rr-9qvm) ───────────────────────────────────

it('attaches only the user\'s own items to a custom playlist', function (string $manager, string $relation, Closure $item) {
    $custom = CustomPlaylist::factory()->for($this->user)->createQuietly();
    $own = $item($this->playlist);
    $foreign = $item($this->otherPlaylist);
    $page = fn () => Livewire::test($manager, ['ownerRecord' => $custom, 'pageClass' => EditCustomPlaylist::class]);

    $page()->callAction(TestAction::make('attach')->table(), ['recordId' => $foreign->id]);
    expect($custom->{$relation}()->count())->toBe(0);

    $page()->callAction(TestAction::make('attach')->table(), ['recordId' => $own->id])->assertHasNoFormErrors();
    expect($custom->{$relation}()->pluck("{$own->getTable()}.id")->all())->toBe([$own->id]);
})->with([
    'channels' => [ChannelsRelationManager::class, 'channels', fn (Playlist $playlist) => crossUserChannel($playlist)],
    'vod' => [VodRelationManager::class, 'channels', fn (Playlist $playlist) => crossUserChannel($playlist, ['is_vod' => true])],
    'series' => [SeriesRelationManager::class, 'series', fn (Playlist $playlist) => Series::factory()->for($playlist)->createQuietly(['user_id' => $playlist->user_id, 'category_id' => null])],
]);

it('does not save an inline edit to another user\'s channel', function () {
    $custom = CustomPlaylist::factory()->for($this->user)->createQuietly();
    $own = crossUserChannel($this->playlist, ['enabled' => true]);
    $foreign = crossUserChannel($this->otherPlaylist, ['enabled' => true]);
    $custom->channels()->attach([$own->id, $foreign->id]);
    $page = fn () => Livewire::test(ChannelsRelationManager::class, ['ownerRecord' => $custom, 'pageClass' => EditCustomPlaylist::class]);

    $page()->call('updateTableColumnState', 'enabled', (string) $foreign->id, false);
    $page()->call('updateTableColumnState', 'enabled', (string) $own->id, false);

    expect($foreign->fresh()->enabled)->toBeTrue()
        ->and($own->fresh()->enabled)->toBeFalse();
});

// ── Playlist logins (GHSA-76fp-fchw-q9gj) ────────────────────────────────────

it('never assigns a login to another user\'s playlist', function () {
    $auth = crossUserLogin($this->user, $this->playlist);
    $foreign = Playlist::class.'|'.$this->otherPlaylist->id;

    $page = Livewire::test(ListPlaylistAuths::class)
        ->mountAction(TestAction::make('edit')->table($auth))
        ->fillForm(['assigned_playlist' => $foreign]);
    expect($auth->fresh()->getAssignedModel()->is($this->playlist))->toBeTrue();

    $page->callMountedAction()->assertHasFormErrors(['assigned_playlist']);
    expect($auth->fresh()->getAssignedModel()->is($this->playlist))->toBeTrue();
});

it('moves and clears a login\'s assignment on save', function () {
    $auth = crossUserLogin($this->user, $this->playlist);
    $second = Playlist::factory()->for($this->user)->createQuietly();
    $save = fn (?string $picked) => Livewire::test(ListPlaylistAuths::class)
        ->callAction(TestAction::make('edit')->table($auth), ['assigned_playlist' => $picked])
        ->assertHasNoFormErrors();

    $save(Playlist::class.'|'.$second->id);
    expect($auth->fresh()->getAssignedModel()->is($second))->toBeTrue();

    $save(null);
    expect($auth->fresh()->isAssigned())->toBeFalse();
});

it('assigns only the user\'s own logins from the playlist form', function () {
    $current = crossUserLogin($this->user, $this->playlist, 'current');
    $free = PlaylistAuth::create(['name' => 'free', 'username' => 'free', 'password' => 'secret', 'enabled' => true, 'user_id' => $this->user->id]);
    $foreign = crossUserLogin($this->other, $this->otherPlaylist, 'foreign');
    $this->playlist->updateQuietly(['user_agent' => 'M3U Editor', 'sync_interval' => '0 0 * * *']);

    Livewire::test(EditPlaylist::class, ['record' => $this->playlist->getRouteKey()])
        ->fillForm(['assigned_auth_ids' => [$foreign->id]])
        ->call('save');
    expect($foreign->fresh()->getAssignedModel()->is($this->otherPlaylist))->toBeTrue();

    PlaylistAuth::syncAssignments($this->playlist, [$foreign->id, $current->id]);
    expect($foreign->fresh()->getAssignedModel()->is($this->otherPlaylist))->toBeTrue();

    Livewire::test(EditPlaylist::class, ['record' => $this->playlist->getRouteKey()])
        ->fillForm(['assigned_auth_ids' => [$free->id]])
        ->call('save')
        ->assertHasNoFormErrors();
    expect($this->playlist->playlistAuths()->pluck('playlist_auths.id')->all())->toBe([$free->id]);
});

// ── Channel pickers (GHSA-m29h-fq86-42wx) ────────────────────────────────────

it('does not name another user\'s channel in the failover picker', function () {
    $own = crossUserChannel($this->playlist, ['title' => 'My channel']);
    $foreign = crossUserChannel($this->otherPlaylist, ['title' => 'Foreign channel']);

    Livewire::test(ListChannels::class)
        ->mountAction(TestAction::make('edit')->table($own))
        ->fillForm(['failovers' => [['channel_failover_id' => $foreign->id]]])
        ->assertDontSee('Foreign channel');

    expect(Channel::findViewable($foreign->id))->toBeNull()
        ->and(Channel::findViewable($own->id)?->is($own))->toBeTrue();
});

// ── Watch progress (GHSA-cm82-9h7p-m778) ─────────────────────────────────────

it('returns saved progress without the channel or its provider login', function () {
    crossUserLogin($this->user, $this->playlist);
    $movie = crossUserChannel($this->playlist, ['is_vod' => true, 'tmdb_id' => 550]);

    $response = crossUserSaveProgress('vod', $movie->id)->assertOk()->assertJsonPath('tmdb_id', 550);

    expect($response->json())->not->toHaveKey('channel')
        ->and($response->getContent())->not->toContain('provider-pass');
});

it('refuses progress for an item outside the login\'s playlist', function () {
    crossUserLogin($this->user, $this->playlist);
    $channel = crossUserChannel($this->otherPlaylist);
    $series = Series::factory()->for($this->otherPlaylist)->createQuietly(['user_id' => $this->other->id, 'category_id' => null]);
    $episode = Episode::factory()->for($series)->createQuietly(['user_id' => $this->other->id, 'playlist_id' => $this->otherPlaylist->id]);

    foreach (['vod', 'live'] as $type) {
        crossUserSaveProgress($type, $channel->id)->assertNotFound();
    }
    crossUserSaveProgress('episode', $episode->id)->assertNotFound();

    expect(ViewerWatchProgress::count())->toBe(0);
});

it('saves episode progress for the login\'s own playlist, and for an episode that is gone', function () {
    crossUserLogin($this->user, $this->playlist);
    $series = Series::factory()->for($this->playlist)->createQuietly(['user_id' => $this->user->id, 'category_id' => null]);
    $episode = Episode::factory()->for($series)->createQuietly(['user_id' => $this->user->id, 'playlist_id' => $this->playlist->id]);

    crossUserSaveProgress('episode', $episode->id)->assertOk()->assertJsonMissingPath('episode');
    crossUserSaveProgress('episode', 999999)->assertOk();
});

it('refuses another user\'s item in the in-app player\'s progress', function () {
    $channel = crossUserChannel($this->otherPlaylist, ['is_vod' => true]);

    $this->postJson(route('watch-progress.update'), [
        'content_type' => 'vod', 'stream_id' => $channel->id, 'playlist_id' => $this->playlist->id, 'position_seconds' => 60,
    ])->assertNotFound();

    expect(ViewerWatchProgress::count())->toBe(0);
});

// ── Stream list (GHSA-q52h-mfg2-rpcm) ────────────────────────────────────────

it('keeps the proxy token out of the stream list', function () {
    config(['proxy.m3u_proxy_host' => 'http://proxy.test', 'proxy.m3u_proxy_token' => 'shared-token']);
    Http::fake(['*/streams' => Http::response(['streams' => [[
        'stream_id' => 's1',
        'metadata' => ['playlist_uuid' => $this->playlist->uuid],
        'failover_resolver_url' => 'http://editor.test/api/m3u-proxy/failover-resolver?api_token=shared-token',
    ]]])]);

    $result = app(M3uProxyService::class)->fetchActiveStreams();

    expect($result['streams'])->toHaveCount(1)
        ->and($result['streams'][0]['failover_resolver_url'])->toBe('http://editor.test/api/m3u-proxy/failover-resolver')
        ->and(json_encode($result))->not->toContain('shared-token');
});

// ── The old playlist viewer ──────────────────────────────────────────────────

it('sends old playlist viewer links to M3U TV', function () {
    $this->get("/playlist/v/{$this->playlist->uuid}")->assertRedirect('/m3u-tv/');
    $this->get("/playlist/v/{$this->playlist->uuid}/live/channels")->assertRedirect('/m3u-tv/');
});
