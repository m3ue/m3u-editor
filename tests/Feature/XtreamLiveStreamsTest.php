<?php

use App\Services\XtreamService;
use Illuminate\Support\Facades\Http;

beforeEach(function () {
    config(['cache.default' => 'array']);
    Http::preventStrayRequests();
    Http::fake(['*' => Http::response([['stream_id' => 1, 'name' => 'Channel One']])]);

    $this->xtream = XtreamService::make(xtream_config: [
        'url' => 'http://provider.example.com:8080',
        'username' => 'user',
        'password' => 'pass',
    ], retryLimit: 1);
});

it('requests every live stream when no category is given', function () {
    expect($this->xtream->getLiveStreams())->toHaveCount(1);

    Http::assertSent(fn ($request): bool => $request['action'] === 'get_live_streams'
        && ! isset($request['category_id']));
});

it('filters live streams by category when one is given', function () {
    $this->xtream->getLiveStreams('42');

    Http::assertSent(fn ($request): bool => $request['action'] === 'get_live_streams'
        && $request['category_id'] === '42');
});
