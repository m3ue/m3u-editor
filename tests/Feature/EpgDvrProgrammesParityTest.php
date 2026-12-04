<?php

/**
 * Golden-file test shared with the Rust worker (rust-worker/tests/dvr_programmes_parity.rs). Both
 * build the cache for tests/Fixtures/epg-dvr-parity/guide.xml, read the DVR rows back with "now"
 * pinned, and must produce exactly expected.json. The worker owns the DVR population; here the
 * golden file holds the tests' own PHP builder (Tests\Support\PhpEpgCacheBuilder) to the rows
 * the worker writes.
 */

use App\Models\Epg;
use App\Models\User;
use Carbon\Carbon;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Storage;
use Tests\Support\PhpEpgCacheBuilder;

beforeEach(function () {
    Storage::fake('local');
    $this->previousTimezone = date_default_timezone_get();
    $this->previousConfigTimezone = config('app.timezone');
    date_default_timezone_set('America/Denver');
    config(['app.timezone' => 'America/Denver']);
    Carbon::setTestNow(Carbon::parse('2026-01-10 12:00:00', 'America/Denver'));
});

afterEach(function () {
    Carbon::setTestNow();
    date_default_timezone_set($this->previousTimezone);
    config(['app.timezone' => $this->previousConfigTimezone]);
});

it('populates the DVR programmes exactly as the golden file describes', function () {
    $path = base_path('tests/Fixtures/epg-dvr-parity/expected.json');
    $epg = Epg::factory()->for(User::factory())->createQuietly([
        'url' => base_path('tests/Fixtures/epg-dvr-parity/guide.xml'),
        'uploads' => null,
    ]);
    $service = app(PhpEpgCacheBuilder::class);

    expect($service->cacheEpgData($epg))->toBeTrue();
    (fn () => $this->writeDvrProgrammes($epg))->call($service);

    $rows = DB::table('epg_programmes')->where('epg_id', $epg->id)->orderBy('id')->get()
        ->map(fn (object $row): array => [
            'epg_channel_id' => $row->epg_channel_id,
            'title' => $row->title,
            'subtitle' => $row->subtitle,
            'description' => $row->description,
            'category' => $row->category,
            'start_time' => $row->start_time,
            'end_time' => $row->end_time,
            'episode_num' => $row->episode_num,
            'season' => $row->season === null ? null : (int) $row->season,
            'episode' => $row->episode === null ? null : (int) $row->episode,
            'is_new' => (bool) $row->is_new,
            'previously_shown' => (bool) $row->previously_shown,
            'premiere' => (bool) $row->premiere,
            'icon' => $row->icon,
            'rating' => $row->rating,
        ])
        ->all();
    $actual = ['timezone' => 'America/Denver', 'now' => now()->toIso8601String(), 'rows' => $rows];

    expect($actual)->toBe(json_decode(file_get_contents($path), true));
});
