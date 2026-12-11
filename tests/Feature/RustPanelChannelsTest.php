<?php

/**
 * The Channels and VOD tables' panel actions (App\Panel\Channels\..., and the shared custom
 * playlist and merge actions), run in-process as the SQLite tests do: the Rust app serves the
 * same contract (rust-worker/src/http/handlers/panel/channels.rs), held to it by the http parity suite.
 */

use App\Jobs\ChannelFindAndReplace;
use App\Jobs\ChannelFindAndReplaceReset;
use App\Jobs\MapPlaylistChannelsToEpg;
use App\Jobs\MergeChannels;
use App\Jobs\MergeEpisodes;
use App\Jobs\ProbeChannelStreams;
use App\Jobs\RustWorker\PanelJobRequested;
use App\Jobs\UnmergeChannels;
use App\Models\Channel;
use App\Models\ChannelFailover;
use App\Models\CustomPlaylist;
use App\Models\Epg;
use App\Models\EpgChannel;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\User;
use App\Panel\Channels\AddChannelFailovers;
use App\Panel\Channels\FindReplaceChannels;
use App\Panel\Channels\MapChannelsToEpg;
use App\Panel\Channels\MoveChannels;
use App\Panel\Channels\ProbeChannels;
use App\Panel\Channels\RecountChannels;
use App\Panel\Channels\RefreshChannelLogos;
use App\Panel\Channels\ResetChannelFindReplace;
use App\Panel\Channels\UnmapChannelEpg;
use App\Panel\CustomPlaylists\AddToCustomPlaylist;
use App\Panel\Merges\MergeItems;
use App\Panel\Merges\UnmergeItems;
use App\Panel\Playlists\UnmapPlaylistEpg;
use App\Services\LogoCacheService;
use App\Services\RustWorker;
use Illuminate\Auth\Access\AuthorizationException;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Storage;
use Illuminate\Validation\ValidationException;
use Symfony\Component\HttpKernel\Exception\HttpException;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();
    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->createQuietly();
    $this->channels = Channel::factory()->for($this->user)->for($this->playlist)->count(3)->createQuietly(['is_vod' => false]);
    $this->ids = $this->channels->modelKeys();
});

it('moves only the chosen playlist\'s channels into a group, never a merged or another user\'s one', function () {
    $group = Group::factory()->for($this->user)->for($this->playlist)->createQuietly(['name' => 'News']);
    $elsewhere = Channel::factory()->for($this->user)->for(Playlist::factory()->for($this->user))->createQuietly();
    $merged = Group::factory()->for($this->user)->for($this->playlist)->createQuietly(['is_merged' => true]);
    $foreign = Group::factory()->createQuietly();
    $input = ['ids' => [...$this->ids, $elsewhere->id], 'playlist_id' => $this->playlist->id];

    expect(MoveChannels::run([...$input, 'group_id' => $group->id], $this->user))->toBe(['moved' => 3])
        ->and(MoveChannels::run([...$input, 'group_id' => $group->id], $this->user))->toBe(['moved' => 0])
        ->and(Channel::query()->whereKey($this->ids)->pluck('group')->unique()->all())->toBe(['News'])
        ->and($elsewhere->fresh()->group_id)->not->toBe($group->id)
        ->and(fn () => MoveChannels::run([...$input, 'group_id' => $merged->id], $this->user))->toThrow(ValidationException::class)
        ->and(fn () => MoveChannels::run([...$input, 'group_id' => $foreign->id], $this->user))->toThrow(AuthorizationException::class);
});

it('renumbers the selected channels in sort order from the start given, ties by id', function () {
    [$first, $second, $third] = $this->channels;
    $first->forceFill(['sort' => 2])->saveQuietly();
    $second->forceFill(['sort' => 1])->saveQuietly();
    $third->forceFill(['sort' => 1])->saveQuietly();

    expect(RecountChannels::run(['ids' => $this->ids, 'start' => '10'], $this->user))->toBe(['renumbered' => 3])
        ->and(Channel::query()->whereKey($this->ids)->orderBy('channel')->pluck('id')->all())->toBe([$second->id, $third->id, $first->id])
        ->and($second->fresh()->channel)->toBe(10)
        ->and(fn () => RecountChannels::run(['ids' => $this->ids, 'start' => 'one'], $this->user))->toThrow(ValidationException::class);
});

it('clears the cached logos of the selected channels and their EPG channels', function () {
    Storage::fake('local');
    $epgChannel = EpgChannel::factory()->createQuietly(['icon' => 'https://example.com/epg.png']);
    $this->channels[0]->forceFill(['logo' => 'https://example.com/logo.png', 'epg_channel_id' => $epgChannel->id])->saveQuietly();
    $this->channels[1]->forceFill(['logo' => 'https://example.com/logo.png', 'info' => ['movie_image' => 'https://example.com/poster.jpg']])->saveQuietly();
    foreach (['https://example.com/logo.png', 'https://example.com/epg.png', 'https://example.com/poster.jpg'] as $url) {
        Storage::disk('local')->put(LogoCacheService::cacheFileForUrl($url, 'png'), 'image');
    }

    expect(RefreshChannelLogos::run(['ids' => $this->ids], $this->user))->toBe(['cleared' => 2])
        ->and(RefreshChannelLogos::run(['ids' => $this->ids, 'vod' => true], $this->user))->toBe(['cleared' => 1]);
});

it('unmaps the selected channels\' EPG, or every live channel of a playlist', function () {
    $epgChannel = EpgChannel::factory()->createQuietly();
    Channel::query()->whereKey($this->ids)->update(['epg_channel_id' => $epgChannel->id]);
    $vod = Channel::factory()->for($this->user)->for($this->playlist)->createQuietly(['is_vod' => true, 'epg_channel_id' => $epgChannel->id]);

    expect(UnmapChannelEpg::run(['ids' => [$this->ids[0]]], $this->user))->toBe(['unmapped' => 1])
        ->and(UnmapPlaylistEpg::run(['ids' => [$this->playlist->id]], $this->user))->toBe(['unmapped' => 3])
        ->and($vod->fresh()->epg_channel_id)->toBe($epgChannel->id)
        ->and(fn () => UnmapPlaylistEpg::run(['ids' => [$this->playlist->id]], User::factory()->create()))->toThrow(AuthorizationException::class);
});

it('adds the selected channels but the master as its failovers, owned by the master\'s owner', function () {
    [$master, $second, $third] = $this->channels;
    ChannelFailover::query()->create(['user_id' => $this->user->id, 'channel_id' => $master->id, 'channel_failover_id' => $second->id]);

    expect(AddChannelFailovers::run(['ids' => $this->ids, 'master_id' => $master->id], $this->user))->toBe(['added' => 1])
        ->and(ChannelFailover::query()->where('channel_id', $master->id)->orderBy('channel_failover_id')->pluck('channel_failover_id')->all())->toBe([$second->id, $third->id])
        ->and(ChannelFailover::query()->where('channel_failover_id', $third->id)->value('user_id'))->toBe($this->user->id)
        ->and(fn () => AddChannelFailovers::run(['ids' => $this->ids, 'master_id' => Channel::factory()->createQuietly()->id], $this->user))
        ->toThrow(AuthorizationException::class);
});

it('queues EPG mapping, find and replace, its reset and probes for what the user owns', function () {
    $epg = Epg::factory()->for($this->user)->createQuietly();
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('probeItems')->once()->with([$this->ids[0]], [], $this->user->id);
    app()->instance(RustWorker::class, $worker);

    expect(MapChannelsToEpg::run(['epg_id' => $epg->id, 'ids' => $this->ids, 'override' => true], $this->user))->toBe(['queued' => true])
        ->and(MapChannelsToEpg::run(['epg_id' => $epg->id, 'playlist_id' => $this->playlist->id, 'group_ids' => [5], 'recurring' => true], $this->user))->toBe(['queued' => true])
        ->and(FindReplaceChannels::run(['ids' => $this->ids, 'column' => 'title', 'find_replace' => 'HD', 'replace_with' => null], $this->user))->toBe(['queued' => true])
        ->and(FindReplaceChannels::run(['all_playlists' => true, 'column' => 'info->genre', 'find_replace' => 'x', 'use_regex' => false], $this->user))->toBe(['queued' => true])
        ->and(ResetChannelFindReplace::run(['playlist_id' => $this->playlist->id, 'column' => 'logo'], $this->user))->toBe(['queued' => true])
        ->and(ProbeChannels::run(['ids' => $this->ids], $this->user))->toBe(['queued' => true])
        ->and(ProbeChannels::run(['ids' => [$this->ids[0]], 'vod' => true], $this->user))->toBe(['queued' => true]);

    Bus::assertDispatched(MapPlaylistChannelsToEpg::class, fn (MapPlaylistChannelsToEpg $job): bool => $job->channels === $this->ids && $job->force && $job->playlist === null);
    Bus::assertDispatched(MapPlaylistChannelsToEpg::class, fn (MapPlaylistChannelsToEpg $job): bool => $job->playlist === $this->playlist->id && $job->groups === [5] && $job->recurring && ! $job->force);
    Bus::assertDispatched(ChannelFindAndReplace::class, fn (ChannelFindAndReplace $job): bool => $job->channel_ids === $this->ids && $job->use_regex && $job->replace_with === '');
    Bus::assertDispatched(ChannelFindAndReplace::class, fn (ChannelFindAndReplace $job): bool => $job->all_playlists && $job->column === 'info->genre' && ! $job->use_regex);
    Bus::assertDispatched(ChannelFindAndReplaceReset::class, fn (ChannelFindAndReplaceReset $job): bool => $job->playlist_id === $this->playlist->id && $job->column === 'logo');
    Bus::assertDispatched(ProbeChannelStreams::class, fn (ProbeChannelStreams $job): bool => $job->channelIds === $this->ids);
});

it('refuses to queue work on another user\'s EPG, playlist or channels, or with a bad column', function () {
    $other = User::factory()->create();
    $foreignEpg = Epg::factory()->for($other)->createQuietly();
    $foreignPlaylist = Playlist::factory()->for($other)->createQuietly();

    expect(fn () => MapChannelsToEpg::run(['epg_id' => $foreignEpg->id, 'ids' => $this->ids], $this->user))->toThrow(AuthorizationException::class)
        ->and(fn () => MapChannelsToEpg::run(['epg_id' => Epg::factory()->for($this->user)->createQuietly()->id], $this->user))->toThrow(ValidationException::class)
        ->and(fn () => FindReplaceChannels::run(['playlist_id' => $foreignPlaylist->id, 'column' => 'title', 'find_replace' => 'x'], $this->user))->toThrow(AuthorizationException::class)
        ->and(fn () => FindReplaceChannels::run(['column' => 'title', 'find_replace' => 'x'], $this->user))->toThrow(ValidationException::class)
        ->and(fn () => FindReplaceChannels::run(['ids' => $this->ids, 'column' => 'url', 'find_replace' => 'x'], $this->user))->toThrow(ValidationException::class)
        ->and(fn () => ProbeChannels::run(['ids' => [...$this->ids, 999999]], $this->user))->toThrow(HttpException::class, 'Channel not found.');

    Bus::assertNothingDispatched();
});

it('queues adds to the user\'s custom playlists, and merges and unmerges of the user\'s playlists', function () {
    $custom = CustomPlaylist::factory()->for($this->user)->createQuietly();
    $group = Group::factory()->for($this->user)->for($this->playlist)->createQuietly();

    expect(AddToCustomPlaylist::run(['ids' => $this->ids, 'type' => 'channel', 'playlist' => $custom->id, 'mode' => 'create', 'new_category' => 'Sports'], $this->user))->toBe(['queued' => true])
        ->and(MergeItems::run(['content_type' => 'live', 'playlist_id' => $this->playlist->id, 'group_id' => $group->id, 'failover_playlists' => [['playlist_failover_id' => $this->playlist->id]], 'by_resolution' => true, 'prefer_codec' => 'hevc'], $this->user))->toBe(['queued' => true])
        ->and(MergeItems::run(['content_type' => 'series', 'playlist_id' => $this->playlist->id, 'force_complete_remerge' => true], $this->user))->toBe(['queued' => true])
        ->and(UnmergeItems::run(['content_type' => 'vod', 'playlist_id' => $this->playlist->id, 'reactivate_channels' => true], $this->user))->toBe(['queued' => true])
        ->and(fn () => AddToCustomPlaylist::run(['ids' => $this->ids, 'type' => 'channel', 'playlist' => CustomPlaylist::factory()->createQuietly()->id], $this->user))->toThrow(AuthorizationException::class)
        ->and(fn () => MergeItems::run(['content_type' => 'live', 'playlist_id' => Playlist::factory()->createQuietly()->id], $this->user))->toThrow(AuthorizationException::class);

    expect(app(RustWorker::class)->customPlaylistEdits())->toHaveCount(1)
        ->and(app(RustWorker::class)->customPlaylistEdits()[0]['request'])->toMatchArray(['user_id' => $this->user->id, 'custom_playlist_id' => $custom->id, 'ids' => $this->ids, 'data' => ['playlist' => $custom->id, 'mode' => 'create', 'new_category' => 'Sports'], 'type' => 'channel']);
    Bus::assertDispatched(MergeChannels::class, fn (MergeChannels $job): bool => $job->groupId === $group->id && $job->checkResolution && $job->weightedConfig['prefer_codec'] === 'hevc' && $job->playlists->count() === 1);
    Bus::assertDispatched(MergeEpisodes::class, fn (MergeEpisodes $job): bool => $job->forceCompleteRemerge && $job->playlistId === $this->playlist->id);
    Bus::assertDispatched(UnmergeChannels::class, fn (UnmergeChannels $job): bool => $job->playlistId === $this->playlist->id && $job->reactivateChannels);
});

it('runs a queued action the Rust app accepted as its user', function () {
    $job = Mockery::mock(Job::class);
    $job->shouldReceive('delete')->once();

    (new PanelJobRequested)->handle($job, ['job' => 'panel_action', 'data' => [
        'path' => 'channels/find-replace-reset',
        'user_id' => $this->user->id,
        'input' => ['ids' => $this->ids, 'column' => 'name'],
    ]]);

    Bus::assertDispatched(ChannelFindAndReplaceReset::class, fn (ChannelFindAndReplaceReset $job): bool => $job->user_id === $this->user->id && $job->channel_ids === $this->ids && $job->column === 'name');
});
