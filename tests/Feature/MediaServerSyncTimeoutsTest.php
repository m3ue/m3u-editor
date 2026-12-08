<?php

use App\Jobs\SyncMediaServer;
use App\Models\MediaServerIntegration;
use App\Models\User;
use App\Services\EmbyJellyfinService;
use App\Services\RustWorker;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Http\Client\Request;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Sleep;

uses(RefreshDatabase::class);

function syncTimeoutsEmbyIntegration(): MediaServerIntegration
{
    return new MediaServerIntegration([
        'type' => 'emby',
        'host' => 'emby.local',
        'port' => 8096,
        'ssl' => false,
        'api_key' => 'emby-token',
    ]);
}

it('hands the worker the sync timeout from config, which also bounds its per-integration lock', function () {
    config(['dev.media_server_sync_timeout' => 3600]);
    $integration = syncTimeoutsEmbyIntegration();
    $integration->fill(['name' => 'Emby', 'enabled' => true, 'user_id' => User::factory()->create()->id])->saveQuietly();

    (new SyncMediaServer($integration->id))->handle();

    expect(collect(app(RustWorker::class)->pushed)->firstWhere('job', 'media-server.sync')['data']['timeout'])->toBe(3600);
});

it('uses the configured request timeout for media server requests', function () {
    config(['dev.media_server_request_timeout' => 120]);

    $client = (new ReflectionMethod(EmbyJellyfinService::class, 'client'))
        ->invoke(EmbyJellyfinService::make(syncTimeoutsEmbyIntegration()));

    expect($client->getOptions()['timeout'])->toBe(120);
});

it('fetches an Emby library page by page instead of in one request', function () {
    $total = 450;

    Http::fake(['http://emby.local:8096/Items*' => function (Request $request) use ($total) {
        $start = (int) $request['StartIndex'];
        $count = max(0, min((int) $request['Limit'], $total - $start));

        return Http::response([
            'Items' => array_map(fn (int $i): array => ['Id' => "m{$i}"], range($start, $start + $count - 1)),
            'TotalRecordCount' => $total,
        ]);
    }]);

    $movies = EmbyJellyfinService::make(syncTimeoutsEmbyIntegration())->fetchMovies();

    expect($movies)->toHaveCount($total)
        ->and($movies->pluck('Id')->unique())->toHaveCount($total);

    Http::assertSentCount(3);
    Http::assertSent(fn (Request $request): bool => (int) $request['StartIndex'] === 400 && (int) $request['Limit'] === 200);
});

it('throws instead of returning an empty library when a page fails', function () {
    Sleep::fake();
    Http::fake(['http://emby.local:8096/Items*' => Http::response('timeout', 504)]);

    EmbyJellyfinService::make(syncTimeoutsEmbyIntegration())->fetchMovies();
})->throws(RuntimeException::class, 'Failed to fetch movies');

it('throws when an Emby episode request fails', function () {
    Sleep::fake();
    Http::fake(['http://emby.local:8096/Shows/*' => Http::response('error', 500)]);

    EmbyJellyfinService::make(syncTimeoutsEmbyIntegration())->fetchEpisodes('series-1', 'season-1');
})->throws(RuntimeException::class, 'Failed to fetch episodes');
