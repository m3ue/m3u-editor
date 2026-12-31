<?php

/**
 * A signed-in user, or someone with only a playlist login, must not reach another user's
 * channels, playlists or logins by sending an id the page never offered them.
 */

use App\Filament\CopilotTools\CreateRecordTool;
use App\Filament\CopilotTools\EditRecordTool;
use App\Filament\CopilotTools\ExecuteDatabaseQueryTool;
use App\Filament\Resources\Channels\ChannelResource;
use App\Filament\Resources\Channels\Pages\ListChannels;
use App\Filament\Resources\CustomPlaylists\Pages\EditCustomPlaylist;
use App\Filament\Resources\CustomPlaylists\RelationManagers\ChannelsRelationManager;
use App\Filament\Resources\CustomPlaylists\RelationManagers\SeriesRelationManager;
use App\Filament\Resources\CustomPlaylists\RelationManagers\VodRelationManager;
use App\Filament\Resources\Groups\Pages\ListGroups;
use App\Filament\Resources\Networks\Pages\ManualScheduleBuilder;
use App\Filament\Resources\PersonalAccessTokens\PersonalAccessTokenResource;
use App\Filament\Resources\PlaylistAuths\Pages\ListPlaylistAuths;
use App\Filament\Resources\Playlists\Pages\EditPlaylist;
use App\Filament\Resources\PostProcesses\PostProcessResource;
use App\Filament\Resources\Series\Pages\EditSeries;
use App\Filament\Resources\VodGroups\Pages\ListVodGroups;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\Episode;
use App\Models\Group;
use App\Models\Network;
use App\Models\Playlist;
use App\Models\PlaylistAlias;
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
use Laravel\Ai\Tools\Request as ToolRequest;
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

// ── Outputs and the HDHomeRun page ───────────────────────────────────────────

it('keeps outputs private when the last guest login is switched off', function () {
    $auth = crossUserLogin($this->user, $this->playlist);
    $auth->update(['enabled' => false]);

    $this->get(route('playlist.generate', ['uuid' => $this->playlist->uuid]))->assertUnauthorized();
    $this->get(route('playlist.hdhr.overview', ['uuid' => $this->playlist->uuid]))->assertUnauthorized();

    $auth->delete();
    $this->get(route('playlist.hdhr.overview', ['uuid' => $this->playlist->uuid]))->assertOk();
});

it('still takes an alias\'s own login while its guest logins are switched off', function () {
    $alias = PlaylistAlias::create([
        'name' => 'Alias',
        'user_id' => $this->user->id, 'playlist_id' => $this->playlist->id, 'username' => 'alias', 'password' => 'secret',
    ]);
    PlaylistAuth::create([
        'name' => 'viewer', 'username' => 'viewer', 'password' => 'secret', 'enabled' => false, 'user_id' => $this->user->id,
    ])->assignTo($alias);

    $this->get("/{$alias->uuid}/playlist.m3u?username=alias&password=secret")->assertOk();
    $this->get("/{$alias->uuid}/playlist.m3u")->assertUnauthorized();
});

it('shows a guest their own login on the HDHomeRun page', function () {
    crossUserLogin($this->user, $this->playlist, 'first');
    crossUserLogin($this->user, $this->playlist, 'second');

    $this->get(route('playlist.hdhr.overview.auth', ['uuid' => $this->playlist->uuid, 'username' => 'second', 'password' => 'secret']))
        ->assertOk()
        ->assertSee('/hdhr/second/secret')
        ->assertDontSee('/hdhr/first/');
});

// ── Forms and pages that take another record's ID ────────────────────────────

it('never links a new record to another user\'s', function (string $page, string $model, Closure $data) {
    $this->user->update(['permissions' => ['use_integrations', 'use_proxy']]);
    config(['proxy.m3u_proxy_host' => 'http://proxy.test', 'proxy.m3u_proxy_token' => 'token']);

    [$field, $id, $rest] = $data->call($this);
    Livewire::test($page)->callAction('create', data: [$field => $id, ...$rest])->assertHasFormErrors([$field]);

    expect($model::where('user_id', $this->user->id)->count())->toBe(0);
})->with([
    'group' => [ListGroups::class, Group::class, fn () => ['playlist_id', $this->otherPlaylist->id, ['name' => 'Mine', 'sort_order' => 1]]],
    'VOD group' => [ListVodGroups::class, Group::class, fn () => ['playlist_id', $this->otherPlaylist->id, ['name' => 'Mine', 'sort_order' => 1]]],
]);

it('does not schedule another user\'s movie or episode', function (string $method) {
    $this->user->update(['permissions' => ['use_integrations']]);
    $network = Network::factory()->create(['user_id' => $this->user->id, 'schedule_type' => 'manual']);
    $own = crossUserChannel($this->playlist, ['is_vod' => true, 'enabled' => true]);
    $foreign = crossUserChannel($this->otherPlaylist, ['is_vod' => true, 'title' => 'Secret Movie']);
    $network->networkContent()->create(['contentable_type' => Channel::class, 'contentable_id' => $own->id]);

    $builder = Livewire::test(ManualScheduleBuilder::class, ['record' => $network->id])
        ->call('addProgramme', '2027-01-01', 'UTC', Channel::class, $own->id);
    $first = $network->programmes()->sole();

    $before = $method === 'insertAfterProgramme' ? [$first->id] : [];
    $builder->call($method, ...[...$before, '2027-01-01', 'UTC', Channel::class, $foreign->id])
        ->call($method, ...[...$before, '2027-01-01', 'UTC', User::class, $this->other->id]);

    expect($network->programmes()->count())->toBe(1)
        ->and($network->networkContent()->count())->toBe(1);
})->with(['addProgramme', 'insertAfterProgramme']);

it('hides the Location Override without stream file sync, and saves it with it', function (string $page, Closure $record) {
    $item = $record->call($this);
    Livewire::test($page, ['record' => $item->getRouteKey()])->assertFormFieldDoesNotExist('sync_location');

    $this->user->update(['permissions' => ['use_stream_file_sync']]);
    $this->actingAs($this->user->fresh());
    Livewire::test($page, ['record' => $item->getRouteKey()])->assertFormFieldExists('sync_location');
})->with([
    'series' => [EditSeries::class, fn () => Series::factory()->for($this->playlist)->createQuietly(['user_id' => $this->user->id, 'category_id' => null])],
]);

// ── Copilot tools ────────────────────────────────────────────────────────────

it('keeps the Copilot\'s writes to the user\'s own records and plain fields', function () {
    $this->user->update(['permissions' => ['use_ai_copilot']]);
    $this->actingAs($this->user->fresh());
    $channel = crossUserChannel($this->playlist);
    $foreignGroup = Group::factory()->for($this->otherPlaylist)->createQuietly(['user_id' => $this->other->id]);
    $ownGroup = Group::factory()->for($this->playlist)->createQuietly(['user_id' => $this->user->id]);
    $edit = fn (array $data): string => (string) (new EditRecordTool(ChannelResource::class))
        ->handle(new ToolRequest(['id' => $channel->id, 'data' => json_encode($data)]));
    $query = fn (array $data): string => (string) (new ExecuteDatabaseQueryTool)->handle(new ToolRequest([
        'table' => 'channels', 'action' => 'update', 'update_data' => json_encode($data),
        'where' => json_encode([['column' => 'id', 'operator' => '=', 'value' => $channel->id]]),
    ]));

    foreach ([$edit, $query] as $write) {
        expect($write(['group_id' => $foreignGroup->id]))->toContain('own records')
            ->and($write(['url_custom' => 'file:///etc/passwd']))->toContain("can't be set")
            ->and($write(['sync_location' => '/etc']))->toContain("can't be set");
    }
    expect($channel->fresh()->group_id)->toBeNull();

    expect($edit(['group_id' => $ownGroup->id, 'title_custom' => 'Renamed', 'enabled' => true]))->toStartWith('Updated');
    expect($channel->fresh())->group_id->toBe($ownGroup->id)->title_custom->toBe('Renamed');
});

it('keeps the Copilot from creating what the user\'s permissions don\'t cover', function (string $resource, array $data) {
    $this->user->update(['permissions' => ['use_ai_copilot']]);
    $this->actingAs($this->user->fresh());

    expect((string) (new CreateRecordTool($resource))->handle(new ToolRequest(['data' => json_encode($data)])))
        ->toStartWith('Only admins');
    expect($resource::getModel()::where('name', 'Mine')->exists())->toBeFalse();
})->with([
    [PostProcessResource::class, ['name' => 'Mine', 'event' => 'synced', 'metadata' => ['path' => '/bin/sh']]],
    [PersonalAccessTokenResource::class, ['name' => 'Mine', 'token' => 'x', 'tokenable_type' => User::class, 'tokenable_id' => 1]],
]);
