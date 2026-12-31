<?php

/**
 * A login on an alias that limits its groups, or on a custom playlist, reaches the recordings of
 * the channels it serves, not everything filed under the playlist behind it.
 */

use App\Enums\DvrMatchMode;
use App\Enums\DvrRecordingStatus;
use App\Enums\DvrRuleType;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\DvrRecording;
use App\Models\DvrRecordingRule;
use App\Models\DvrSetting;
use App\Models\Epg;
use App\Models\EpgChannel;
use App\Models\EpgProgramme;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\PlaylistAlias;
use App\Models\PlaylistAuth;
use App\Models\User;
use App\Services\DvrSchedulerService;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Queue;
use Illuminate\Testing\TestResponse;

beforeEach(function () {
    Bus::fake();
    Queue::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->createQuietly();
    $this->setting = DvrSetting::factory()->enabled()->for($this->user)->for($this->playlist)->create();

    $this->allowed = aliasDvrChannel($this->playlist, 'News');
    $this->hidden = aliasDvrChannel($this->playlist, 'Adult');

    $this->alias = PlaylistAlias::create([
        'name' => 'Alias',
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'username' => 'alias',
        'password' => 'secret',
        'group_filter' => ['selected_groups' => ['News']],
    ]);

    $this->allowedRecording = aliasDvrRecording($this->setting, $this->allowed);
    $this->hiddenRecording = aliasDvrRecording($this->setting, $this->hidden);
});

function aliasDvrChannel(Playlist $playlist, string $group): Channel
{
    $groupId = Group::factory()->for($playlist)->createQuietly([
        'user_id' => $playlist->user_id, 'name' => $group, 'name_internal' => $group, 'type' => 'live',
    ])->id;

    return Channel::factory()->for($playlist)->createQuietly([
        'user_id' => $playlist->user_id, 'group_id' => $groupId, 'group' => $group, 'group_internal' => $group,
        'enabled' => true, 'is_vod' => false, 'title' => "{$group} Channel", 'name' => "{$group} Channel",
    ]);
}

function aliasDvrRecording(DvrSetting $setting, Channel $channel, array $attributes = []): DvrRecording
{
    return DvrRecording::factory()->createQuietly([
        'user_id' => $setting->user_id, 'dvr_setting_id' => $setting->id, 'channel_id' => $channel->id,
        'status' => DvrRecordingStatus::Completed, ...$attributes,
    ]);
}

function aliasDvrGuest(PlaylistAlias $alias): PlaylistAuth
{
    $auth = PlaylistAuth::create([
        'name' => 'guest', 'username' => 'guest', 'password' => 'secret', 'enabled' => true,
        'dvr_enabled' => true, 'user_id' => $alias->user_id,
    ]);
    $alias->playlistAuths()->attach($auth);

    return $auth;
}

function aliasDvrCall(string $username, string $action, array $input = []): TestResponse
{
    return test()->postJson(route('xtream.api.player'), [
        'username' => $username, 'password' => 'secret', 'action' => $action, ...$input,
    ]);
}

/** "The Show" on both channels' guides, first on the allowed one. */
function aliasDvrAirTheShow(Channel $allowed, Channel $hidden): void
{
    $epg = Epg::factory()->for($allowed->user)->createQuietly();

    foreach (['news' => $allowed, 'adult' => $hidden] as $id => $channel) {
        $epgChannel = EpgChannel::factory()->for($epg)->for($allowed->user)->createQuietly(['channel_id' => $id]);
        $channel->updateQuietly(['epg_channel_id' => $epgChannel->id]);
        EpgProgramme::factory()->create([
            'epg_id' => $epg->id, 'epg_channel_id' => $id, 'title' => 'The Show',
            'start_time' => now()->addHours($id === 'news' ? 1 : 3), 'end_time' => now()->addHours($id === 'news' ? 2 : 4),
        ]);
    }
}

it('lists and deletes only the recordings of the channels a filtered alias serves', function () {
    expect(aliasDvrCall('alias', 'get_dvr_recordings')->assertOk()->json('*.uuid'))
        ->toBe([$this->allowedRecording->uuid]);
    expect(aliasDvrCall('alias', 'get_dvr_storage')->assertOk()->json('recording_count'))->toBe(1);

    aliasDvrCall('alias', 'get_dvr_recording', ['recording_id' => $this->hiddenRecording->uuid])->assertNotFound();
    aliasDvrCall('alias', 'delete_dvr_recording', ['recording_id' => $this->hiddenRecording->uuid])->assertNotFound();
    expect($this->hiddenRecording->fresh())->not->toBeNull();

    aliasDvrCall('alias', 'delete_dvr_recording', ['recording_id' => $this->allowedRecording->uuid])->assertOk();
});

it('leaves an alias without group limits every recording', function () {
    $this->alias->update(['group_filter' => null]);

    expect(aliasDvrCall('alias', 'get_dvr_recordings')->assertOk()->json())->toHaveCount(2);
});

it('does not stream a hidden channel\'s recording through the alias', function () {
    $credentials = ['username' => $this->user->name, 'password' => $this->alias->uuid];

    $this->get(route('dvr.recording.edl', [...$credentials, 'uuid' => $this->hiddenRecording->uuid]))->assertNotFound();
    $this->get(route('dvr.recording.edl', [...$credentials, 'uuid' => $this->allowedRecording->uuid]))->assertOk();
});

it('records only the channels a filtered alias serves', function (string $username) {
    aliasDvrGuest($this->alias);
    $window = ['start_time' => now()->addHour()->toIso8601String(), 'end_time' => now()->addHours(2)->toIso8601String()];

    aliasDvrCall($username, 'schedule_dvr', ['channel_id' => $this->hidden->id, 'title' => 'Late', ...$window])->assertNotFound();
    aliasDvrCall($username, 'create_dvr_series_rule', ['channel_id' => $this->hidden->id, 'title' => 'Late'])->assertNotFound();
    expect(DvrRecordingRule::count())->toBe(0);

    aliasDvrCall($username, 'schedule_dvr', ['channel_id' => $this->allowed->id, 'title' => 'News', ...$window])->assertOk();
    $rule = aliasDvrCall($username, 'create_dvr_series_rule', ['channel_id' => $this->allowed->id, 'title' => 'News'])
        ->assertOk()->json('rule_id');
    aliasDvrCall($username, 'update_dvr_series_rule', ['rule_id' => $rule, 'channel_id' => $this->hidden->id])->assertNotFound();
})->with(['alias', 'guest']);

it('asks the alias\'s own login for a channel instead of recording from any', function () {
    aliasDvrCall('alias', 'create_dvr_series_rule', ['title' => 'News'])->assertUnprocessable();
    expect(DvrRecordingRule::count())->toBe(0);
});

it('keeps a guest\'s any-channel rule to the channels of their alias', function () {
    $guest = aliasDvrGuest($this->alias);
    aliasDvrAirTheShow($this->allowed, $this->hidden);

    $rule = DvrRecordingRule::withoutEvents(fn () => DvrRecordingRule::create([
        'user_id' => $this->user->id, 'dvr_setting_id' => $this->setting->id, 'playlist_auth_id' => $guest->id,
        'type' => DvrRuleType::Series, 'series_title' => 'The Show', 'match_mode' => DvrMatchMode::Contains, 'enabled' => true,
    ]));

    app(DvrSchedulerService::class)->matchAndSchedule(60 * 24);

    expect(DvrRecording::where('dvr_recording_rule_id', $rule->id)->pluck('channel_id')->all())->toBe([$this->allowed->id]);
});

it('reaches only its channels\' recordings through a custom playlist', function () {
    $custom = CustomPlaylist::factory()->for($this->user)->createQuietly();
    $custom->channels()->attach($this->allowed->id);
    $login = ['username' => $this->user->name, 'password' => $custom->uuid];
    $call = fn (string $action, array $input = []) => $this->postJson(route('xtream.api.player'), [
        ...$login, 'action' => $action, ...$input,
    ]);
    $rule = DvrRecordingRule::withoutEvents(fn () => DvrRecordingRule::create([
        'user_id' => $this->user->id, 'dvr_setting_id' => $this->setting->id, 'channel_id' => $this->hidden->id,
        'type' => DvrRuleType::Series, 'series_title' => 'Late', 'enabled' => true,
    ]));

    expect($call('get_dvr_recordings')->assertOk()->json('*.uuid'))->toBe([$this->allowedRecording->uuid])
        ->and($call('list_dvr_series_rules')->assertOk()->json())->toBe([]);
    foreach (['get_dvr_recording', 'cancel_dvr_recording', 'delete_dvr_recording'] as $action) {
        $call($action, ['recording_id' => $this->hiddenRecording->uuid])->assertNotFound();
    }
    $call('delete_dvr_series_rule', ['rule_id' => $rule->id])->assertNotFound();
    $this->get(route('dvr.recording.edl', [...$login, 'uuid' => $this->hiddenRecording->uuid]))->assertNotFound();
    $this->get(route('dvr.recording.edl', [...$login, 'uuid' => $this->allowedRecording->uuid]))->assertOk();

    // The source playlist's setting records other channels too, so a rule names one
    $call('create_dvr_series_rule', ['title' => 'News'])->assertUnprocessable();

    // The custom playlist's own doesn't, and all it recorded is the login's
    $own = DvrSetting::factory()->enabled()->for($this->user)->create([
        'playlist_id' => null, 'custom_playlist_id' => $custom->id,
    ]);
    $orphan = aliasDvrRecording($own, $this->hidden, ['channel_id' => null]);
    $call('create_dvr_series_rule', ['title' => 'News'])->assertOk();
    expect($call('get_dvr_recordings')->json('*.uuid'))
        ->toEqualCanonicalizing([$this->allowedRecording->uuid, $orphan->uuid]);
});

it('keeps a guest\'s any-channel rule to the channels of their custom playlist', function () {
    $custom = CustomPlaylist::factory()->for($this->user)->createQuietly();
    $custom->channels()->attach($this->allowed->id);
    $guest = PlaylistAuth::create([
        'name' => 'guest', 'username' => 'guest', 'password' => 'secret', 'enabled' => true,
        'dvr_enabled' => true, 'user_id' => $this->user->id,
    ]);
    $custom->playlistAuths()->attach($guest);
    aliasDvrAirTheShow($this->allowed, $this->hidden);

    $rule = DvrRecordingRule::withoutEvents(fn () => DvrRecordingRule::create([
        'user_id' => $this->user->id, 'dvr_setting_id' => $this->setting->id, 'playlist_auth_id' => $guest->id,
        'type' => DvrRuleType::Series, 'series_title' => 'The Show', 'match_mode' => DvrMatchMode::Contains, 'enabled' => true,
    ]));

    app(DvrSchedulerService::class)->matchAndSchedule(60 * 24);

    expect(DvrRecording::where('dvr_recording_rule_id', $rule->id)->pluck('channel_id')->all())->toBe([$this->allowed->id]);
});

it('does not stream another playlist\'s recording through a playlist\'s address', function () {
    $other = Playlist::factory()->for($this->user)->createQuietly();
    DvrSetting::factory()->enabled()->for($this->user)->for($other)->create();
    $edl = fn (Playlist $playlist) => $this->get(route('dvr.recording.edl', [
        'username' => $this->user->name, 'password' => $playlist->uuid, 'uuid' => $this->allowedRecording->uuid,
    ]));

    $edl($other)->assertNotFound();
    $edl($this->playlist)->assertOk();
});

it('lists only the groups an alias serves as Dispatcharr profiles', function () {
    $login = ['username' => 'alias', 'password' => 'secret'];
    $token = $this->postJson('/api/accounts/token/', $login)->assertOk()->json('access');

    $profiles = $this->withToken($token)->getJson('/api/channels/profiles/')->assertOk();
    expect($profiles->json('*.name'))->toBe(['News'])
        ->and($profiles->json('0.channels'))->toBe([$this->allowed->id]);
});
