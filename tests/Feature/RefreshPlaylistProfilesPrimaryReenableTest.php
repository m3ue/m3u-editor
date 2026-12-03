<?php

/**
 * Covers the expiry auto-disable in RefreshPlaylistProfiles: the primary profile has
 * no enable toggle in the UI, so the job must undo its own auto-disable once the
 * provider stops reporting the account as expired (issue #1831). The Rust worker
 * makes the provider call; its PlaylistProfilesRefreshed callback stores the info and
 * runs the expiry checks.
 */

use App\Events\PlaylistCreated;
use App\Events\PlaylistUpdated;
use App\Jobs\RustWorker\PlaylistProfilesRefreshed;
use App\Models\Playlist;
use App\Models\PlaylistProfile;
use App\Models\User;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\Event;

beforeEach(function () {
    // Fake only the playlist events (their listener would create a primary profile and
    // start an import); model events stay live so the provider info cache hook runs.
    Event::fake([PlaylistCreated::class, PlaylistUpdated::class]);
    config(['cache.default' => 'array']);

    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->create([
        'profiles_enabled' => true,
        'xtream' => true,
        'xtream_config' => [
            'url' => 'http://provider.test',
            'username' => 'user',
            'password' => 'pass',
        ],
    ]);
});

function fakeProviderExpiry(int $expiresAtTimestamp): void
{
    fakeProviderUserInfo([
        'auth' => 1,
        'status' => 'Active',
        'exp_date' => (string) $expiresAtTimestamp,
        'max_connections' => '2',
        'active_cons' => '0',
    ]);
}

/**
 * @param  array<string, mixed>  $userInfo
 */
function fakeProviderUserInfo(array $userInfo): void
{
    test()->providerInfo = ['user_info' => $userInfo, 'server_info' => []];
}

/**
 * What the Rust worker reports back for the profile's provider call, handled as the
 * queued callback is.
 */
function refreshProfileFromWorker(PlaylistProfile $profile): void
{
    $queueJob = Mockery::mock(Job::class);
    $queueJob->shouldReceive('delete');

    (new PlaylistProfilesRefreshed)->handle($queueJob, ['result' => ['profiles' => [[
        'profile_id' => $profile->id,
        'outcome' => ['info' => test()->providerInfo, 'error' => null, 'cooldown_started' => false, 'promoted_url' => null],
    ]]]]);
}

it('re-enables an auto-disabled primary once the account is no longer expired', function () {
    fakeProviderExpiry(now()->addMonth()->timestamp);

    $primary = PlaylistProfile::factory()->for($this->playlist)->for($this->user)->primary()->disabled()->create([
        'url' => 'http://provider.test',
        'username' => 'user',
        'password' => 'pass',
    ]);

    refreshProfileFromWorker($primary);

    expect($primary->refresh()->enabled)->toBeTrue();
});

it('keeps the primary disabled while the account is still expired', function () {
    fakeProviderExpiry(now()->subDay()->timestamp);

    $primary = PlaylistProfile::factory()->for($this->playlist)->for($this->user)->primary()->create([
        'url' => 'http://provider.test',
        'username' => 'user',
        'password' => 'pass',
    ]);

    refreshProfileFromWorker($primary);

    expect($primary->refresh()->enabled)->toBeFalse();
});

it('does not re-enable an additional profile the user disabled', function () {
    fakeProviderExpiry(now()->addMonth()->timestamp);

    $additional = PlaylistProfile::factory()->for($this->playlist)->for($this->user)->disabled()->create([
        'url' => 'http://provider.test',
        'username' => 'user',
        'password' => 'pass',
    ]);

    refreshProfileFromWorker($additional);

    expect($additional->refresh()->enabled)->toBeFalse();
});

it('re-enables a primary that older releases disabled for an unlimited (exp_date 0) account', function () {
    fakeProviderExpiry(0);

    $primary = PlaylistProfile::factory()->for($this->playlist)->for($this->user)->primary()->disabled()->create([
        'url' => 'http://provider.test',
        'username' => 'user',
        'password' => 'pass',
    ]);

    refreshProfileFromWorker($primary);

    expect($primary->refresh()->enabled)->toBeTrue();
});

it('keeps the primary disabled when the provider drops exp_date but reports the account as not authenticated', function () {
    fakeProviderUserInfo(['auth' => 0]);

    $primary = PlaylistProfile::factory()->for($this->playlist)->for($this->user)->primary()->disabled()->create([
        'url' => 'http://provider.test',
        'username' => 'user',
        'password' => 'pass',
    ]);

    refreshProfileFromWorker($primary);

    expect($primary->refresh()->enabled)->toBeFalse();
});

it('keeps the primary disabled when the provider reports a banned status without an exp_date', function () {
    fakeProviderUserInfo(['auth' => 1, 'status' => 'Banned']);

    $primary = PlaylistProfile::factory()->for($this->playlist)->for($this->user)->primary()->disabled()->create([
        'url' => 'http://provider.test',
        'username' => 'user',
        'password' => 'pass',
    ]);

    refreshProfileFromWorker($primary);

    expect($primary->refresh()->enabled)->toBeFalse();
});

it('checks expiry against the fresh provider info, not a stale cached copy', function () {
    fakeProviderExpiry(now()->addMonth()->timestamp);

    $primary = PlaylistProfile::factory()->for($this->playlist)->for($this->user)->primary()->disabled()->create([
        'url' => 'http://provider.test',
        'username' => 'user',
        'password' => 'pass',
    ]);

    // A page view in the last minute cached the old, expired info.
    Cache::put("playlist_profile:{$primary->id}:provider_info", [
        'user_info' => ['auth' => 1, 'status' => 'Expired', 'exp_date' => (string) now()->subDay()->timestamp],
    ], 60);

    refreshProfileFromWorker($primary);

    expect($primary->refresh()->enabled)->toBeTrue();
});
