<?php

use App\Enums\Status;
use App\Jobs\ProbeChannelStreamsChunk;
use App\Jobs\ProbeStreamsChunk;
use App\Jobs\ProcessChannelScrubberChunk;
use App\Jobs\ProcessM3uImportSeriesChunk;
use App\Models\Channel;
use App\Models\ChannelScrubber;
use App\Models\ChannelScrubberLog;
use App\Models\Playlist;
use App\Models\User;
use App\Settings\GeneralSettings;
use App\Support\ProviderRequestScope;
use App\Traits\ProviderRequestDelay;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\File;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Notification;
use Illuminate\Support\Sleep;

function scopedProviderLimiter(): object
{
    return new class
    {
        use ProviderRequestDelay {
            acquireProviderRequestSlot as public acquire;
            releaseProviderRequestSlot as public release;
            withProviderThrottling as public run;
        }
    };
}

beforeEach(function () {
    Bus::fake();
    Notification::fake();
    Http::preventStrayRequests();
    Cache::flush();
    Sleep::fake();

    $this->fakeBin = storage_path('app/testing-provider-scope-ffprobe');
    File::ensureDirectoryExists($this->fakeBin);
    File::put($this->fakeBin.'/ffprobe', <<<'SH'
#!/bin/sh
echo '{"streams":[{"codec_type":"video","codec_name":"h264","width":1920,"height":1080}]}'
SH);
    chmod($this->fakeBin.'/ffprobe', 0755);
    $this->originalPath = getenv('PATH');
    putenv('PATH='.$this->fakeBin.PATH_SEPARATOR.$this->originalPath);

    $settings = Mockery::mock(GeneralSettings::class)->makePartial();
    $settings->enable_provider_request_delay = true;
    $settings->provider_max_concurrent_requests = 1;
    $settings->provider_request_delay_ms = 0;
    app()->instance(GeneralSettings::class, $settings);
});

afterEach(function () {
    Sleep::fake(false);
    putenv('PATH='.$this->originalPath);
    File::deleteDirectory($this->fakeBin);
});

it('uses the same scope for API, playlist, EPG and stream URLs for one account', function (string $url) {
    expect(ProviderRequestScope::key($url))->toBe(ProviderRequestScope::key([
        'url' => 'https://provider.test', 'username' => 'user+name', 'password' => 'pass%word',
    ]));
})->with([
    'API query' => 'https://provider.test/player_api.php?username=user%2Bname&password=pass%25word&action=get_series',
    'M3U query' => 'https://provider.test/get.php?password=pass%25word&username=user%2Bname&type=m3u_plus',
    'EPG query' => 'https://provider.test/xmltv.php?username=user%2Bname&password=pass%25word',
    'live stream' => 'https://provider.test/live/user%2Bname/pass%25word/123.ts',
    'movie stream' => 'https://provider.test/movie/user%2Bname/pass%25word/456.mp4',
    'series stream' => 'https://provider.test/series/user%2Bname/pass%25word/789.mkv',
    'prefixless live' => 'https://provider.test/user%2Bname/pass%25word/123.ts',
    'M3U path' => 'https://provider.test/playlist/user%2Bname/pass%25word/m3u_plus',
    'basic auth' => 'https://user%2Bname:pass%25word@provider.test/guide.xml',
    'normalised origin' => 'HTTPS://PROVIDER.TEST:443/player_api.php?username=user%2Bname&password=pass%25word',
    'normalised stream origin' => 'HTTPS://PROVIDER.TEST:443/live/user%2Bname/pass%25word/123.ts',
]);

it('keeps different provider origins and accounts independent', function (array $other) {
    $account = ['url' => 'https://provider.test', 'username' => 'user', 'password' => 'pass'];
    expect(ProviderRequestScope::key($other))->not->toBe(ProviderRequestScope::key($account));
})->with([
    'another provider, same credentials' => [['url' => 'https://other.test', 'username' => 'user', 'password' => 'pass']],
    'another port' => [['url' => 'https://provider.test:8443', 'username' => 'user', 'password' => 'pass']],
    'another account' => [['url' => 'https://provider.test', 'username' => 'other', 'password' => 'pass']],
    'another password' => [['url' => 'https://provider.test', 'username' => 'user', 'password' => 'other']],
]);

it('groups public and unrecognised token URLs by origin', function () {
    expect(ProviderRequestScope::key('https://provider.test/feed.xml?token=one'))
        ->toBe(ProviderRequestScope::key('https://provider.test/other.m3u?token=two'))
        ->not->toBe(ProviderRequestScope::key('https://other.test/feed.xml'));
});

it('retains the shared fallback for callers without a usable provider', function (?string $url) {
    expect(ProviderRequestScope::key($url))->toBe('provider_concurrent_requests');
})->with([null, '', '/local/playlist.m3u', 'http://host:invalid']);

it('does not expose credentials or URLs in cache keys', function () {
    $key = ProviderRequestScope::key('https://provider.test/live/private-user/private-password/1.ts');
    expect($key)->toMatch('/^provider_concurrent_requests:[a-f0-9]{64}$/')
        ->not->toContain('private-user', 'private-password', 'provider.test');
});

it('handles malformed query credentials conservatively', function () {
    expect(ProviderRequestScope::key('https://provider.test/get.php?username[]=user&password=pass'))
        ->toBe(ProviderRequestScope::key('https://provider.test'));
});

it('allows a different provider to run while one providers slot is held', function () {
    $limiter = scopedProviderLimiter();
    $first = $limiter->acquire('https://first.test/live/user/pass/1.ts');
    Sleep::whenFakingSleep(fn () => throw new RuntimeException('An unrelated provider was blocked.'));

    try {
        expect($limiter->run(fn () => 'completed', 'https://second.test/player_api.php?username=user&password=pass'))->toBe('completed');
        Sleep::assertNeverSlept();
        expect((int) Cache::get(ProviderRequestScope::key('https://first.test/live/user/pass/1.ts').':count'))->toBe(1);
    } finally {
        $limiter->release($first);
    }
});

it('makes separate playlists sharing credentials wait for the same slot', function () {
    $config = ['url' => 'https://provider.test', 'username' => 'shared', 'password' => 'pass'];
    $firstPlaylist = Playlist::factory()->make(['user_id' => 1, 'xtream_config' => $config]);
    $secondPlaylist = Playlist::factory()->make(['user_id' => 2, 'xtream_config' => $config]);
    $first = scopedProviderLimiter();
    $second = scopedProviderLimiter();
    $slot = $first->acquire($firstPlaylist->xtream_config);
    $called = false;

    Sleep::whenFakingSleep(function () use ($first, $slot, &$called) {
        expect($called)->toBeFalse();
        $first->release($slot);
    });
    $second->run(function () use (&$called) {
        $called = true;
    }, $secondPlaylist->xtream_config);

    expect($called)->toBeTrue();
    Sleep::assertSleptTimes(1);
    expect((int) Cache::get(ProviderRequestScope::key($config).':count'))->toBe(0);
});

it('shares the configured number of slots between API calls and probes', function () {
    app(GeneralSettings::class)->provider_max_concurrent_requests = 2;
    $limiter = scopedProviderLimiter();
    $api = 'https://provider.test/player_api.php?username=user&password=pass';
    $stream = 'https://provider.test/live/user/pass/1.ts';
    $one = $limiter->acquire($api);
    $two = $limiter->acquire($stream);
    $count = ProviderRequestScope::key($api).':count';
    expect((int) Cache::get($count))->toBe(2);
    Sleep::whenFakingSleep(fn () => $limiter->release($one));

    $limiter->run(fn () => expect((int) Cache::get($count))->toBe(2), $stream);
    Sleep::assertSleptTimes(1);
    expect((int) Cache::get($count))->toBe(1);
    $limiter->release($two);
    expect((int) Cache::get($count))->toBe(0);
});

it('releases only the acquired providers slot when a callback throws', function () {
    $limiter = scopedProviderLimiter();
    $other = $limiter->acquire('https://other.test/feed');
    expect(fn () => $limiter->run(fn () => throw new RuntimeException('failed'), 'https://provider.test/feed'))
        ->toThrow(RuntimeException::class, 'failed');
    expect((int) Cache::get(ProviderRequestScope::key('https://provider.test/feed').':count'))->toBe(0)
        ->and((int) Cache::get(ProviderRequestScope::key('https://other.test/feed').':count'))->toBe(1);
    $limiter->release($other);
});

it('applies provider scoping in the actual series import job', function (bool $sameProvider) {
    $user = User::factory()->create();
    $playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($user)->create([
        'xtream' => true,
        'xtream_config' => ['url' => 'https://provider.test', 'username' => 'user', 'password' => 'pass'],
    ]));
    $limiter = scopedProviderLimiter();
    $slot = $limiter->acquire($sameProvider ? 'https://provider.test/live/user/pass/1.ts' : 'https://other.test/live/user/pass/1.ts');
    Sleep::whenFakingSleep(function () use ($sameProvider, $limiter, $slot) {
        expect($sameProvider)->toBeTrue();
        Http::assertNothingSent();
        $limiter->release($slot);
    });
    Http::fake(['provider.test/*' => Http::response([])]);

    try {
        (new ProcessM3uImportSeriesChunk(
            payload: ['categoryId' => 5, 'categoryName' => 'Series', 'playlistId' => $playlist->id],
            batchCount: 1, batchNo: 'provider-scope-test', index: 0,
        ))->handle();
        Http::assertSentCount(1);
        Sleep::assertSleptTimes($sameProvider ? 1 : 0);
    } finally {
        if (! $sameProvider) {
            $limiter->release($slot);
        }
    }
})->with(['shared account' => true, 'independent provider' => false]);

it('scopes a scrubber to the actual custom stream URL', function (bool $sameProvider, string $checkMethod) {
    $user = User::factory()->create();
    $playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($user)->create([
        'xtream_config' => ['url' => 'https://original.test', 'username' => 'original', 'password' => 'pass'],
    ]));
    $channel = Channel::withoutEvents(fn () => Channel::factory()->create([
        'user_id' => $user->id, 'playlist_id' => $playlist->id, 'group_id' => null,
        'url' => 'https://original.test/live/original/pass/1.ts',
        'url_custom' => 'https://custom.test/live/custom/pass/2.ts',
    ]));
    $scrubber = ChannelScrubber::withoutEvents(fn () => ChannelScrubber::create([
        'name' => 'Scope test', 'uuid' => fake()->uuid(), 'status' => Status::Processing,
        'user_id' => $user->id, 'playlist_id' => $playlist->id, 'progress' => 0,
    ]));
    $log = ChannelScrubberLog::create([
        'channel_scrubber_id' => $scrubber->id, 'user_id' => $user->id,
        'playlist_id' => $playlist->id, 'status' => 'processing',
    ]);
    $limiter = scopedProviderLimiter();
    $slot = $limiter->acquire($sameProvider ? 'https://custom.test/player_api.php?username=custom&password=pass' : $playlist->xtream_config);
    Sleep::whenFakingSleep(function () use ($sameProvider, $limiter, $slot) {
        expect($sameProvider)->toBeTrue();
        Http::assertNothingSent();
        $limiter->release($slot);
    });
    Http::fake(['custom.test/*' => Http::response('', 200)]);

    try {
        Channel::withoutEvents(fn () => (new ProcessChannelScrubberChunk(
            channelIds: [$channel->id], scrubberId: $scrubber->id, logId: $log->id,
            checkMethod: $checkMethod, batchNo: $scrubber->uuid, totalChannels: 1,
        ))->handle());
        expect($channel->fresh()->last_scrubber_live)->toBeTrue();
        Http::assertSentCount($checkMethod === 'http' ? 1 : 0);
        Sleep::assertSleptTimes($sameProvider ? 1 : 0);
    } finally {
        if (! $sameProvider) {
            $limiter->release($slot);
        }
    }
})->with(['shared custom account' => true, 'independent custom provider' => false])->with(['http', 'ffprobe']);

it('scopes metadata probes to their stream account', function (string $jobClass, bool $sameProvider) {
    $user = User::factory()->create();
    $playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($user)->create());
    $channel = Channel::withoutEvents(fn () => Channel::factory()->create([
        'user_id' => $user->id, 'playlist_id' => $playlist->id, 'group_id' => null,
        'url' => 'https://original.test/live/original/pass/1.ts',
        'url_custom' => 'https://custom.test/live/custom/pass/2.ts',
    ]));
    $limiter = scopedProviderLimiter();
    $slot = $limiter->acquire($sameProvider ? 'https://custom.test/player_api.php?username=custom&password=pass' : 'https://other.test/feed');
    Sleep::whenFakingSleep(function () use ($sameProvider, $limiter, $slot) {
        expect($sameProvider)->toBeTrue();
        $limiter->release($slot);
    });

    try {
        (new $jobClass(channelIds: [$channel->id]))->handle();
        expect($channel->fresh()->stream_stats)->not->toBeEmpty();
        Sleep::assertSleptTimes($sameProvider ? 1 : 0);
        Http::assertNothingSent();
    } finally {
        if (! $sameProvider) {
            $limiter->release($slot);
        }
    }
})->with([ProbeChannelStreamsChunk::class, ProbeStreamsChunk::class])->with([true, false]);
