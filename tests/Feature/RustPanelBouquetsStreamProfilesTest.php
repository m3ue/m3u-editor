<?php

/**
 * The bouquet clean-up and default stream profile panel actions (App\Panel\Bouquets\...,
 * App\Panel\StreamProfiles\...), run in-process as the SQLite tests do: the Rust app serves the
 * same contract (rust-worker/src/http/handlers/panel/bouquets.rs, stream_profiles.rs), held to it by the
 * http parity suite.
 */

use App\Models\Bouquet;
use App\Models\Playlist;
use App\Models\SourceGroup;
use App\Models\StreamProfile;
use App\Models\User;
use App\Panel\Bouquets\CleanUpBouquets;
use App\Panel\StreamProfiles\GenerateDefaultStreamProfiles;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Symfony\Component\HttpKernel\Exception\HttpException;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();
    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create());
});

it('removes the bouquet selections that no longer resolve', function () {
    SourceGroup::create(['name' => 'Alive', 'playlist_id' => $this->playlist->id, 'source_group_id' => 1, 'type' => 'live']);
    $bouquet = Bouquet::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'group_selections' => ['selected_groups' => ['Alive', 'Vanished'], 'selected_vod_groups' => ['Gone']],
    ]);

    expect(fn () => CleanUpBouquets::run(['ids' => [$bouquet->id]], User::factory()->create()))
        ->toThrow(HttpException::class, 'This action is unauthorized.')
        ->and(fn () => CleanUpBouquets::run(['ids' => [999999]], $this->user))
        ->toThrow(HttpException::class, 'Bouquet not found.')
        ->and(CleanUpBouquets::run(['ids' => [$bouquet->id]], $this->user))->toBe(['removed' => ['Vanished', 'Gone']])
        ->and($bouquet->refresh()->group_selections)->toBe(['selected_groups' => ['Alive'], 'selected_vod_groups' => []])
        ->and(CleanUpBouquets::run(['ids' => [$bouquet->id]], $this->user))->toBe(['removed' => []]);
});

it('generates the default stream profiles for a user who can use the proxy', function () {
    $admin = User::factory()->admin()->create();

    $created = GenerateDefaultStreamProfiles::run([], $admin)['created'];

    expect(StreamProfile::query()->whereKey($created)->where('user_id', $admin->id)->pluck('name')->all())
        ->toBe(array_column(GenerateDefaultStreamProfiles::DEFAULTS, 'name'))
        ->and(fn () => GenerateDefaultStreamProfiles::run([], $this->user))
        ->toThrow(HttpException::class, 'This action is unauthorized.');
});
