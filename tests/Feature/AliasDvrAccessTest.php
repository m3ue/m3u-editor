<?php

/**
 * A login on an alias that limits its groups reaches the recordings of the channels the alias
 * serves, not everything filed under the playlist behind it.
 */

use App\Enums\DvrMatchMode;
use App\Enums\DvrRecordingStatus;
use App\Enums\DvrRuleType;
use App\Models\Channel;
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
    $epg = Epg::factory()->for($this->user)->createQuietly();

    foreach (['news' => $this->allowed, 'adult' => $this->hidden] as $id => $channel) {
        $epgChannel = EpgChannel::factory()->for($epg)->for($this->user)->createQuietly(['channel_id' => $id]);
        $channel->updateQuietly(['epg_channel_id' => $epgChannel->id]);
        EpgProgramme::factory()->create([
            'epg_id' => $epg->id, 'epg_channel_id' => $id, 'title' => 'The Show',
            'start_time' => now()->addHours($id === 'news' ? 1 : 3), 'end_time' => now()->addHours($id === 'news' ? 2 : 4),
        ]);
    }

    $rule = DvrRecordingRule::withoutEvents(fn () => DvrRecordingRule::create([
        'user_id' => $this->user->id, 'dvr_setting_id' => $this->setting->id, 'playlist_auth_id' => $guest->id,
        'type' => DvrRuleType::Series, 'series_title' => 'The Show', 'match_mode' => DvrMatchMode::Contains, 'enabled' => true,
    ]));

    app(DvrSchedulerService::class)->matchAndSchedule(60 * 24);

    expect(DvrRecording::where('dvr_recording_rule_id', $rule->id)->pluck('channel_id')->all())->toBe([$this->allowed->id]);
});
