<?php

use App\Enums\Status;
use App\Filament\Resources\ChannelScrubbers\Pages\ListChannelScrubbers;
use App\Filament\Resources\ChannelScrubbers\Pages\ViewChannelScrubber;
use App\Jobs\ProcessChannelScrubber;
use App\Jobs\ProcessChannelScrubberChunk;
use App\Jobs\ProcessChannelScrubberComplete;
use App\Models\Channel;
use App\Models\ChannelFailover;
use App\Models\ChannelScrubber;
use App\Models\ChannelScrubberLog;
use App\Models\Playlist;
use App\Models\User;
use Filament\Actions\Testing\TestAction;
use Illuminate\Support\Collection;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Notification;
use Illuminate\Support\Facades\Schema;
use Livewire\Livewire;

beforeEach(function () {
    Bus::fake();
    Notification::fake();
    Http::preventStrayRequests();
    config()->set('cache.default', 'array');

    $this->user = User::factory()->admin()->create();
    $this->actingAs($this->user);
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create());
    $this->scrubber = ChannelScrubber::withoutEvents(fn () => ChannelScrubber::create([
        'name' => 'In-use streams',
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'scan_in_use' => true,
        'scan_all' => false,
        'use_batching' => true,
        'check_method' => 'http',
        'enable_live' => false,
        'protect_failover_channels' => true,
    ]));
    $this->channel = fn (array $attributes = []): Channel => Channel::withoutEvents(fn () => Channel::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'group_id' => null,
        'enabled' => false,
        'is_vod' => false,
        'url' => 'https://streams.test/'.fake()->uuid().'.ts',
        ...$attributes,
    ]));
    $this->link = fn (Channel $primary, Channel $backup): ChannelFailover => ChannelFailover::create([
        'user_id' => $this->user->id,
        'channel_id' => $primary->id,
        'channel_failover_id' => $backup->id,
    ]);
    $this->scan = function (): Collection {
        Bus::fake();
        (new ProcessChannelScrubber($this->scrubber->id))->handle();

        if ($this->scrubber->use_batching) {
            return Bus::batched(fn ($batch) => true)->flatMap(fn ($batch) => $batch->jobs)
                ->filter(fn ($job) => $job instanceof ProcessChannelScrubberChunk)->values();
        }

        $first = Bus::dispatched(ProcessChannelScrubberChunk::class)->first();

        return $first ? collect([$first, ...array_map(unserialize(...), $first->chained)])
            ->filter(fn ($job) => $job instanceof ProcessChannelScrubberChunk)->values() : collect();
    };
    $this->scanIds = fn (): array => ($this->scan)()->flatMap(fn ($job) => $job->channelIds)->sort()->values()->all();
    $this->probe = function (Collection $jobs): void {
        foreach ($jobs as $job) {
            Channel::withoutEvents(fn () => $job->handle());
        }
    };
});

it('checks primaries and disabled native failovers but not unrelated disabled streams', function (bool $batching, bool $scanAll) {
    $this->scrubber->update(['use_batching' => $batching, 'scan_all' => $scanAll]);
    $primary = ($this->channel)(['enabled' => true]);
    $backup = ($this->channel)(['last_scrubber_live' => false]);
    ($this->link)($primary, $backup);
    $disabledPrimary = ($this->channel)(['last_scrubber_live' => false]);
    $disabledBackup = ($this->channel)();
    ($this->link)($disabledPrimary, $disabledBackup);
    ($this->channel)(['last_scrubber_live' => false]);
    ($this->channel)();

    expect(($this->scanIds)())->toBe([$primary->id, $backup->id, $disabledPrimary->id, $disabledBackup->id]);
    expect($this->scrubber->fresh()->channel_count)->toBe(4);
})->with([true, false])->with([true, false]);

it('skips refused stream URLs in scoped scans without changing their health or recovery membership', function (string $checkMethod) {
    $this->user->update(['is_admin' => false]);
    config()->set('proxy.allow_private_stream_checks', false);
    $this->scrubber->update(['check_method' => $checkMethod, 'enable_live' => true]);

    $primary = ($this->channel)(['enabled' => true, 'url' => 'http://127.0.0.1/live.ts']);
    $backup = ($this->channel)(['last_scrubber_live' => false, 'url' => 'http://192.168.1.10/backup.ts']);
    $retry = ($this->channel)(['last_scrubber_live' => false, 'url' => 'http://169.254.169.254/retry.ts']);
    ($this->link)($primary, $backup);
    $this->scrubber->recoveryChannels()->attach($retry->id);

    expect(($this->scanIds)())->toBe([$primary->id, $backup->id, $retry->id]);
    ($this->probe)(($this->scan)());

    Http::assertNothingSent();
    expect($primary->fresh()->enabled)->toBeTrue()
        ->and($primary->fresh()->last_scrubbed_at)->toBeNull()
        ->and($backup->fresh()->enabled)->toBeFalse()
        ->and($backup->fresh()->last_scrubber_live)->toBeFalse()
        ->and($backup->fresh()->last_scrubbed_at)->toBeNull()
        ->and($retry->fresh()->enabled)->toBeFalse()
        ->and($retry->fresh()->last_scrubber_live)->toBeFalse()
        ->and($retry->fresh()->last_scrubbed_at)->toBeNull()
        ->and($this->scrubber->recoveryChannels()->pluck('channels.id')->all())->toBe([$retry->id]);
})->with(['http', 'ffprobe']);

it('preserves both legacy scan modes when the new scope is off', function (bool $scanAll) {
    $this->scrubber->update(['scan_in_use' => false, 'scan_all' => $scanAll]);
    $primary = ($this->channel)(['enabled' => true]);
    $backup = ($this->channel)();
    ($this->link)($primary, $backup);
    $unrelated = ($this->channel)();

    expect(($this->scanIds)())->toBe($scanAll ? [$primary->id, $backup->id, $unrelated->id] : [$primary->id]);
    expect((new ChannelScrubber)->scan_in_use)->toBeFalse();
})->with([true, false]);

it('keeps a failed standalone channel eligible across failed and healthy checks without relying on logs', function (bool $reenable) {
    $this->scrubber->update(['enable_live' => $reenable]);
    $channel = ($this->channel)(['enabled' => true]);
    ($this->channel)(['last_scrubber_live' => false]);
    Http::fake(['streams.test/*' => Http::sequence()->push('', 503)->push('', 503)->push('', 200)->push('', 200)]);
    ($this->probe)(($this->scan)());

    expect($channel->fresh()->enabled)->toBeFalse()
        ->and($channel->fresh()->last_scrubber_live)->toBeFalse()
        ->and($this->scrubber->recoveryChannels()->whereKey($channel->id)->exists())->toBeTrue();
    ChannelScrubberLog::where('channel_scrubber_id', $this->scrubber->id)->delete();
    $retry = ($this->scan)();
    expect($retry->flatMap(fn ($job) => $job->channelIds)->all())->toBe([$channel->id]);
    ($this->probe)($retry);

    ($this->probe)(($this->scan)());
    expect($channel->fresh()->last_scrubber_live)->toBeTrue()
        ->and($channel->fresh()->enabled)->toBe($reenable)
        ->and(($this->scanIds)())->toBe([$channel->id])
        ->and($this->scrubber->recoveryChannels()->whereKey($channel->id)->exists())->toBe(! $reenable);
})->with([true, false]);

it('retains a failed primary and hidden backup after their failover link is removed', function () {
    $primary = ($this->channel)(['enabled' => true]);
    $backup = ($this->channel)();
    $link = ($this->link)($primary, $backup);
    Http::fake(['streams.test/*' => Http::sequence()->push('', 503)->push('', 503)->push('', 200)->push('', 200)]);
    ($this->probe)(($this->scan)());
    $link->delete();

    expect(($this->scanIds)())->toBe([$primary->id, $backup->id]);
    ($this->probe)(($this->scan)());
    expect($primary->fresh()->last_scrubber_live)->toBeTrue()
        ->and($backup->fresh()->last_scrubber_live)->toBeTrue()
        ->and($primary->fresh()->enabled)->toBeFalse()
        ->and($backup->fresh()->enabled)->toBeFalse()
        ->and(($this->scanIds)())->toBe([$primary->id, $backup->id]);
});

it('keeps a healthy linked backup hidden even with direct re-enable on', function () {
    $this->scrubber->update(['enable_live' => true]);
    $primary = ($this->channel)(['enabled' => true]);
    $backup = ($this->channel)();
    ($this->link)($primary, $backup);
    Http::fake(['streams.test/*' => Http::response('', 200)]);
    ($this->probe)(($this->scan)());

    expect($backup->fresh()->last_scrubber_live)->toBeTrue()
        ->and($backup->fresh()->enabled)->toBeFalse()
        ->and(($this->scanIds)())->toBe([$primary->id, $backup->id]);
});

it('discovers new native backups on the next run without plugin involvement', function () {
    $primary = ($this->channel)(['enabled' => true]);
    expect(($this->scanIds)())->toBe([$primary->id]);
    $backup = ($this->channel)();
    ($this->link)($primary, $backup);

    expect(($this->scanIds)())->toBe([$primary->id, $backup->id]);
});

it('honours the playlist and owner boundaries while recognising cross-playlist failover links', function () {
    $otherPlaylist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create());
    $externalPrimary = ($this->channel)(['playlist_id' => $otherPlaylist->id, 'enabled' => true]);
    $localBackup = ($this->channel)();
    ($this->link)($externalPrimary, $localBackup);
    $foreignUser = User::factory()->create();
    $foreign = ($this->channel)(['user_id' => $foreignUser->id, 'enabled' => true]);
    $badLinkTarget = ($this->channel)();
    ($this->link)($foreign, $badLinkTarget);
    $badLinkOwnerTarget = ($this->channel)();
    ChannelFailover::create(['user_id' => $foreignUser->id, 'channel_id' => $localBackup->id, 'channel_failover_id' => $badLinkOwnerTarget->id]);
    $moved = ($this->channel)();
    $deleted = ($this->channel)();
    $this->scrubber->recoveryChannels()->attach([$moved->id, $deleted->id, $foreign->id]);
    $moved->update(['playlist_id' => $otherPlaylist->id]);
    $deleted->delete();

    expect(($this->scanIds)())->toBe([$localBackup->id]);
});

it('rechecks ownership and playlist membership when an already queued chunk executes', function () {
    $channel = ($this->channel)(['enabled' => true]);
    $jobs = ($this->scan)();
    $otherPlaylist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create());
    $channel->update(['playlist_id' => $otherPlaylist->id]);
    ($this->probe)($jobs);

    Http::assertNothingSent();
    expect($this->scrubber->recoveryChannels()->count())->toBe(0);
});

it('keeps retry lists separate between scrubbers', function () {
    $channel = ($this->channel)();
    $otherScrubber = ChannelScrubber::withoutEvents(fn () => $this->scrubber->replicate());
    $otherScrubber->saveQuietly();
    $otherScrubber->recoveryChannels()->attach($channel->id);

    expect(($this->scanIds)())->toBe([]);
});

it('honours the VOD setting inside the new scope', function (bool $includeVod) {
    $this->scrubber->update(['include_vod' => $includeVod]);
    $live = ($this->channel)(['enabled' => true]);
    $vod = ($this->channel)(['enabled' => true, 'is_vod' => true]);

    expect(($this->scanIds)())->toBe($includeVod ? [$live->id, $vod->id] : [$live->id]);
})->with([true, false]);

it('completes an empty scoped scan through the native completion job', function () {
    ($this->channel)();
    expect(($this->scanIds)())->toBe([]);
    Bus::assertDispatched(ProcessChannelScrubberComplete::class);
});

it('does not probe or alter recovery membership for cancelled or superseded jobs', function (bool $cancelled) {
    $channel = ($this->channel)(['enabled' => true]);
    $jobs = ($this->scan)();
    $this->scrubber->update($cancelled ? ['status' => Status::Cancelled] : ['uuid' => '00000000-0000-4000-8000-000000000099']);
    ($this->probe)($jobs);

    Http::assertNothingSent();
    expect($this->scrubber->recoveryChannels()->count())->toBe(0);
})->with([true, false]);

it('saves the opt-in scope using the native edit action', function () {
    $this->scrubber->update(['scan_in_use' => false]);
    Livewire::test(ListChannelScrubbers::class)
        ->loadTable()
        ->callAction(TestAction::make('edit')->table($this->scrubber), data: ['scan_in_use' => true])
        ->assertHasNoFormErrors();

    expect($this->scrubber->fresh()->scan_in_use)->toBeTrue();
});

it('lets the owner reset recovery retries without removing enabled channels or backups from scope', function () {
    $primary = ($this->channel)(['enabled' => true]);
    $backup = ($this->channel)();
    ($this->link)($primary, $backup);
    $retired = ($this->channel)(['last_scrubber_live' => false]);
    $this->scrubber->recoveryChannels()->attach($retired->id);

    Livewire::test(ViewChannelScrubber::class, ['record' => $this->scrubber->id])
        ->assertActionVisible('resetRecoveryChannels')
        ->callAction('resetRecoveryChannels');

    expect($this->scrubber->recoveryChannels()->count())->toBe(0)
        ->and(($this->scanIds)())->toBe([$primary->id, $backup->id]);
});

it('disables recovery reset while a scan is processing', function () {
    $this->scrubber->update(['processing' => true]);
    Livewire::test(ViewChannelScrubber::class, ['record' => $this->scrubber->id])
        ->assertActionVisible('resetRecoveryChannels')
        ->assertActionDisabled('resetRecoveryChannels');
});

it('keeps legacy queued chunks compatible without enabling recovery tracking', function () {
    $chunk = new ProcessChannelScrubberChunk([], $this->scrubber->id, 1, 'http', 'legacy-run', 0);
    unset($chunk->trackRecovery);

    expect(unserialize(serialize($chunk))->trackRecovery)->toBeFalse();
});

it('does not create retry membership for legacy scans', function () {
    $this->scrubber->update(['scan_in_use' => false, 'scan_all' => true]);
    ($this->channel)(['enabled' => true]);
    Http::fake(['streams.test/*' => Http::response('', 503)]);
    ($this->probe)(($this->scan)());

    expect($this->scrubber->recoveryChannels()->count())->toBe(0);
});

it('removes retry membership when its scrubber is deleted', function () {
    $channel = ($this->channel)();
    $this->scrubber->recoveryChannels()->attach($channel->id);
    $scrubberId = $this->scrubber->id;
    $this->scrubber->delete();

    $this->assertDatabaseMissing('channel_scrubber_recoveries', ['channel_scrubber_id' => $scrubberId]);
    $this->assertModelExists($channel);
});

it('reverses the migration and leaves existing scrubbers opted out when reapplied', function () {
    $migration = require database_path('migrations/2026_12_06_230338_add_in_use_scope_to_channel_scrubbers.php');
    $migration->down();

    expect(Schema::hasColumn('channel_scrubbers', 'scan_in_use'))->toBeFalse()
        ->and(Schema::hasTable('channel_scrubber_recoveries'))->toBeFalse();

    $migration->up();
    expect($this->scrubber->fresh()->scan_in_use)->toBeFalse();
});
