<?php

use App\Enums\EpgSourceType;
use App\Models\Epg;
use App\Models\User;
use App\Services\SchedulesDirectService;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Http\Client\Request;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Storage;
use Illuminate\Support\Sleep;

uses(RefreshDatabase::class);

beforeEach(function () {
    fakeSchedulesDirectChangeDetection();
    Sleep::fake();
    Storage::fake('local');
    Http::preventStrayRequests();

    $this->user = User::factory()->create();
    $this->makeEpg = fn (array $lineupIds, array $attributes = []) => Epg::factory()->create([
        'user_id' => $this->user->id,
        'source_type' => EpgSourceType::SCHEDULES_DIRECT,
        'sd_username' => 'test@example.com',
        'sd_password' => 'password',
        'sd_token' => 'valid-token',
        'sd_token_expires_at' => now()->addHour(),
        'sd_lineup_ids' => $lineupIds,
        'sd_days_to_import' => 1,
        ...$attributes,
    ]);
});

/**
 * @return array{map: array<int, array<string, string>>, stations: array<int, array<string, string>>}
 */
function sdLineupResponse(array $stationIds): array
{
    return [
        'map' => array_map(fn (string $id) => ['stationID' => $id, 'channel' => $id], $stationIds),
        'stations' => array_map(fn (string $id) => ['stationID' => $id, 'name' => "Station {$id}", 'callsign' => "S{$id}"], $stationIds),
    ];
}

it('only removes lineups on delete that no other EPG on the account still uses', function () {
    $epg = ($this->makeEpg)(['USA-OWN', 'USA-SHARED']);
    ($this->makeEpg)(['USA-SHARED']);

    Http::fake([
        'json.schedulesdirect.org/20141201/lineups/*' => Http::response(['code' => 0, 'response' => 'OK']),
    ]);

    app(SchedulesDirectService::class)->removeConfiguredLineups($epg);

    Http::assertSent(fn (Request $request) => $request->method() === 'DELETE' && str_ends_with($request->url(), '/lineups/USA-OWN'));
    Http::assertNotSent(fn (Request $request) => str_ends_with($request->url(), '/lineups/USA-SHARED'));
});

it('backfills the lineup list from the legacy single lineup column', function () {
    $migration = require database_path('migrations/2026_09_28_120000_add_sd_lineup_ids_to_epgs_table.php');
    $migration->down();

    $epgId = Epg::factory()->create(['user_id' => $this->user->id, 'sd_lineup_id' => 'USA-LEGACY'])->id;
    $unconfiguredId = Epg::factory()->create(['user_id' => $this->user->id, 'sd_lineup_id' => null])->id;

    $migration->up();

    expect(Epg::find($epgId)->sd_lineup_ids)->toBe(['USA-LEGACY'])
        ->and(Epg::find($unconfiguredId)->sd_lineup_ids)->toBeNull();
});

/**
 * Fake SD where lineups listed in $unaddable aren't on the account and can't be added (slots full),
 * lineups in $failing return a server error, and every other lineup returns one station named after it.
 */
function sdFakeLineups(array $unaddable = [], array $failing = []): void
{
    Http::fake(function (Request $request) use ($unaddable, $failing) {
        $url = $request->url();

        if (str_contains($url, '/lineups/')) {
            $lineupId = basename($url);
            if (in_array($lineupId, $failing, true)) {
                return Http::response(['message' => 'Internal server error'], 500);
            }
            if (in_array($lineupId, $unaddable, true)) {
                return $request->method() === 'PUT'
                    ? Http::response(['code' => 2102, 'message' => 'Maximum number of lineups reached'], 400)
                    : Http::response(['code' => 2104, 'message' => 'Lineup not in account'], 400);
            }

            return Http::response(sdLineupResponse([$lineupId]));
        }
        if (str_ends_with($url, '/schedules')) {
            return Http::response([['stationID' => 'USA-GOOD', 'programs' => []]]);
        }

        return Http::response([]);
    });
}

it('restores the first selected lineup to the legacy column on rollback', function () {
    $migration = require database_path('migrations/2026_09_28_120000_add_sd_lineup_ids_to_epgs_table.php');
    $epgId = ($this->makeEpg)(['USA-FIRST', 'USA-SECOND'], ['sd_lineup_id' => 'USA-STALE'])->id;
    $clearedId = ($this->makeEpg)([], ['sd_lineup_id' => 'USA-STALE'])->id;

    $migration->down();

    expect(DB::table('epgs')->where('id', $epgId)->value('sd_lineup_id'))->toBe('USA-FIRST')
        ->and(DB::table('epgs')->where('id', $clearedId)->value('sd_lineup_id'))->toBeNull();

    $migration->up();
});
