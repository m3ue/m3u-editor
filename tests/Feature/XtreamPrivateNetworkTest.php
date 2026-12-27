<?php

/**
 * Xtream requests are held to the same private-address rules as M3U and EPG
 * downloads (GHSA-qx63-c4gw-jr24): a non-admin could point a playlist at an
 * internal service and read its response from the playlist's status or errors.
 */

use App\Enums\PlaylistSourceType;
use App\Enums\Status;
use App\Filament\Resources\Playlists\Pages\EditPlaylist;
use App\Jobs\CheckXtreamDnsHealth;
use App\Jobs\ProcessM3uImport;
use App\Jobs\ProcessM3uImportSeriesChunk;
use App\Jobs\UpdateXtreamStats;
use App\Models\Playlist;
use App\Models\PlaylistAlias;
use App\Models\PlaylistProfile;
use App\Models\User;
use App\Services\ProfileService;
use App\Services\XtreamService;
use Illuminate\Http\Client\Factory;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Storage;
use Livewire\Livewire;

const XTREAM_GUARD_REFUSAL = 'This source points to a private network address';
const XTREAM_GUARD_PRIVATE_URL = 'http://192.168.1.10:8080';
const XTREAM_GUARD_PUBLIC_URL = 'http://93.184.216.34:8080';

beforeEach(function () {
    config(['proxy.allow_private_source_urls' => false]);
    Bus::fake();
    Storage::fake('local');
    Http::preventStrayRequests();
    Http::fake(['*' => Http::response([
        'user_info' => ['auth' => 1, 'status' => 'Active', 'max_connections' => 2],
        'server_info' => ['timezone' => 'UTC'],
        'internal' => 'INTERNAL-SECRET',
    ])]);

    $this->user = User::factory()->create();
    $this->admin = User::factory()->admin()->create();
});

/**
 * @param  array<string, mixed>  $attributes
 */
function xtreamGuardPlaylist(User $owner, string $url, array $attributes = []): Playlist
{
    return Playlist::factory()->for($owner)->createQuietly([
        'source_type' => PlaylistSourceType::Xtream,
        'xtream' => true,
        'xtream_config' => ['url' => $url, 'username' => 'user', 'password' => 'pass', 'import_options' => []],
        ...$attributes,
    ]);
}

/**
 * @return array{url: string, username: string, password: string}
 */
function xtreamGuardCredentials(string $url): array
{
    return ['url' => $url, 'username' => 'user', 'password' => 'pass'];
}

it('refuses to sync a private xtream url for a non-admin', function (string $url) {
    $playlist = xtreamGuardPlaylist($this->user, $url);

    (new ProcessM3uImport($playlist, force: true))->handle();

    expect($playlist->fresh()->status)->toBe(Status::Failed)
        ->and($playlist->fresh()->errors)->toContain(XTREAM_GUARD_REFUSAL)
        ->and($playlist->fresh()->getRawOriginal('xtream_status'))->toBeNull();
    Http::assertNothingSent();
})->with([
    'rfc1918' => XTREAM_GUARD_PRIVATE_URL,
    'fragment that drops the api path' => 'http://127.0.0.1/internal#',
    'metadata' => 'http://169.254.169.254',
]);

it('refuses to fetch series from a private url for a non-admin', function () {
    $playlist = xtreamGuardPlaylist($this->user, XTREAM_GUARD_PRIVATE_URL);
    $chunk = new ProcessM3uImportSeriesChunk([
        'playlistId' => $playlist->id,
        'categoryId' => 1,
        'categoryName' => 'Drama',
    ], batchCount: 1, batchNo: 'batch', index: 1);

    expect(fn () => $chunk->handle())->toThrow(InvalidArgumentException::class, XTREAM_GUARD_REFUSAL);
    Http::assertNothingSent();
});

it('syncs private xtream urls for admins and when ALLOW_PRIVATE_SOURCE_URLS is set', function (bool $asAdmin) {
    config(['proxy.allow_private_source_urls' => ! $asAdmin]);

    (new ProcessM3uImport(xtreamGuardPlaylist($asAdmin ? $this->admin : $this->user, XTREAM_GUARD_PRIVATE_URL), force: true))->handle();

    Http::assertSent(fn ($request) => str_starts_with($request->url(), XTREAM_GUARD_PRIVATE_URL));
})->with(['admin' => true, 'setting' => false]);

it('keeps only the account and server status of a sync response', function () {
    $playlist = xtreamGuardPlaylist($this->user, XTREAM_GUARD_PUBLIC_URL);

    (new ProcessM3uImport($playlist, force: true))->handle();

    expect(array_keys(json_decode($playlist->fresh()->getRawOriginal('xtream_status'), true)))
        ->toEqualCanonicalizing(['user_info', 'server_info']);
});

it('does not send the provider status to the browser', function () {
    $playlist = xtreamGuardPlaylist($this->user, XTREAM_GUARD_PUBLIC_URL, ['xtream_status' => ['internal' => 'INTERNAL-SECRET']]);
    $this->actingAs($this->user);

    $page = Livewire::test(EditPlaylist::class, ['record' => $playlist->id]);

    expect($page->get('data'))->not->toHaveKey('xtream_status')
        ->and($page->html())->not->toContain('INTERNAL-SECRET')
        ->and((new PlaylistAlias)->getHidden())->toContain('xtream_status');
});

it('refuses raw credentials unless their owner may use private addresses', function () {
    $service = fn (?User $owner) => XtreamService::make(xtream_config: xtreamGuardCredentials(XTREAM_GUARD_PRIVATE_URL))->forOwner($owner);

    expect(fn () => $service(null)->userInfo())->toThrow(InvalidArgumentException::class, XTREAM_GUARD_REFUSAL)
        ->and(fn () => $service($this->user)->userInfo())->toThrow(InvalidArgumentException::class, XTREAM_GUARD_REFUSAL);
    Http::assertNothingSent();

    expect($service($this->admin)->userInfo())->toHaveKeys(['user_info', 'server_info'])->not->toHaveKey('internal');
});

it('refuses a private fallback url', function () {
    Http::swap(new Factory);
    Http::preventStrayRequests();
    Http::fake([XTREAM_GUARD_PUBLIC_URL.'/*' => Http::response('', 500)]);
    $playlist = xtreamGuardPlaylist($this->user, XTREAM_GUARD_PUBLIC_URL, ['xtream_fallback_urls' => [XTREAM_GUARD_PRIVATE_URL]]);

    expect(fn () => XtreamService::make($playlist, retryLimit: 1)->userInfo())
        ->toThrow(InvalidArgumentException::class, XTREAM_GUARD_REFUSAL);
    Http::assertSentCount(1);
});

it('does not reveal through health checks whether a private url is up', function () {
    $playlist = xtreamGuardPlaylist($this->user, XTREAM_GUARD_PUBLIC_URL, ['xtream_fallback_urls' => [XTREAM_GUARD_PRIVATE_URL]]);

    (new CheckXtreamDnsHealth($playlist->id))->handle();

    [$public, $private] = Cache::get("xtream_dns_health:{$playlist->id}");
    expect($public['reachable'])->toBeTrue()
        ->and($private['reachable'])->toBeFalse()
        ->and($private['error'])->toContain(XTREAM_GUARD_REFUSAL);
    Http::assertSentCount(1);
});

it('holds alias stats to the alias owner', function () {
    $makeAlias = fn (User $owner) => PlaylistAlias::createQuietly([
        'name' => 'Alias',
        'uuid' => fake()->uuid(),
        'user_id' => $owner->id,
        'playlist_id' => xtreamGuardPlaylist($owner, XTREAM_GUARD_PUBLIC_URL)->id,
        'xtream_config' => [xtreamGuardCredentials(XTREAM_GUARD_PRIVATE_URL)],
    ]);

    (new UpdateXtreamStats($makeAlias($this->user)))->handle();
    Http::assertNothingSent();

    (new UpdateXtreamStats($makeAlias($this->admin)))->handle();
    Http::assertSentCount(1);
});

it('holds provider profiles to the playlist owner', function () {
    $makeProfile = fn (User $owner) => PlaylistProfile::factory()->createQuietly([
        'user_id' => $owner->id,
        'playlist_id' => xtreamGuardPlaylist($owner, XTREAM_GUARD_PUBLIC_URL)->id,
        'url' => XTREAM_GUARD_PRIVATE_URL,
        'username' => 'user',
        'password' => 'pass',
    ]);
    $profile = $makeProfile($this->user);

    expect(ProfileService::refreshProfile($profile))->toBeFalse()
        ->and(ProfileService::verifyCredentials($profile)['error'])->toContain(XTREAM_GUARD_REFUSAL);
    Http::assertNothingSent();

    $adminProfile = $makeProfile($this->admin);
    expect(ProfileService::refreshProfile($adminProfile))->toBeTrue()
        ->and(ProfileService::verifyCredentials($adminProfile)['valid'])->toBeTrue();
});
