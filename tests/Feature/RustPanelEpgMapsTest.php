<?php

/**
 * The EPG map panel actions (App\Panel\EpgMaps\...), run in-process as the SQLite tests do:
 * the Rust app serves the same contract (rust-worker/src/http/handlers/panel/epg_maps.rs), held to it
 * by the http parity suite.
 */

use App\Enums\EpgMapCandidateStatus;
use App\Enums\Status;
use App\Jobs\MapPlaylistChannelsToEpg;
use App\Models\Channel;
use App\Models\Epg;
use App\Models\EpgChannel;
use App\Models\EpgMap;
use App\Models\EpgMapCandidate;
use App\Models\Playlist;
use App\Models\User;
use App\Panel\EpgMaps\ApplyEpgMapCandidates;
use App\Panel\EpgMaps\BuildEpgMapCandidates;
use App\Panel\EpgMaps\ChangeEpgMapCandidate;
use App\Panel\EpgMaps\ResetEpgMapCandidates;
use App\Panel\EpgMaps\RunEpgMaps;
use App\Panel\EpgMaps\SkipEpgMapCandidates;
use App\Services\RustWorker;
use Illuminate\Auth\Access\AuthorizationException;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Symfony\Component\HttpKernel\Exception\HttpException;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();
    $this->user = User::factory()->create();
    $this->epg = Epg::factory()->for($this->user)->createQuietly();
    $this->playlist = Playlist::factory()->for($this->user)->createQuietly();
    $this->map = EpgMap::factory()->createQuietly([
        'user_id' => $this->user->id, 'epg_id' => $this->epg->id, 'playlist_id' => $this->playlist->id,
        'status' => Status::Completed, 'progress' => 100, 'processing' => true,
    ]);
    $this->candidate = function (array $attributes = []): EpgMapCandidate {
        $channel = Channel::factory()->for($this->user)->for($this->playlist)
            ->createQuietly(['epg_map_enabled' => true, 'is_vod' => false, 'epg_channel_id' => null]);

        return EpgMapCandidate::factory()->createQuietly([
            'epg_map_id' => $this->map->id,
            'channel_id' => $channel->id,
            'epg_channel_id' => EpgChannel::factory()->for($this->epg)->for($this->user)->createQuietly()->id,
            ...$attributes,
        ]);
    };
});

it('runs maps, skipping the busy ones unless restarting', function () {
    $busy = EpgMap::factory()->createQuietly(['user_id' => $this->user->id, 'epg_id' => $this->epg->id, 'status' => Status::Processing]);

    expect(RunEpgMaps::run(['ids' => [$this->map->id, $busy->id]], $this->user))->toBe(['started' => [$this->map->id]])
        ->and($this->map->refresh()->only(['status', 'progress', 'processing']))
        ->toEqual(['status' => Status::Processing, 'progress' => 0.0, 'processing' => false])
        ->and(RunEpgMaps::run(['ids' => [$busy->id], 'restart' => true], $this->user))->toBe(['started' => [$busy->id]])
        ->and(fn () => RunEpgMaps::run(['ids' => [$this->map->id]], User::factory()->create()))->toThrow(AuthorizationException::class);
    Bus::assertDispatchedTimes(MapPlaylistChannelsToEpg::class, 2);
});

it('applies and skips only pending candidates, never overwriting a mapping', function () {
    $pending = ($this->candidate)();
    $skipped = ($this->candidate)(['status' => EpgMapCandidateStatus::Skipped]);
    $mapped = ($this->candidate)();
    Channel::whereKey($mapped->channel_id)->update(['epg_channel_id' => $pending->epg_channel_id]);

    expect(ApplyEpgMapCandidates::run(['map' => $this->map->id, 'ids' => [$pending->id, $skipped->id, $mapped->id]], $this->user))->toBe(['applied' => 2])
        ->and(Channel::find($pending->channel_id)->epg_channel_id)->toBe($pending->epg_channel_id)
        ->and(Channel::find($mapped->channel_id)->epg_channel_id)->toBe($pending->epg_channel_id)
        ->and($pending->refresh()->status)->toBe(EpgMapCandidateStatus::Applied)
        ->and(SkipEpgMapCandidates::run(['map' => $this->map->id, 'ids' => [$pending->id, $skipped->id]], $this->user))->toBe(['skipped' => 0]);
});

it('changes a candidate to an alternative or a manual pick', function () {
    $alternative = EpgChannel::factory()->for($this->epg)->for($this->user)->createQuietly();
    $candidate = ($this->candidate)(['alternatives' => [[
        'epg_channel_id' => $alternative->id, 'display_name' => 'Alt', 'confidence' => 61, 'reason' => 'fuzzy', 'normalized_value' => 'alt',
    ]]]);
    $change = fn (int $epgChannelId, bool $manual = false) => ChangeEpgMapCandidate::run(
        ['map' => $this->map->id, 'candidate' => $candidate->id, 'epg_channel_id' => $epgChannelId, 'manual' => $manual], $this->user);

    expect($change(999999999))->toBe(['status' => 'invalid_candidate'])
        ->and($change(999999999, manual: true))->toBe(['status' => 'invalid_selection'])
        ->and($change($alternative->id))->toBe(['status' => 'applied'])
        ->and($candidate->refresh()->only(['epg_channel_id', 'top_confidence', 'top_matched_value', 'status']))
        ->toEqual(['epg_channel_id' => $alternative->id, 'top_confidence' => 61, 'top_matched_value' => 'Alt', 'status' => EpgMapCandidateStatus::Applied])
        ->and(Channel::find($candidate->channel_id)->epg_channel_id)->toBe($alternative->id);
});

it('builds and resets candidates, reviewable only by the owner of the map and its EPG', function () {
    $candidate = ($this->candidate)();

    expect(BuildEpgMapCandidates::run(['map' => $this->map->id], $this->user))->toBe(['building' => $this->map->id])
        ->and(EpgMapCandidate::whereKey($candidate->id)->exists())->toBeFalse()
        ->and($this->map->refresh()->candidates_building)->toBeTrue()
        ->and(ResetEpgMapCandidates::run(['map' => $this->map->id], $this->user))->toBe(['reset' => $this->map->id])
        ->and($this->map->refresh()->candidates_building)->toBeFalse();
    expect(collect(app(RustWorker::class)->pushed)->where('job', 'epg.build-map-candidates')->pluck('data.options.map_id')->all())->toBe([$this->map->id]);

    $admin = User::factory()->create(['is_admin' => true]);
    expect(fn () => BuildEpgMapCandidates::run(['map' => $this->map->id], $admin))->toThrow(HttpException::class)
        ->and(fn () => SkipEpgMapCandidates::run(['map' => $this->map->id, 'ids' => [999999999]], $this->user))->toThrow(HttpException::class);
});
