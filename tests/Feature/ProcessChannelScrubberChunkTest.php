<?php

use App\Enums\Status;
use App\Jobs\ProbeChannelStreams;
use App\Jobs\ProbeChannelStreamsChunk;
use App\Jobs\ProbeChannelStreamsComplete;
use App\Jobs\ProcessChannelScrubberChunk;
use App\Models\Channel;
use App\Models\ChannelFailover;
use App\Models\ChannelScrubber;
use App\Models\ChannelScrubberLog;
use App\Models\Group;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\User;
use App\Settings\GeneralSettings;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Config;
use Illuminate\Support\Facades\File;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Queue;

beforeEach(function () {
    Config::set('cache.default', 'array');
    Queue::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create());
    $this->group = Group::factory()->for($this->playlist)->create();

    $this->scrubber = ChannelScrubber::withoutEvents(fn () => ChannelScrubber::create([
        'name' => 'Test Scrubber',
        'uuid' => '00000000-0000-4000-8000-000000000001',
        'status' => Status::Processing,
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'progress' => 0,
    ]));

    $this->log = ChannelScrubberLog::create([
        'channel_scrubber_id' => $this->scrubber->id,
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'status' => 'processing',
    ]);

    $this->channel = function (array $attributes = []): Channel {
        return Channel::withoutEvents(fn () => Channel::factory()->create([
            'user_id' => $this->user->id,
            'playlist_id' => $this->playlist->id,
            'group_id' => null,
            ...$attributes,
        ]));
    };

    $this->handleChunk = fn (ProcessChannelScrubberChunk $chunk): mixed => Channel::withoutEvents(fn () => $chunk->handle());
});

// ──────────────────────────────────────────────────────────────────────────────
// ffprobe check method
// ──────────────────────────────────────────────────────────────────────────────

it('marks a channel dead via ffprobe when there is no URL', function () {
    $channel = ($this->channel)([
        'user_id' => $this->user->id,
        'group_id' => $this->group->id,
        'enabled' => true,
        'url' => null,
        'url_custom' => null,
        'stream_stats' => null,
    ]);

    ($this->handleChunk)(new ProcessChannelScrubberChunk(
        channelIds: [$channel->id],
        scrubberId: $this->scrubber->id,
        logId: $this->log->id,
        checkMethod: 'ffprobe',
        batchNo: $this->scrubber->uuid,
        totalChannels: 1,
    ));

    $channel->refresh();
    expect($channel->enabled)->toBeFalse();
    expect($channel->last_scrubber_live)->toBeFalse();
    expect($channel->last_scrubbed_at)->not->toBeNull();

    $this->assertDatabaseHas('channel_scrubber_log_channels', [
        'channel_scrubber_log_id' => $this->log->id,
        'channel_id' => $channel->id,
    ]);
});

it('marks a channel dead via ffprobe even when stream_stats are cached', function () {
    // Previously, cached stream_stats caused ensureStreamStats() to skip the network check,
    // producing false negatives for dead streams that had been probed before.
    // The new lightweight ffprobe probe always makes a fresh network call — cached stats
    // are irrelevant. A null URL with cached stats is still dead.
    $channel = ($this->channel)([
        'user_id' => $this->user->id,
        'group_id' => $this->group->id,
        'enabled' => true,
        'url' => null,
        'url_custom' => null,
        'stream_stats' => [
            ['stream' => ['codec_type' => 'video', 'codec_name' => 'h264', 'width' => 1920, 'height' => 1080]],
        ],
    ]);

    ($this->handleChunk)(new ProcessChannelScrubberChunk(
        channelIds: [$channel->id],
        scrubberId: $this->scrubber->id,
        logId: $this->log->id,
        checkMethod: 'ffprobe',
        batchNo: $this->scrubber->uuid,
        totalChannels: 1,
    ));

    $channel->refresh();
    expect($channel->enabled)->toBeFalse();
    expect($channel->last_scrubber_live)->toBeFalse();
    expect($channel->last_scrubbed_at)->not->toBeNull();

    $this->assertDatabaseHas('channel_scrubber_log_channels', [
        'channel_scrubber_log_id' => $this->log->id,
        'channel_id' => $channel->id,
    ]);
});

it('increments dead_count on the scrubber for each dead channel', function () {
    $dead1 = ($this->channel)([
        'user_id' => $this->user->id,
        'group_id' => $this->group->id,
        'url' => null,
        'url_custom' => null,
        'stream_stats' => null,
    ]);
    $dead2 = ($this->channel)([
        'user_id' => $this->user->id,
        'group_id' => $this->group->id,
        'url' => null,
        'url_custom' => null,
        'stream_stats' => null,
    ]);

    ($this->handleChunk)(new ProcessChannelScrubberChunk(
        channelIds: [$dead1->id, $dead2->id],
        scrubberId: $this->scrubber->id,
        logId: $this->log->id,
        checkMethod: 'ffprobe',
        batchNo: $this->scrubber->uuid,
        totalChannels: 2,
    ));

    expect($this->scrubber->fresh()->dead_count)->toBe(2);
    expect($this->log->fresh()->live_count)->toBe(0);
});

// ──────────────────────────────────────────────────────────────────────────────
// Scrubber lifecycle guards
// ──────────────────────────────────────────────────────────────────────────────

it('skips processing when the batch uuid does not match', function () {
    $channel = ($this->channel)([
        'user_id' => $this->user->id,
        'group_id' => $this->group->id,
        'enabled' => true,
        'url' => null,
        'stream_stats' => null,
    ]);

    ($this->handleChunk)(new ProcessChannelScrubberChunk(
        channelIds: [$channel->id],
        scrubberId: $this->scrubber->id,
        logId: $this->log->id,
        checkMethod: 'ffprobe',
        batchNo: 'stale-uuid',
        totalChannels: 1,
    ));

    $channel->refresh();
    expect($channel->enabled)->toBeTrue();
});

it('skips processing when the scrubber is cancelled', function () {
    $this->scrubber->update(['status' => Status::Cancelled]);

    $channel = ($this->channel)([
        'user_id' => $this->user->id,
        'group_id' => $this->group->id,
        'enabled' => true,
        'url' => null,
        'stream_stats' => null,
    ]);

    ($this->handleChunk)(new ProcessChannelScrubberChunk(
        channelIds: [$channel->id],
        scrubberId: $this->scrubber->id,
        logId: $this->log->id,
        checkMethod: 'ffprobe',
        batchNo: $this->scrubber->uuid,
        totalChannels: 1,
    ));

    $channel->refresh();
    expect($channel->enabled)->toBeTrue();
});

// ──────────────────────────────────────────────────────────────────────────────
// disableDead = false — dead channels are logged but not disabled
// ──────────────────────────────────────────────────────────────────────────────

it('does not disable dead channels when disableDead is false', function () {
    $channel = ($this->channel)([
        'user_id' => $this->user->id,
        'group_id' => $this->group->id,
        'enabled' => true,
        'url' => null,
        'url_custom' => null,
        'stream_stats' => null,
    ]);

    ($this->handleChunk)(new ProcessChannelScrubberChunk(
        channelIds: [$channel->id],
        scrubberId: $this->scrubber->id,
        logId: $this->log->id,
        checkMethod: 'ffprobe',
        batchNo: $this->scrubber->uuid,
        totalChannels: 1,
        disableDead: false,
    ));

    $channel->refresh();
    expect($channel->enabled)->toBeTrue();
    expect($channel->last_scrubber_live)->toBeFalse();
    expect($channel->last_scrubbed_at)->not->toBeNull();

    $this->assertDatabaseHas('channel_scrubber_log_channels', [
        'channel_scrubber_log_id' => $this->log->id,
        'channel_id' => $channel->id,
    ]);

    expect($this->log->fresh()->disabled_count)->toBe(0);
    expect($this->scrubber->fresh()->dead_count)->toBe(1);
});

// ──────────────────────────────────────────────────────────────────────────────
// enableLive = true — live channels that were disabled get re-enabled
// ──────────────────────────────────────────────────────────────────────────────

it('re-enables a previously disabled live channel when enableLive is true', function () {
    $channel = ($this->channel)([
        'user_id' => $this->user->id,
        'group_id' => $this->group->id,
        'enabled' => false,
        'url' => 'http://example.invalid/stream',
        'url_custom' => null,
        'stream_stats' => null,
    ]);

    // Fake a successful HTTP HEAD response so the channel is classified as live.
    Http::fake([
        'http://example.invalid/stream' => Http::response('', 200),
    ]);

    ($this->handleChunk)(new ProcessChannelScrubberChunk(
        channelIds: [$channel->id],
        scrubberId: $this->scrubber->id,
        logId: $this->log->id,
        checkMethod: 'http',
        batchNo: $this->scrubber->uuid,
        totalChannels: 1,
        enableLive: true,
    ));

    $channel->refresh();
    expect($channel->enabled)->toBeTrue();
    expect($channel->last_scrubber_live)->toBeTrue();
    expect($channel->last_scrubbed_at)->not->toBeNull();

    expect($this->log->fresh()->live_count)->toBe(1);
});

it('keeps a disabled live failover channel hidden when failover protection is enabled', function () {
    $master = ($this->channel)([
        'enabled' => true,
    ]);

    $failover = ($this->channel)([
        'enabled' => false,
        'url' => 'http://example.invalid/failover',
        'url_custom' => null,
        'stream_stats' => null,
    ]);

    ChannelFailover::create([
        'user_id' => $this->user->id,
        'channel_id' => $master->id,
        'channel_failover_id' => $failover->id,
    ]);

    Http::fake([
        'http://example.invalid/failover' => Http::response('', 200),
    ]);

    ($this->handleChunk)(new ProcessChannelScrubberChunk(
        channelIds: [$failover->id],
        scrubberId: $this->scrubber->id,
        logId: $this->log->id,
        checkMethod: 'http',
        batchNo: $this->scrubber->uuid,
        totalChannels: 1,
        enableLive: true,
        protectFailoverChannels: true,
    ));

    $failover->refresh();
    expect($failover->enabled)->toBeFalse();
    expect($failover->last_scrubber_live)->toBeTrue();
    expect($failover->last_scrubbed_at)->not->toBeNull();
    expect($this->log->fresh()->live_count)->toBe(1);
});

it('re-enables a disabled live failover channel when failover protection is disabled', function () {
    $master = ($this->channel)([
        'enabled' => true,
    ]);

    $failover = ($this->channel)([
        'enabled' => false,
        'url' => 'http://example.invalid/failover',
        'url_custom' => null,
        'stream_stats' => null,
    ]);

    ChannelFailover::create([
        'user_id' => $this->user->id,
        'channel_id' => $master->id,
        'channel_failover_id' => $failover->id,
    ]);

    Http::fake([
        'http://example.invalid/failover' => Http::response('', 200),
    ]);

    ($this->handleChunk)(new ProcessChannelScrubberChunk(
        channelIds: [$failover->id],
        scrubberId: $this->scrubber->id,
        logId: $this->log->id,
        checkMethod: 'http',
        batchNo: $this->scrubber->uuid,
        totalChannels: 1,
        enableLive: true,
        protectFailoverChannels: false,
    ));

    $failover->refresh();
    expect($failover->enabled)->toBeTrue();
    expect($failover->last_scrubber_live)->toBeTrue();
    expect($failover->last_scrubbed_at)->not->toBeNull();
    expect($this->log->fresh()->live_count)->toBe(1);
});

it('logs and marks a dead channel whose title is longer than the log column', function () {
    // Provider event slots can carry 300+ character titles; the log title column is
    // varchar(255), and a failed insert used to skip marking the channel as well.
    $title = 'Example Event Channel | '.str_repeat('Long event description ', 14);
    expect(strlen($title))->toBeGreaterThan(255);

    $channel = ($this->channel)([
        'group_id' => $this->group->id,
        'enabled' => true,
        'title' => $title,
        'url' => null,
        'url_custom' => null,
        'stream_stats' => null,
    ]);

    ($this->handleChunk)(new ProcessChannelScrubberChunk(
        channelIds: [$channel->id],
        scrubberId: $this->scrubber->id,
        logId: $this->log->id,
        checkMethod: 'ffprobe',
        batchNo: $this->scrubber->uuid,
        totalChannels: 1,
    ));

    $logged = $this->log->deadChannels()->where('channel_id', $channel->id)->first();
    expect($logged)->not->toBeNull()
        ->and(mb_strlen($logged->title))->toBe(255)
        ->and($logged->title)->toBe(mb_substr($title, 0, 255))
        ->and($channel->fresh()->last_scrubbed_at)->not->toBeNull();
});

describe('saving stream stats during an ffprobe check', function () {
    beforeEach(function () {
        Http::preventStrayRequests();
        $this->bin = storage_path('app/scrubber-'.fake()->uuid());
        File::ensureDirectoryExists($this->bin);
        File::put($this->bin.'/ffprobe', <<<'SH'
#!/bin/sh
echo "$*" >> "$0.calls"
for url; do :; done
case "$url" in
    */invalid) echo '{'; exit 0 ;;
    */partial) echo '{"streams":[{"codec_type":"video","codec_name":"h264","width":0}]}'; exit 0 ;;
    */format) echo '{"streams":[],"format":{"format_name":"mpegts"}}'; exit 0 ;;
    */timeout) exec sleep 5 ;;
esac
echo '{"streams":[{"codec_type":"video","codec_name":"hevc","width":3840,"height":2160,"pix_fmt":"yuv420p10le"},{"codec_type":"audio","codec_name":"aac","bit_rate":"128000"}],"format":{"format_name":"mpegts","bit_rate":"8000000"}}'
case "$url" in */fail) exit 1 ;; esac
SH);
        chmod($this->bin.'/ffprobe', 0755);
        $this->originalPath = getenv('PATH');
        putenv('PATH='.$this->bin.PATH_SEPARATOR.$this->originalPath);

        $this->chunk = fn (array $ids, bool $save = true) => new ProcessChannelScrubberChunk(
            channelIds: $ids,
            scrubberId: $this->scrubber->id,
            logId: $this->log->id,
            checkMethod: 'ffprobe',
            batchNo: $this->scrubber->uuid,
            totalChannels: count($ids),
            probeTimeout: 1,
            enableLive: true,
            saveStreamStats: $save,
        );
    });

    afterEach(function () {
        putenv('PATH='.$this->originalPath);
        File::deleteDirectory($this->bin);
    });

    it('reuses each check and keeps failovers hidden and failed channels disabled', function (bool $throttled) {
        $settings = app(GeneralSettings::class);
        $settings->enable_provider_request_delay = $throttled;
        $settings->provider_request_delay_ms = 0;
        $settings->provider_max_concurrent_requests = 2;

        $old = [['stream' => ['codec_type' => 'video', 'codec_name' => 'h264', 'width' => 1920, 'height' => 1080]]];
        $primary = ($this->channel)(['url' => 'http://8.8.8.8/fail', 'enabled' => true, 'stream_stats' => $old]);
        $backup = ($this->channel)([
            'url' => 'http://8.8.8.8/live',
            'enabled' => false,
            'stream_stats' => [...$old, ['format' => ['format_name' => 'mpegts']]],
            'stream_stats_probed_at' => now()->subMonth(),
        ]);
        ChannelFailover::create([
            'user_id' => $this->user->id,
            'channel_id' => $primary->id,
            'channel_failover_id' => $backup->id,
        ]);

        ($this->handleChunk)(($this->chunk)([$primary->id, $backup->id]));

        $calls = file($this->bin.'/ffprobe.calls', FILE_IGNORE_NEW_LINES);
        expect($calls)->toHaveCount(2);
        foreach ($calls as $call) {
            expect($call)->toContain('-analyzeduration 1000000 -probesize 1000000', '-print_format json', '-show_streams', '-show_format');
        }
        $backup->refresh();
        $primary->refresh();
        expect($backup->last_scrubber_live)->toBeTrue()
            ->and($backup->enabled)->toBeFalse()
            ->and($backup->stream_stats_probed_at->isToday())->toBeTrue()
            ->and($backup->stream_stats[0]['stream'])->toMatchArray(['width' => 3840, 'height' => 2160, 'codec_name' => 'hevc', 'pix_fmt' => 'yuv420p10le'])
            ->and($backup->stream_stats[1]['stream']['bit_rate'])->toBe('128000')
            ->and($backup->stream_stats[2]['format'])->toMatchArray(['format_name' => 'mpegts', 'bit_rate' => '8000000'])
            ->and($primary->last_scrubber_live)->toBeFalse()
            ->and($primary->enabled)->toBeFalse()
            ->and($primary->stream_stats)->toEqual($old)
            ->and($primary->stream_stats_probed_at)->toBeNull()
            ->and($this->scrubber->fresh()->dead_count)->toBe(1)
            ->and($this->log->fresh()->live_count)->toBe(1)
            ->and($this->log->fresh()->disabled_count)->toBe(1);
    })->with(['throttled' => true, 'parallel' => false]);

    it('leaves only incomplete samples for the next incremental probe', function () {
        Bus::fake();
        $live = ($this->channel)(['url' => 'http://8.8.8.8/live', 'enabled' => true]);
        $partial = ($this->channel)(['url' => 'http://8.8.8.8/partial', 'enabled' => true]);

        ($this->handleChunk)(($this->chunk)([$live->id, $partial->id]));

        expect($partial->refresh()->last_scrubber_live)->toBeTrue()
            ->and($partial->stream_stats_probed_at)->toBeNull();
        (new ProbeChannelStreams(playlistId: $this->playlist->id))->handle();

        Bus::assertChained([
            fn (ProbeChannelStreamsChunk $job) => $job->channelIds === [$partial->id],
            ProbeChannelStreamsComplete::class,
        ]);
    });

    it('recovers a live channel without replacing better measurements', function (string $path) {
        $old = [['stream' => ['codec_type' => 'video', 'codec_name' => 'h264', 'width' => 1920, 'height' => 1080, 'bit_rate' => '4000000']]];
        $channel = ($this->channel)([
            'url' => "http://8.8.8.8/{$path}",
            'enabled' => false,
            'stream_stats' => $old,
            'stream_stats_probed_at' => now()->subMonth(),
        ]);
        $timestamp = $channel->fresh()->stream_stats_probed_at;

        ($this->handleChunk)(($this->chunk)([$channel->id]));

        expect($channel->refresh()->last_scrubber_live)->toBeTrue()
            ->and($channel->enabled)->toBeTrue()
            ->and($channel->stream_stats)->toEqual($old)
            ->and($channel->stream_stats_probed_at)->toEqual($timestamp);
    })->with(['invalid', 'partial', 'format', 'missing video bitrate' => 'live']);

    it('keeps the original command for excluded channels and old jobs', function (string $case) {
        $channel = ($this->channel)([
            'url' => 'http://8.8.8.8/live',
            'probe_enabled' => $case !== 'opted out',
            'is_vod' => $case === 'vod',
            'aio_integration_id' => $case === 'aio' ? MediaServerIntegration::factory()->for($this->user)->createQuietly()->id : null,
        ]);
        $job = ($this->chunk)([$channel->id], $case !== 'off');
        if ($case === 'legacy') {
            unset($job->saveStreamStats);
            $job = unserialize(serialize($job));
        }

        ($this->handleChunk)($job);

        expect(trim(File::get($this->bin.'/ffprobe.calls')))->toBe('-v quiet -analyzeduration 1000000 -probesize 1000000 -i http://8.8.8.8/live')
            ->and($channel->refresh()->last_scrubber_live)->toBeTrue()
            ->and($channel->stream_stats)->toBe([])
            ->and($channel->stream_stats_probed_at)->toBeNull();
    })->with(['off', 'legacy', 'opted out', 'vod', 'aio']);

    it('keeps a full probe that finishes after the scrubber loaded the channel', function () {
        $channel = ($this->channel)(['url' => 'http://8.8.8.8/live']);
        $stats = [['stream' => ['codec_type' => 'video', 'codec_name' => 'h264', 'width' => 1280, 'height' => 720]]];
        Channel::retrieved(function (Channel $loaded) use ($channel, $stats) {
            if ($loaded->is($channel) && ! $loaded->stream_stats_probed_at) {
                Channel::whereKey($loaded->id)->update([
                    'stream_stats' => json_encode($stats, JSON_THROW_ON_ERROR),
                    'stream_stats_probed_at' => now(),
                ]);
            }
        });

        ($this->chunk)([$channel->id])->handle();

        expect($channel->refresh()->last_scrubber_live)->toBeTrue()
            ->and($channel->stream_stats)->toEqual($stats);
    });

    it('never launches ffprobe for HTTP checks or refused URLs', function () {
        $public = ($this->channel)(['url' => 'http://8.8.8.8/live']);
        $private = ($this->channel)(['url' => 'http://127.0.0.1/live', 'enabled' => true]);
        Http::fake(['http://8.8.8.8/live' => Http::response('', 200)]);
        $job = ($this->chunk)([$public->id]);
        $job->checkMethod = 'http';

        ($this->handleChunk)($job);
        ($this->handleChunk)(($this->chunk)([$private->id]));

        expect(File::exists($this->bin.'/ffprobe.calls'))->toBeFalse()
            ->and($public->refresh()->last_scrubber_live)->toBeTrue()
            ->and($public->stream_stats_probed_at)->toBeNull()
            ->and($private->refresh()->last_scrubbed_at)->toBeNull()
            ->and($private->enabled)->toBeTrue();
    });

    it('still marks timed out probes dead', function () {
        $channel = ($this->channel)(['enabled' => true, 'url' => 'http://8.8.8.8/timeout']);

        ($this->handleChunk)(($this->chunk)([$channel->id]));

        expect($channel->refresh()->last_scrubber_live)->toBeFalse()
            ->and($channel->enabled)->toBeFalse()
            ->and($channel->stream_stats_probed_at)->toBeNull();
    });
});
