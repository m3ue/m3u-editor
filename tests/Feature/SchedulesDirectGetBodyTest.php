<?php

use App\Enums\EpgSourceType;
use App\Models\Epg;
use App\Services\SchedulesDirectService;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Http\Client\Request;
use Illuminate\Support\Facades\Http;

uses(RefreshDatabase::class);

// SchedulesDirect's strict mode answers a GET that has a body with HTTP 403.

it('sends GET requests without a body', function (string $method, array $arguments, string $url) {
    Http::fake(['json.schedulesdirect.org/*' => Http::response(['code' => 0])]);

    (new SchedulesDirectService)->{$method}('token', ...$arguments);

    Http::assertSentCount(1);
    Http::assertSent(fn (Request $request) => $request->method() === 'GET'
        && $request->url() === "https://json.schedulesdirect.org/20141201{$url}"
        && $request->hasHeader('token', 'token')
        && $request->body() === '');
})->with([
    'status' => ['getStatus', [], '/status'],
    'account lineups' => ['getAccountLineups', [], '/lineups'],
    'user lineups' => ['getUserLineups', [], '/lineups'],
    'lineup' => ['getLineup', ['USA-NY12345-X'], '/lineups/USA-NY12345-X'],
    'lineup preview' => ['previewLineup', ['USA-NY12345-X'], '/lineups/preview/USA-NY12345-X'],
    'headends' => ['getHeadends', ['USA', '10001'], '/headends?country=USA&postalcode=10001'],
]);

it('retries a GET without a body or the debug header after code 2055', function (string $method, array $arguments, string $url) {
    Http::fake([
        'json.schedulesdirect.org/*' => Http::sequence()
            ->push(['code' => 2055, 'message' => 'Debug not enabled'])
            ->push(['code' => 0]),
    ]);
    $epg = Epg::factory()->create([
        'source_type' => EpgSourceType::SCHEDULES_DIRECT,
        'sd_debug' => true,
    ]);

    (new SchedulesDirectService)->setCurrentEpg($epg)->{$method}('token', ...$arguments);

    $requests = Http::recorded()->map(fn (array $pair) => $pair[0]);
    expect($requests)->toHaveCount(2)
        ->and($requests->map->url()->unique()->all())->toBe(["https://json.schedulesdirect.org/20141201{$url}"])
        ->and($requests->map->body()->all())->toBe(['', ''])
        ->and($requests[0]->hasHeader('RouteTo', 'debug'))->toBeTrue()
        ->and($requests[1]->hasHeader('RouteTo'))->toBeFalse();
})->with([
    'without parameters' => ['getStatus', [], '/status'],
    'with parameters' => ['getHeadends', ['USA', '10001'], '/headends?country=USA&postalcode=10001'],
]);
