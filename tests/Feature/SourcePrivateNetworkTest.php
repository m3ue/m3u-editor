<?php

/**
 * GHSA-5wjc-mxfx-h27x: the playlist API accepted file:// URLs and the import
 * read them for any owner. GHSA-qx63-c4gw-jr24: EPG (and M3U) downloads reached
 * private addresses for any owner. Local files and private addresses are
 * admin-only sources, unless ALLOW_PRIVATE_SOURCE_URLS or the setting it overrides opens the latter.
 */

use App\Enums\PlaylistSourceType;
use App\Enums\Status;
use App\Jobs\ProcessEpgImport;
use App\Jobs\ProcessM3uImport;
use App\Models\Channel;
use App\Models\Epg;
use App\Models\Job;
use App\Models\Playlist;
use App\Models\User;
use App\Services\EpgCacheService;
use App\Services\SchedulesDirectService;
use App\Settings\GeneralSettings;
use App\Support\PrivateNetworkGuard;
use GuzzleHttp\Psr7\Request;
use GuzzleHttp\Psr7\Response;
use GuzzleHttp\Psr7\Uri;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Storage;

const SOURCE_REFUSAL = 'This source points to a private network address';

beforeEach(function () {
    $this->jobsDb = tempnam(sys_get_temp_dir(), 'jobs-');
    config([
        'database.connections.jobs.database' => $this->jobsDb,
        'proxy.allow_private_source_urls' => false,
        'dev.allowed_playlist_domains' => null,
    ]);
    DB::purge('jobs');
    (require database_path('migrations/2025_02_13_215803_create_jobs_table.php'))->up();

    Bus::fake();
    Storage::fake('local');
    Http::preventStrayRequests();
    Http::fake(['*' => Http::response("#EXTM3U\n#EXTINF:-1 group-title=\"News\",One\nhttps://media.invalid/one.ts\n")]);

    $this->user = User::factory()->create();
    $this->admin = User::factory()->admin()->create();
    $this->localFile = tempnam(sys_get_temp_dir(), 'source-');
    file_put_contents($this->localFile, "APP_KEY=base64:secret\n");
});

afterEach(function () {
    DB::purge('jobs');
    config(['database.connections.jobs.database' => database_path('jobs.sqlite')]);
    @unlink($this->jobsDb);
    @unlink($this->localFile);
});

function sourcePlaylist(User $owner, string $url): Playlist
{
    return Playlist::factory()->for($owner)->createQuietly([
        'source_type' => PlaylistSourceType::M3u,
        'xtream' => false,
        'url' => $url,
        'uploads' => null,
        'import_prefs' => ['preprocess' => false],
    ]);
}

function sourceEpg(User $owner, string $url): Epg
{
    return Epg::factory()->for($owner)->createQuietly([
        'url' => $url,
        'uploads' => null,
        'auto_resync_on_failure' => false,
    ]);
}

dataset('private urls', [
    'loopback' => 'http://127.0.0.1:6379/',
    'rfc1918' => 'http://192.168.1.10/source',
    'metadata' => 'http://169.254.169.254/latest/meta-data/',
    'ipv6 loopback' => 'http://[::1]/source',
]);

it('rejects a file url from a non-admin through the playlist api', function () {
    $playlist = sourcePlaylist($this->user, 'https://old.invalid/list.m3u');

    $this->actingAs($this->user, 'sanctum')
        ->patchJson("/playlist/{$playlist->uuid}", ['url' => "file://localhost{$this->localFile}", 'resync' => true])
        ->assertUnprocessable()
        ->assertJsonValidationErrors('url');

    expect($playlist->fresh()->url)->toBe('https://old.invalid/list.m3u');
    Bus::assertNotDispatched(ProcessM3uImport::class);
});

it('rejects a malformed url through the playlist api', function () {
    $playlist = sourcePlaylist($this->user, 'https://old.invalid/list.m3u');

    $this->actingAs($this->user, 'sanctum')
        ->patchJson("/playlist/{$playlist->uuid}", ['url' => ['https://new.invalid']])
        ->assertUnprocessable();
});

it('holds the playlist api to the allowed domains', function () {
    config(['dev.allowed_playlist_domains' => 'https://allowed.invalid/*']);
    $playlist = sourcePlaylist($this->user, 'https://allowed.invalid/old.m3u');
    $this->actingAs($this->user, 'sanctum');

    $this->patchJson("/playlist/{$playlist->uuid}", ['url' => 'https://other.invalid/list.m3u'])
        ->assertUnprocessable();
    $this->patchJson("/playlist/{$playlist->uuid}", ['url' => 'https://allowed.invalid/new.m3u'])
        ->assertOk();
});

it('does not import a local file into a non-admin playlist', function () {
    $playlist = sourcePlaylist($this->user, "file://localhost{$this->localFile}");

    (new ProcessM3uImport($playlist, force: true))->handle();

    expect($playlist->fresh()->status)->toBe(Status::Failed)
        ->and(Job::count())->toBe(0)
        ->and(Channel::count())->toBe(0);
});

it('still imports a local file into an admin playlist', function () {
    file_put_contents($this->localFile, "#EXTM3U\n#EXTINF:-1 group-title=\"News\",One\nhttps://media.invalid/one.ts\n");
    $playlist = sourcePlaylist($this->admin, $this->localFile);

    (new ProcessM3uImport($playlist, force: true))->handle();

    expect($playlist->fresh()->status)->not->toBe(Status::Failed)
        ->and(Job::count())->toBeGreaterThan(0);
});

it('does not cache a local file for a non-admin epg', function () {
    file_put_contents($this->localFile, '<?xml version="1.0"?><tv></tv>');

    expect(app(EpgCacheService::class)->cacheEpgData(sourceEpg($this->user, $this->localFile)))->toBeFalse()
        ->and(app(EpgCacheService::class)->cacheEpgData(sourceEpg($this->admin, $this->localFile)))->toBeTrue();
});

it('refuses private addresses for non-admin sources', function (string $url) {
    $playlist = sourcePlaylist($this->user, $url);
    $epg = sourceEpg($this->user, $url);

    (new ProcessM3uImport($playlist, force: true))->handle();
    (new ProcessEpgImport($epg, force: true))->handle(app(SchedulesDirectService::class));

    expect($playlist->fresh()->errors)->toContain(SOURCE_REFUSAL)
        ->and($epg->fresh()->errors)->toContain(SOURCE_REFUSAL);
    Http::assertNothingSent();
    Storage::disk('local')->assertMissing($epg->file_path);
})->with('private urls');

it('fetches private addresses for admins and when ALLOW_PRIVATE_SOURCE_URLS is set', function (bool $asAdmin) {
    config(['proxy.allow_private_source_urls' => ! $asAdmin]);
    $owner = $asAdmin ? $this->admin : $this->user;

    (new ProcessM3uImport(sourcePlaylist($owner, 'http://192.168.1.10/list.m3u'), force: true))->handle();
    (new ProcessEpgImport(sourceEpg($owner, 'http://192.168.1.10/guide.xml'), force: true))->handle(app(SchedulesDirectService::class));

    Http::assertSentCount(2);
})->with(['admin' => true, 'environment' => false]);

it('follows the allow_private_sources setting unless ALLOW_PRIVATE_SOURCE_URLS is set', function () {
    // Playlists and EPGs only: servers and channels have their own setting
    setAllowPrivateAddresses(true);
    $settings = app(GeneralSettings::class);
    config(['proxy.allow_private_source_urls' => null]);

    expect(PrivateNetworkGuard::allowsPrivateSources($this->user))->toBeFalse();

    $settings->allow_private_sources = true;
    $settings->save();
    expect(PrivateNetworkGuard::allowsPrivateSources($this->user))->toBeTrue();

    config(['proxy.allow_private_source_urls' => false]);
    expect(PrivateNetworkGuard::allowsPrivateSources($this->user))->toBeFalse();
});

it('still fetches public addresses for non-admins', function () {
    (new ProcessM3uImport(sourcePlaylist($this->user, 'http://93.184.216.34/list.m3u'), force: true))->handle();

    Http::assertSentCount(1);
});

it('guards redirect hops and the connected address', function () {
    $options = PrivateNetworkGuard::sourceRequestOptions('http://93.184.216.34/list.m3u', $this->user);
    $followRedirect = fn (string $to) => $options['allow_redirects']['on_redirect'](new Request('GET', 'http://93.184.216.34'), new Response(302), new Uri($to));

    $followRedirect('http://93.184.216.34/moved.m3u');

    expect(fn () => $followRedirect('http://127.0.0.1/secret'))->toThrow(InvalidArgumentException::class, SOURCE_REFUSAL)
        ->and($options['curl'][CURLOPT_PREREQFUNCTION](curl_init(), '127.0.0.1', '127.0.0.1', 80, 1234))->toBe(CURL_PREREQFUNC_ABORT);
});
