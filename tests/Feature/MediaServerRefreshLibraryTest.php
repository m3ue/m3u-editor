<?php

/**
 * A media server's library scan (refreshLibrary()): a refused request is reported with its
 * status rather than thrown, and a Plex section that fails doesn't stop the others.
 */

use App\Models\MediaServerIntegration;
use App\Services\EmbyJellyfinService;
use App\Services\PlexService;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();
});

it('reports the status of a refused Emby library refresh', function () {
    Http::fake(['http://emby.test:8096/Library/Refresh' => Http::response('', 403)]);
    $integration = MediaServerIntegration::factory()->create(['type' => 'emby', 'host' => 'emby.test', 'port' => 8096, 'ssl' => false]);

    expect(EmbyJellyfinService::make($integration)->refreshLibrary())
        ->toBe(['success' => false, 'message' => 'Server returned status: 403']);
});

it('refreshes the other Plex sections when one fails, naming it', function () {
    Http::fake([
        'http://plex.test:32400/library/sections/1/refresh' => Http::response(),
        'http://plex.test:32400/library/sections/3/refresh' => Http::response('', 500),
        'http://plex.test:32400/library/sections/4/refresh' => Http::response(),
        'http://plex.test:32400/library/sections' => Http::response(['MediaContainer' => ['Directory' => [
            ['key' => '1', 'type' => 'movie', 'title' => 'Movies'],
            ['key' => '2', 'type' => 'artist', 'title' => 'Music'],
            ['key' => '3', 'type' => 'show', 'title' => 'Shows'],
            ['key' => '4', 'type' => 'show', 'title' => 'Kids'],
        ]]]),
    ]);
    $integration = MediaServerIntegration::factory()->create(['type' => 'plex', 'host' => 'plex.test', 'port' => 32400, 'ssl' => false]);

    expect(PlexService::make($integration)->refreshLibrary())
        ->toBe(['success' => true, 'message' => 'Library refresh triggered for 2 section(s). Failed: Shows']);
    Http::assertNotSent(fn ($request) => str_contains($request->url(), '/sections/2/'));
});
