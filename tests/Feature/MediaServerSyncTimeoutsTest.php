<?php

use App\Interfaces\MediaServer;
use App\Jobs\SyncMediaServer;
use App\Models\Channel;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\User;
use App\Services\EmbyJellyfinService;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Http\Client\Request;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Queue;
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

it('takes the sync job timeout and unique lock from config', function () {
    config(['dev.media_server_sync_timeout' => 3600]);

    $job = new SyncMediaServer(integrationId: 1);

    expect($job->timeout)->toBe(3600)
        ->and($job->uniqueFor)->toBe(3600);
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

describe('sync job', function () {
    beforeEach(function () {
        Queue::fake();
        $this->user = User::factory()->create();
        $this->playlist = Playlist::factory()->create(['user_id' => $this->user->id]);
        $this->integration = MediaServerIntegration::create([
            'name' => 'Emby',
            'type' => 'emby',
            'host' => '10.0.0.2',
            'port' => 8096,
            'api_key' => 'k',
            'enabled' => true,
            'ssl' => false,
            'genre_handling' => 'primary',
            'import_movies' => true,
            'import_series' => true,
            'user_id' => $this->user->id,
            'playlist_id' => $this->playlist->id,
        ]);
        $this->job = new SyncMediaServer($this->integration->id);
        $this->existingMovie = Channel::factory()->for($this->playlist)->createQuietly([
            'user_id' => $this->user->id,
            'is_vod' => true,
            'is_custom' => false,
            'import_batch_no' => 'previous-batch',
        ]);
    });

    it('lets a failed library fetch fail the sync before any cleanup runs', function () {
        $service = Mockery::mock(MediaServer::class);
        $service->shouldReceive('fetchMovies')->andThrow(new RuntimeException('Failed to fetch movies'));
        $service->shouldIgnoreMissing();

        expect(fn () => (new ReflectionMethod($this->job, 'syncMovies'))
            ->invoke($this->job, $this->integration, $this->playlist, $service))
            ->toThrow(RuntimeException::class, 'Failed to fetch movies');

        expect(Channel::whereKey($this->existingMovie->id)->exists())->toBeTrue();
    });

    it('keeps existing movies when some movies failed to sync this run', function () {
        (new ReflectionProperty($this->job, 'failedMovies'))->setValue($this->job, 1);

        (new ReflectionMethod($this->job, 'cleanupStaleRecords'))
            ->invoke($this->job, $this->integration, $this->playlist);

        expect(Channel::whereKey($this->existingMovie->id)->exists())->toBeTrue();
    });

    it('still removes stale movies after a clean sync', function () {
        (new ReflectionMethod($this->job, 'cleanupStaleRecords'))
            ->invoke($this->job, $this->integration, $this->playlist);

        expect(Channel::whereKey($this->existingMovie->id)->exists())->toBeFalse();
    });
});
