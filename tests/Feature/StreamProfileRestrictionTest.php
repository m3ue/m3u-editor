<?php

use App\Models\StreamProfile;
use App\Models\User;
use App\Services\M3uProxyService;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Http\Client\Request;
use Illuminate\Support\Facades\Http;

uses(RefreshDatabase::class);

it('has the proxy restrict FFmpeg profiles that an admin did not write', function (bool $isAdmin) {
    Http::fake(['*' => Http::response(['stream_id' => 'abc'])]);
    $profile = StreamProfile::factory()->create([
        'user_id' => User::factory()->create(['is_admin' => $isAdmin])->id,
        'backend' => 'ffmpeg',
        'args' => '-i {input_url} -f mpegts {output_args}',
    ]);

    $create = new ReflectionMethod(M3uProxyService::class, 'createTranscodedStream');
    $create->invoke(app(M3uProxyService::class), 'http://provider.test/1.ts', $profile);

    Http::assertSent(fn (Request $request) => str_ends_with($request->url(), '/transcode')
        && $request['restrict_profile'] === ! $isAdmin);
})->with(['admin' => true, 'other user' => false]);
