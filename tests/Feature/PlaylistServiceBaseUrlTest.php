<?php

use App\Services\PlaylistService;
use Illuminate\Foundation\Testing\RefreshDatabase;

uses(RefreshDatabase::class);

beforeEach(function () {
    config(['proxy.url_override' => null]);
});

it('adds APP_PORT to an HTTP APP_URL that does not name it', function () {
    config(['app.url' => 'http://192.168.1.50', 'app.port' => 36400]);

    expect(PlaylistService::getBaseUrl('live/a'))->toBe('http://192.168.1.50:36400/live/a');
});

it('leaves out port 80, HTTP\'s default', function (int|string $port) {
    config(['app.url' => 'http://tv.example.com/', 'app.port' => $port]);

    expect(PlaylistService::getBaseUrl())->toBe('http://tv.example.com');
})->with([80, '80']);

it('leaves an HTTPS APP_URL as it is', function () {
    config(['app.url' => 'https://tv.example.com', 'app.port' => 36400]);

    expect(PlaylistService::getBaseUrl())->toBe('https://tv.example.com');
});
