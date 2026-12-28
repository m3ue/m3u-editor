<?php

use App\Models\Epg;
use App\Models\MediaServerIntegration;
use App\Services\EpgProgrammeStore;
use App\Settings\GeneralSettings;
use Carbon\Carbon;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Http\Client\Request;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Storage;
use Tests\TestCase;

/*
|--------------------------------------------------------------------------
| Test Case
|--------------------------------------------------------------------------
|
| The closure you provide to your test functions is always bound to a specific PHPUnit test
| case class. By default, that class is "PHPUnit\Framework\TestCase". Of course, you may
| need to change it using the "pest()" function to bind a different classes or traits.
|
*/

pest()->extend(TestCase::class)
    ->use(RefreshDatabase::class)
    // Fixtures use LAN addresses and `.test` hosts, which local PHP environments resolve to
    // loopback (ALLOW_PRIVATE_SOURCE_URLS in phpunit.xml is the same for playlist sources)
    ->beforeEach(fn () => setAllowPrivateAddresses(true))
    ->in('Feature', 'Unit');

/*
|--------------------------------------------------------------------------
| Expectations
|--------------------------------------------------------------------------
|
| When you're writing tests, you often need to check that values meet certain conditions. The
| "expect()" function gives you access to a set of "expectations" methods that you can use
| to assert different things. Of course, you may extend the Expectation API at any time.
|
*/

expect()->extend('toBeOne', function () {
    return $this->toBe(1);
});

/*
|--------------------------------------------------------------------------
| Functions
|--------------------------------------------------------------------------
|
| While Pest is very powerful out-of-the-box, you may have some testing code specific to your
| project that you don't want to repeat in every file. Here you can also expose helpers as
| global functions to help you to reduce the number of lines of code in your test files.
|
*/

function something()
{
    // ..
}

function setAllowPrivateAddresses(bool $allowed): void
{
    DB::table('settings')
        ->where('group', 'general')
        ->where('name', 'allow_private_addresses')
        ->update(['payload' => json_encode($allowed)]);

    // Migrating, which a run's first test does, loads the settings before this
    app()->forgetInstance(GeneralSettings::class);
}

/**
 * Fake the SchedulesDirect change-detection endpoints a sync calls first:
 * /status lists no lineups, so every lineup downloads, and /schedules/md5
 * reports a new MD5 for every requested station-day, so every station-day
 * downloads. Register it before a test's own fakes so those still apply to
 * every other endpoint.
 */
function fakeSchedulesDirectChangeDetection(): void
{
    Http::fake([
        'json.schedulesdirect.org/20141201/status' => Http::response(['code' => 0, 'lineups' => []]),
        'json.schedulesdirect.org/20141201/schedules/md5' => fn (Request $request) => Http::response(
            collect($request->data())->mapWithKeys(fn (array $station) => [
                $station['stationID'] => collect($station['date'])
                    ->mapWithKeys(fn (string $date) => [$date => ['code' => 0, 'md5' => bin2hex(random_bytes(11))]])
                    ->all(),
            ])->all()
        ),
    ]);
}

/**
 * Seed an EPG's on-disk programme cache the way production writes it: a real
 * `programmes.sqlite` built through {@see EpgProgrammeStore}, plus a v2
 * `metadata.json`. Use this instead of hand-writing `programmes-{date}.jsonl`
 * fixtures so tests exercise the SQLite read path that `EpgCacheService` now
 * takes.
 *
 * Each entry is `[$epgChannelId, $programme]`; `$programme` needs at least a
 * `title` and a parseable `start` (and normally `stop`). The local `Y-m-d`
 * bucket and the start/stop unix timestamps are derived from those, mirroring
 * the XMLTV parser. Keys outside the canonical set (e.g. `id`, `lang`) are
 * stored and returned verbatim, matching the old JSONL behaviour. Call once
 * per EPG with every programme - a second call rebuilds the file from scratch.
 *
 * @param  iterable<array{0: string, 1: array<string, mixed>}>  $entries
 */
function seedEpgProgrammeCache(Epg $epg, iterable $entries): void
{
    $cacheDirectory = "epg-cache/{$epg->uuid}/v2";

    Storage::disk('local')->put("{$cacheDirectory}/metadata.json", json_encode([
        'cache_created' => time(),
        'cache_version' => 'v2',
    ], JSON_THROW_ON_ERROR));

    $store = new EpgProgrammeStore;
    $store->beginWrite(Storage::disk('local')->path("{$cacheDirectory}/programmes.sqlite"));

    try {
        foreach ($entries as [$channelId, $programme]) {
            $start = Carbon::parse($programme['start']);
            $stop = empty($programme['stop']) ? null : Carbon::parse($programme['stop']);

            $store->insert(
                $channelId,
                $start->format('Y-m-d'),
                $start->getTimestamp(),
                $stop?->getTimestamp(),
                $programme,
            );
        }

        $store->finish();
    } catch (Throwable $e) {
        $store->discard();
        throw $e;
    }
}

/**
 * Evaluate a config file (e.g. 'horizon') with the given env vars set, restoring
 * the previous values afterwards, so env-driven gating can be asserted per case.
 */
function configFileWith(string $name, array $env): array
{
    $previous = [];
    foreach ($env as $key => $value) {
        $previous[$key] = getenv($key);
        putenv("{$key}={$value}");
    }

    try {
        return require config_path("{$name}.php");
    } finally {
        foreach ($previous as $key => $value) {
            putenv($value === false ? $key : "{$key}={$value}");
        }
    }
}

function createEligiblePlexDvrIntegration(int $userId): MediaServerIntegration
{
    return MediaServerIntegration::withoutEvents(function () use ($userId) {
        return MediaServerIntegration::create([
            'name' => 'Managed Plex',
            'type' => 'plex',
            'host' => 'plex.example.com',
            'port' => 32400,
            'ssl' => false,
            'api_key' => 'test-token',
            'enabled' => true,
            'user_id' => $userId,
            'plex_management_enabled' => true,
            'plex_dvr_id' => 1,
            'plex_dvr_tuners' => [['device_key' => 'dev1', 'playlist_uuid' => 'uuid1']],
        ]);
    });
}

/**
 * A grayscale PNG of a few KB that declares [$side] x [$side] pixels, for
 * checking that oversized images are refused before GD decodes them.
 */
function oversizedPng(int $side = 4200): string
{
    $deflate = deflate_init(ZLIB_ENCODING_DEFLATE);
    $row = str_repeat("\0", $side + 1);
    $data = '';
    for ($y = 0; $y < $side; $y++) {
        $data .= deflate_add($deflate, $row, ZLIB_NO_FLUSH);
    }
    $data .= deflate_add($deflate, '', ZLIB_FINISH);
    $chunk = fn (string $type, string $body): string => pack('N', strlen($body)).$type.$body.pack('N', crc32($type.$body));

    return "\x89PNG\r\n\x1a\n"
        .$chunk('IHDR', pack('NNCCCCC', $side, $side, 8, 0, 0, 0, 0))
        .$chunk('IDAT', $data)
        .$chunk('IEND', '');
}
