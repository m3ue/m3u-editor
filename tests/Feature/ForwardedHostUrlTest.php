<?php

declare(strict_types=1);

use App\Providers\AppServiceProvider;
use Illuminate\Http\Request;
use Illuminate\Support\Facades\URL;

afterEach(function () {
    Request::setTrustedProxies([], -1);
});

/**
 * The root URL the app boots with for a request with these headers.
 *
 * @param  array<string, string>  $headers
 */
function forwardedHostRootUrl(array $headers): string
{
    $server = ['REMOTE_ADDR' => '172.18.0.2'];
    foreach ($headers as $name => $value) {
        $server['HTTP_'.strtoupper(str_replace('-', '_', $name))] = $value;
    }
    $request = Request::create('/', 'GET', server: $server);

    app()->instance('request', $request);
    URL::setRequest($request);
    // Console runs force APP_URL as the root
    URL::forceRootUrl(null);

    $provider = new AppServiceProvider(app());
    (fn () => $this->configureDynamicHttpsDetection())->call($provider);

    return url('');
}

it('builds URLs from the request host without forwarded headers', function () {
    expect(forwardedHostRootUrl(['Host' => 'editor.test:36400']))->toBe('http://editor.test:36400');
});

it('builds URLs from a reverse proxy forwarded host, port and prefix', function (array $headers, string $expected) {
    expect(forwardedHostRootUrl($headers))->toBe($expected);
})->with([
    'host' => [['Host' => '10.0.0.5:36400', 'X-Forwarded-Host' => 'tv.example.com', 'X-Forwarded-Proto' => 'https'], 'https://tv.example.com'],
    'host with port' => [['Host' => '10.0.0.5:36400', 'X-Forwarded-Host' => 'tv.example.com:8443', 'X-Forwarded-Proto' => 'https'], 'https://tv.example.com:8443'],
    'port wins' => [['Host' => '10.0.0.5:36400', 'X-Forwarded-Host' => 'tv.example.com:9000', 'X-Forwarded-Port' => '8080'], 'http://tv.example.com:8080'],
    'https port' => [['Host' => 'editor.test:36400', 'X-Forwarded-Port' => '443'], 'https://editor.test'],
    'first of several' => [['Host' => 'editor.test', 'X-Forwarded-Host' => 'a.example.com, b.example.com'], 'http://a.example.com'],
    'prefix' => [['Host' => 'editor.test:36400', 'X-Forwarded-Prefix' => '/m3u/'], 'http://editor.test:36400/m3u'],
]);

it('keeps the client address untrusted', function () {
    forwardedHostRootUrl(['Host' => 'editor.test', 'X-Forwarded-For' => '9.9.9.9']);

    expect(request()->ip())->toBe('172.18.0.2');
});
