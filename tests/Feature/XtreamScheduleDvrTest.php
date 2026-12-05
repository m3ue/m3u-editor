<?php

/**
 * Regression coverage for Xtream `schedule_dvr` → DvrRecordingRule → DvrRecording.
 *
 * The endpoint must produce a `Manual` rule (not `Once`) so the scheduler
 * routes it to `matchManualRule`, which reads `manual_start`/`manual_end`
 * and creates the `Scheduled` DvrRecording row.
 *
 * Locks in:
 *   1. Schedule DvrRecordingRule with `type = Manual`.
 *   2. Boot event fires scheduleRuleImmediately for Manual rules,
 *      producing a Scheduled DvrRecording row within the same request.
 *   3. Scheduled row has the requested manual_start/manual_end window.
 */

use App\Enums\DvrRecordingStatus;
use App\Enums\DvrRuleType;
use App\Models\Channel;
use App\Models\DvrRecording;
use App\Models\DvrRecordingRule;
use App\Models\DvrSetting;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\PlaylistAuth;
use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Queue;
use Illuminate\Support\Str;

uses(RefreshDatabase::class);

beforeEach(function () {
    // The playlist listener dispatches ProcessM3uImport on playlist create;
    // fake the queue so the sync driver does not try to reach Redis.
    Queue::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->create();
    $this->username = 'testuser_'.Str::random(5);
    $this->password = 'testpass';

    $this->playlistAuth = PlaylistAuth::create([
        'name' => 'Test Auth',
        'username' => $this->username,
        'password' => $this->password,
        'enabled' => true,
        'dvr_enabled' => true,
        'user_id' => $this->user->id,
    ]);

    $this->playlist->playlistAuths()->attach($this->playlistAuth);

    $this->group = Group::factory()->for($this->user)->create();
    $this->channel = Channel::factory()
        ->for($this->playlist)
        ->for($this->group)
        ->create(['enabled' => true, 'title_custom' => 'News 24']);

    $this->dvrSetting = DvrSetting::factory()
        ->enabled()
        ->for($this->user)
        ->for($this->playlist)
        ->create();
});

function scheduleDvrUrl(string $username, string $password): string
{
    return route('xtream.api.player').'?'.http_build_query([
        'username' => $username,
        'password' => $password,
        'action' => 'schedule_dvr',
    ]);
}

it('creates a Manual DvrRecordingRule from the Xtream schedule_dvr action', function () {
    $start = now()->addHour()->startOfMinute();
    $end = $start->copy()->addMinutes(45);

    $response = $this->postJson(scheduleDvrUrl($this->username, $this->password), [
        'channel_id' => (string) $this->channel->id,
        'title' => 'Evening News',
        'start_time' => $start->toIso8601String(),
        'end_time' => $end->toIso8601String(),
    ]);

    $response->assertOk()
        ->assertJson(['success' => true])
        ->assertJsonStructure(['success', 'rule_id', 'message']);

    $rule = DvrRecordingRule::find($response->json('rule_id'));
    expect($rule)->not->toBeNull();
    expect($rule->type)->toBe(DvrRuleType::Manual);
    expect($rule->channel_id)->toBe($this->channel->id);
    expect($rule->series_title)->toBe('Evening News');
    expect($rule->enabled)->toBeTrue();
    expect($rule->playlist_auth_id)->toBe($this->playlistAuth->id);
});

it('materialises a Scheduled DvrRecording in the same request via the boot event', function () {
    $start = now()->addMinutes(5)->startOfMinute();
    $end = $start->copy()->addMinutes(30);

    $response = $this->postJson(scheduleDvrUrl($this->username, $this->password), [
        'channel_id' => (string) $this->channel->id,
        'title' => 'Late Show',
        'start_time' => $start->toIso8601String(),
        'end_time' => $end->toIso8601String(),
    ]);

    $response->assertOk();
    $rule = DvrRecordingRule::find($response->json('rule_id'));

    $recording = DvrRecording::where('dvr_recording_rule_id', $rule->id)->first();
    expect($recording)->not->toBeNull('Manual rule should immediately produce a DvrRecording row');
    expect($recording->status)->toBe(DvrRecordingStatus::Scheduled);
    expect($recording->channel_id)->toBe($this->channel->id);
    // Regression: the recording's title must be the real programme title the TV
    // app supplied ("Late Show"), not the channel/station name — the scheduler
    // used to ignore the rule's series_title here, which broke TMDB/TVMaze
    // metadata matching and series-based retention grouping.
    expect($recording->title)->toBe('Late Show');
    expect($recording->scheduled_start->equalTo($rule->manual_start->copy()->subSeconds($rule->start_early_seconds)))->toBeTrue();
    expect($recording->scheduled_end->equalTo($rule->manual_end->copy()->addSeconds($rule->end_late_seconds)))->toBeTrue();
});

it('stores the correct absolute instant when app.timezone is not UTC', function () {
    // manual_start/manual_end are cast as `datetime`, which Eloquent re-hydrates by
    // reinterpreting the stored wall-clock in `app.timezone`. The TV client always
    // sends UTC ISO 8601 timestamps, so a non-UTC app.timezone (a supported,
    // user-configurable setting — see GeneralSettings::app_timezone) must not shift
    // the recorded instant. Regression for the schedule appearing hours off in the
    // admin UI when the server's timezone isn't UTC.
    config(['app.timezone' => 'America/Denver']);
    date_default_timezone_set('America/Denver');

    // Mirror the TV client exactly: it always sends `.toUtc().toIso8601String()`,
    // i.e. a 'Z'-suffixed UTC timestamp, regardless of the server's timezone.
    $start = now()->utc()->addMinutes(5)->startOfMinute();
    $end = $start->copy()->addMinutes(30);

    $response = $this->postJson(scheduleDvrUrl($this->username, $this->password), [
        'channel_id' => (string) $this->channel->id,
        'title' => 'Late Show',
        'start_time' => $start->toIso8601String(),
        'end_time' => $end->toIso8601String(),
    ]);

    $response->assertOk();
    $rule = DvrRecordingRule::find($response->json('rule_id'));

    expect($rule->manual_start->equalTo($start))->toBeTrue();
    expect($rule->manual_end->equalTo($end))->toBeTrue();

    // Re-fetch from a fresh model instance to force the read-side cast round-trip,
    // not just the in-memory value set during this request.
    $rule->refresh();
    expect($rule->manual_start->equalTo($start))->toBeTrue();
    expect($rule->manual_end->equalTo($end))->toBeTrue();
});

it('rejects scheduling when DVR is not enabled for the playlist', function () {
    DvrSetting::where('playlist_id', $this->playlist->id)->update(['enabled' => false]);

    $response = $this->postJson(scheduleDvrUrl($this->username, $this->password), [
        'channel_id' => (string) $this->channel->id,
        'title' => 'Evening News',
        'start_time' => now()->addHour()->toIso8601String(),
        'end_time' => now()->addHours(2)->toIso8601String(),
    ]);

    // A disabled playlist-level DvrSetting now fails the shared capability gate
    // (DvrCapabilityGate) before any DVR action dispatches, so every DVR action
    // — not just schedule_dvr — rejects uniformly with the same generic denial.
    $response->assertStatus(403)
        ->assertJson(['error' => 'DVR access denied']);

    expect(DvrRecordingRule::count())->toBe(0);
});

it('rejects scheduling a channel that belongs to a different playlist', function () {
    $otherPlaylist = Playlist::factory()->for($this->user)->create();
    $otherChannel = Channel::factory()
        ->for($otherPlaylist)
        ->for($this->group)
        ->create(['enabled' => true, 'title_custom' => 'Other Playlist Channel']);

    $response = $this->postJson(scheduleDvrUrl($this->username, $this->password), [
        'channel_id' => (string) $otherChannel->id,
        'title' => 'Evening News',
        'start_time' => now()->addHour()->toIso8601String(),
        'end_time' => now()->addHours(2)->toIso8601String(),
    ]);

    $response->assertStatus(404)
        ->assertJson(['error' => 'Channel not found']);

    expect(DvrRecordingRule::count())->toBe(0);
});

it('rejects scheduling when the guest playlist auth is at its concurrent recording limit', function () {
    $this->playlistAuth->update(['dvr_max_concurrent_recordings' => 1]);

    DvrRecording::factory()
        ->recording()
        ->for($this->user)
        ->for($this->playlist->dvrSetting, 'dvrSetting')
        ->for($this->playlistAuth, 'playlistAuth')
        ->create();

    $response = $this->postJson(scheduleDvrUrl($this->username, $this->password), [
        'channel_id' => (string) $this->channel->id,
        'title' => 'Evening News',
        'start_time' => now()->addHour()->toIso8601String(),
        'end_time' => now()->addHours(2)->toIso8601String(),
    ]);

    $response->assertStatus(422)
        ->assertJson(['error' => 'Concurrent recording limit reached']);

    expect(DvrRecordingRule::count())->toBe(0);
});

it('rejects scheduling the same airing twice with a 409 duplicate response', function () {
    $start = now()->addHour()->startOfMinute();
    $end = $start->copy()->addMinutes(45);

    $first = $this->postJson(scheduleDvrUrl($this->username, $this->password), [
        'channel_id' => (string) $this->channel->id,
        'title' => 'Evening News',
        'start_time' => $start->toIso8601String(),
        'end_time' => $end->toIso8601String(),
    ]);
    $first->assertOk();
    $ruleId = $first->json('rule_id');

    $second = $this->postJson(scheduleDvrUrl($this->username, $this->password), [
        'channel_id' => (string) $this->channel->id,
        'title' => 'Evening News',
        'start_time' => $start->toIso8601String(),
        'end_time' => $end->toIso8601String(),
    ]);

    $second->assertStatus(409)
        ->assertJson([
            'rule_id' => $ruleId,
            'duplicate' => true,
        ]);

    expect(DvrRecordingRule::count())->toBe(1);
});

it('allows scheduling a non-overlapping airing on the same channel', function () {
    $firstStart = now()->addHour()->startOfMinute();
    $firstEnd = $firstStart->copy()->addMinutes(30);

    $this->postJson(scheduleDvrUrl($this->username, $this->password), [
        'channel_id' => (string) $this->channel->id,
        'title' => 'Evening News',
        'start_time' => $firstStart->toIso8601String(),
        'end_time' => $firstEnd->toIso8601String(),
    ])->assertOk();

    $secondStart = $firstEnd->copy()->addMinutes(30);
    $secondEnd = $secondStart->copy()->addMinutes(30);

    $response = $this->postJson(scheduleDvrUrl($this->username, $this->password), [
        'channel_id' => (string) $this->channel->id,
        'title' => 'Late Show',
        'start_time' => $secondStart->toIso8601String(),
        'end_time' => $secondEnd->toIso8601String(),
    ]);

    $response->assertOk()->assertJson(['success' => true]);
    expect(DvrRecordingRule::count())->toBe(2);
});

function createDvrSeriesRuleUrl(string $username, string $password): string
{
    return route('xtream.api.player').'?'.http_build_query([
        'username' => $username,
        'password' => $password,
        'action' => 'create_dvr_series_rule',
    ]);
}

it('creates a Series DvrRecordingRule from the Xtream create_dvr_series_rule action', function () {
    $response = $this->postJson(createDvrSeriesRuleUrl($this->username, $this->password), [
        'channel_id' => (string) $this->channel->id,
        'title' => 'Breaking News',
    ]);

    $response->assertOk()
        ->assertJson(['success' => true])
        ->assertJsonStructure(['success', 'rule_id']);

    $rule = DvrRecordingRule::find($response->json('rule_id'));
    expect($rule)->not->toBeNull();
    expect($rule->type)->toBe(DvrRuleType::Series);
    expect($rule->channel_id)->toBe($this->channel->id);
    expect($rule->playlist_auth_id)->toBe($this->playlistAuth->id);
});

it('stores negative padding (start late / finish early) from schedule_dvr', function () {
    $start = now()->addHour()->startOfMinute();

    $response = $this->postJson(scheduleDvrUrl($this->username, $this->password), [
        'channel_id' => (string) $this->channel->id,
        'title' => 'Long Match',
        'start_time' => $start->toIso8601String(),
        'end_time' => $start->copy()->addHours(3)->toIso8601String(),
        'start_early_seconds' => -3600,
        'end_late_seconds' => -600,
    ]);

    $response->assertOk();

    expect(DvrRecordingRule::find($response->json('rule_id')))
        ->start_early_seconds->toBe(-3600)
        ->end_late_seconds->toBe(-600);
});

it('treats blank padding on schedule_dvr as the DVR setting default, like series rules', function () {
    $this->dvrSetting->update(['default_start_early_seconds' => 120, 'default_end_late_seconds' => 300]);
    $start = now()->addHour()->startOfMinute();

    $response = $this->postJson(scheduleDvrUrl($this->username, $this->password), [
        'channel_id' => (string) $this->channel->id,
        'title' => 'Blank Padding',
        'start_time' => $start->toIso8601String(),
        'end_time' => $start->copy()->addHour()->toIso8601String(),
        'start_early_seconds' => '',
        'end_late_seconds' => null,
    ]);

    $response->assertOk();

    expect(DvrRecordingRule::find($response->json('rule_id')))
        ->start_early_seconds->toBe(120)
        ->end_late_seconds->toBe(300);
});

it('clamps out-of-range padding on series rule creation to 24 hours', function () {
    $response = $this->postJson(createDvrSeriesRuleUrl($this->username, $this->password), [
        'channel_id' => (string) $this->channel->id,
        'title' => 'Clamp Me',
        'start_early_seconds' => 999999,
        'end_late_seconds' => -999999,
    ]);

    $response->assertOk();

    expect(DvrRecordingRule::find($response->json('rule_id')))
        ->start_early_seconds->toBe(86400)
        ->end_late_seconds->toBe(-86400);
});

it('rejects a series rule for a channel that belongs to a different playlist', function () {
    $otherPlaylist = Playlist::factory()->for($this->user)->create();
    $otherChannel = Channel::factory()
        ->for($otherPlaylist)
        ->for($this->group)
        ->create(['enabled' => true, 'title_custom' => 'Other Playlist Channel']);

    $response = $this->postJson(createDvrSeriesRuleUrl($this->username, $this->password), [
        'channel_id' => (string) $otherChannel->id,
        'title' => 'Breaking News',
    ]);

    $response->assertStatus(404)
        ->assertJson(['error' => 'Channel not found']);

    expect(DvrRecordingRule::count())->toBe(0);
});

it('rejects invalid schedule_dvr windows with a stable code', function (array $times, string $code) {
    $response = $this->postJson(scheduleDvrUrl($this->username, $this->password), [
        'channel_id' => (string) $this->channel->id,
        'title' => 'Evening News',
        ...$times,
    ]);

    $response->assertStatus(422)
        ->assertJsonPath('code', $code)
        ->assertJsonStructure(['error', 'code']);

    expect(DvrRecordingRule::count())->toBe(0);
})->with([
    'unparseable date' => [
        fn () => ['start_time' => 'not-a-date', 'end_time' => now()->addHours(2)->toIso8601String()],
        'invalid_datetime',
    ],
    'end before start' => [
        fn () => ['start_time' => now()->addHours(2)->toIso8601String(), 'end_time' => now()->addHour()->toIso8601String()],
        'invalid_time_window',
    ],
    'end equals start' => [
        fn () => ['start_time' => now()->addHour()->toIso8601String(), 'end_time' => now()->addHour()->toIso8601String()],
        'invalid_time_window',
    ],
    'window already ended' => [
        fn () => ['start_time' => now()->subHours(2)->toIso8601String(), 'end_time' => now()->subHour()->toIso8601String()],
        'window_in_past',
    ],
    'longer than 24 hours' => [
        fn () => ['start_time' => now()->addHour()->toIso8601String(), 'end_time' => now()->addHours(26)->toIso8601String()],
        'duration_too_long',
    ],
    'padding beyond 24 hours' => [
        fn () => ['start_time' => now()->addHour()->toIso8601String(), 'end_time' => now()->addHours(2)->toIso8601String(), 'start_early_seconds' => -86401],
        'invalid_padding',
    ],
    'non-integer padding' => [
        fn () => ['start_time' => now()->addHour()->toIso8601String(), 'end_time' => now()->addHours(2)->toIso8601String(), 'end_late_seconds' => '1.5'],
        'invalid_padding',
    ],
]);

it('accepts a window that is already airing', function () {
    $response = $this->postJson(scheduleDvrUrl($this->username, $this->password), [
        'channel_id' => (string) $this->channel->id,
        'title' => 'Live Match',
        'start_time' => now()->subMinutes(30)->toIso8601String(),
        'end_time' => now()->addHour()->toIso8601String(),
    ]);

    $response->assertOk()->assertJson(['success' => true]);

    expect(DvrRecordingRule::where('series_title', 'Live Match')->exists())->toBeTrue();
});
