<?php

/**
 * Golden-file test shared with the Rust worker (rust-worker/tests/epg_cache_parity.rs), so the
 * PHP and Rust EPG cache builds can't drift apart. Both build the caches for the fixtures in
 * tests/Fixtures/epg-cache-parity and must produce exactly what the golden files record: the
 * raw channels.json, every programmes.sqlite row in insertion order, and the counts. PHP is
 * the reference: after an intentional change to EpgCacheService's parse, regenerate with
 * `PARITY_REGENERATE=1 php artisan test --filter=EpgCacheParity` and update the Rust worker
 * until its parity test passes too.
 */

use App\Models\Epg;
use App\Models\User;
use App\Services\EpgCacheService;
use Illuminate\Support\Facades\Storage;

beforeEach(function () {
    Storage::fake('local');
    $this->previousTimezone = date_default_timezone_get();
    // Per-day buckets follow the app timezone; a non-UTC one exercises the conversion
    date_default_timezone_set('America/Denver');
});

afterEach(function () {
    date_default_timezone_set($this->previousTimezone);
});

/**
 * Builds the cache for a fixture with the real EpgCacheService and returns what it wrote.
 *
 * @return array{channels_json: string, programmes: list<array{0: string, 1: string, 2: int, 3: int|null, 4: string}>, total_channels: int, total_programmes: int, date_range: array{min_date: ?string, max_date: ?string}}
 */
function buildParityCache(string $fixture): array
{
    $epg = Epg::factory()->for(User::factory())->createQuietly([
        'url' => base_path("tests/Fixtures/epg-cache-parity/{$fixture}"),
        'uploads' => null,
    ]);

    expect(app(EpgCacheService::class)->cacheEpgData($epg))->toBeTrue();

    $cacheDir = "epg-cache/{$epg->uuid}/v2";
    $pdo = new PDO('sqlite:'.Storage::disk('local')->path("{$cacheDir}/programmes.sqlite"));
    $programmes = array_map(
        fn (array $row): array => [$row['channel_id'], $row['date'], (int) $row['start_ts'], $row['stop_ts'] === null ? null : (int) $row['stop_ts'], $row['data']],
        $pdo->query('SELECT channel_id, date, start_ts, stop_ts, data FROM programmes ORDER BY rowid')->fetchAll(PDO::FETCH_ASSOC),
    );
    $meta = $epg->fresh()->cache_meta;

    return [
        'channels_json' => Storage::disk('local')->get("{$cacheDir}/channels.json"),
        'programmes' => $programmes,
        'total_channels' => $meta['total_channels'],
        'total_programmes' => $meta['total_programmes'],
        'date_range' => $meta['programme_date_range'],
    ];
}

function assertMatchesGolden(array $actual, string $golden): void
{
    $path = base_path("tests/Fixtures/epg-cache-parity/{$golden}");

    if (env('PARITY_REGENERATE')) {
        file_put_contents($path, json_encode($actual, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE)."\n");
    }

    expect($actual)->toBe(json_decode(file_get_contents($path), true));
}

it('builds the parity fixture cache exactly as the golden file describes', function () {
    assertMatchesGolden(['timezone' => 'America/Denver', ...buildParityCache('guide.xml')], 'expected.json');
});

it('batches a large channels.json exactly as the golden file describes', function () {
    $cache = buildParityCache('batches.xml.gz');

    assertMatchesGolden([
        'timezone' => 'America/Denver',
        'channels_json_sha256' => hash('sha256', $cache['channels_json']),
        'channels_json_bytes' => strlen($cache['channels_json']),
        'programmes' => $cache['programmes'],
        'total_channels' => $cache['total_channels'],
        'total_programmes' => $cache['total_programmes'],
        'date_range' => $cache['date_range'],
    ], 'expected-batches.json');
});
