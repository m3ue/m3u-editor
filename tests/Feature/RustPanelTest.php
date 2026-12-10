<?php

/**
 * The panel API (App\Services\RustPanel, routes/panel.php): the PHP actions, the signed
 * routes that serve them, and the client's handling of the Rust app's answers.
 */

use App\Enums\PlaylistSourceType;
use App\Enums\Status;
use App\Enums\SyncRunStatus;
use App\Jobs\CopyAttributesToPlaylist;
use App\Jobs\DuplicatePlaylist;
use App\Models\Category;
use App\Models\Channel;
use App\Models\Group;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\StreamProfile;
use App\Models\SyncRun;
use App\Models\User;
use App\Panel\Channels\UpdateChannels;
use App\Panel\Playlists\CopyPlaylistChanges;
use App\Panel\Playlists\DuplicatePlaylists;
use App\Panel\Playlists\ProcessPlaylists;
use App\Panel\Playlists\ProcessPlaylistSeries;
use App\Panel\Playlists\ProcessPlaylistVod;
use App\Panel\Playlists\PurgePlaylistSeries;
use App\Panel\Playlists\ResetPlaylistProcessing;
use App\Panel\Playlists\ResetPlaylists;
use App\Panel\Tmdb\FetchTmdbMetadata;
use App\Services\RustPanel;
use App\Services\RustWorker;
use Illuminate\Auth\Access\AuthorizationException;
use Illuminate\Http\Client\Request as ClientRequest;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Illuminate\Validation\ValidationException;
use Symfony\Component\HttpKernel\Exception\HttpException;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();
    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->createQuietly([
        'status' => Status::Processing,
        'processing' => ['live_processing' => true, 'vod_processing' => true, 'series_processing' => false],
        'progress' => 40,
        'channels' => 12,
        'errors' => 'boom',
    ]);
    $this->run = SyncRun::factory()->create(['playlist_id' => $this->playlist->id, 'status' => SyncRunStatus::Running->value]);
});

function panelRequestHeaders(int $userId, string $path, string $body, ?int $timestamp = null): array
{
    $timestamp = (string) ($timestamp ?? time());

    return [
        'X-Panel-User' => (string) $userId,
        'X-Panel-Timestamp' => $timestamp,
        'X-Panel-Signature' => RustPanel::signature($timestamp, $userId, 'POST', $path, $body),
        'Accept' => 'application/json',
        'Content-Type' => 'application/json',
    ];
}

it('resets a playlist and cancels its running sync in-process when the worker is off', function () {
    $result = ResetPlaylists::run(['ids' => [$this->playlist->id]], $this->user);

    expect($result)->toBe(['reset' => [$this->playlist->id]]);
    $playlist = $this->playlist->fresh();
    expect($playlist->status)->toBe(Status::Pending)
        ->and($playlist->processing)->toBe(['live_processing' => false, 'vod_processing' => false, 'series_processing' => false])
        ->and($playlist->channels)->toBe(0)
        ->and($playlist->errors)->toBeNull()
        ->and($this->run->fresh()->status)->toBe(SyncRunStatus::Cancelled->value);
});

it('clears only the processing flags', function () {
    ResetPlaylistProcessing::run(['ids' => [$this->playlist->id]], $this->user);

    $playlist = $this->playlist->fresh();
    expect($playlist->status)->toBe(Status::Processing)
        ->and($playlist->channels)->toBe(12)
        ->and($playlist->processing)->toBe(['live_processing' => false, 'vod_processing' => false, 'series_processing' => false]);
});

it('refuses another user\'s playlist, a missing one and bad input before writing anything', function () {
    $other = User::factory()->create();
    expect(fn () => ResetPlaylists::run(['ids' => [$this->playlist->id]], $other))
        ->toThrow(AuthorizationException::class)
        ->and(fn () => ResetPlaylists::run(['ids' => [$this->playlist->id, 999999]], $this->user))
        ->toThrow(HttpException::class)
        ->and(fn () => ResetPlaylists::run(['ids' => []], $this->user))
        ->toThrow(ValidationException::class);

    expect($this->playlist->fresh()->status)->toBe(Status::Processing);
});

it('serves the signed route and refuses unsigned, tampered or stale requests', function () {
    $path = '/internal/panel/'.ResetPlaylists::PATH;
    $body = json_encode(['ids' => [$this->playlist->id]]);

    $this->call('POST', $path, [], [], [], $this->transformHeadersToServerVars(['Accept' => 'application/json']), $body)
        ->assertUnauthorized();
    $this->call('POST', $path, [], [], [], $this->transformHeadersToServerVars(panelRequestHeaders($this->user->id, $path, '{"ids":[]}')), $body)
        ->assertUnauthorized();
    $this->call('POST', $path, [], [], [], $this->transformHeadersToServerVars(panelRequestHeaders($this->user->id, $path, $body, time() - 3600)), $body)
        ->assertUnauthorized();
    expect($this->playlist->fresh()->status)->toBe(Status::Processing);

    $this->call('POST', $path, [], [], [], $this->transformHeadersToServerVars(panelRequestHeaders($this->user->id, $path, $body)), $body)
        ->assertOk()
        ->assertExactJson(['reset' => [$this->playlist->id]]);
    expect($this->playlist->fresh()->status)->toBe(Status::Pending);
});

it('starts a forced import in the playlist\'s running sync run', function () {
    $this->playlist->update(['vod_progress' => 30, 'resync_attempt' => 2]);

    $result = ProcessPlaylists::run(['ids' => [$this->playlist->id]], $this->user);

    expect($result)->toBe(['processing' => [$this->playlist->id], 'media_server' => []]);
    $playlist = $this->playlist->fresh();
    expect($playlist->progress)->toEqual(0)
        ->and($playlist->vod_progress)->toEqual(0)
        ->and($playlist->resync_attempt)->toBe(0);
    // The run still going is the one the import joins
    $imports = app(RustWorker::class)->pushedData('playlist.import');
    expect($imports)->toHaveCount(1)
        ->and($imports[0]['force'])->toBeTrue()
        ->and($imports[0]['sync_run_id'])->toBe($this->run->id);
});

it('syncs a media server playlist\'s library, Plex included, and imports one without an integration', function () {
    $plex = Playlist::factory()->for($this->user)->createQuietly(['source_type' => PlaylistSourceType::Plex]);
    $integration = MediaServerIntegration::factory()->for($this->user)->create(['playlist_id' => $plex->id]);
    $emby = Playlist::factory()->for($this->user)->createQuietly(['source_type' => PlaylistSourceType::Emby]);

    app(RustWorker::class)->pushed = [];

    $result = ProcessPlaylists::run(['ids' => [$plex->id, $emby->id]], $this->user);

    expect($result)->toBe(['processing' => [$emby->id], 'media_server' => [$plex->id]]);
    expect(collect(app(RustWorker::class)->pushed)->where('job', 'media-server.start')->pluck('data.integration_id')->all())
        ->toBe([$integration->id]);
    expect(app(RustWorker::class)->pushedData('playlist.import'))->toHaveCount(1);
    expect(SyncRun::where('playlist_id', $emby->id)->where('trigger', 'filament_refresh')->exists())->toBeTrue();
});

it('fetches series and VOD metadata, overwriting only when asked', function () {
    ProcessPlaylistSeries::run(['ids' => [$this->playlist->id], 'overwrite_existing' => true], $this->user);
    ProcessPlaylistVod::run(['ids' => [$this->playlist->id]], $this->user);

    expect(app(RustWorker::class)->pushedData('series.process'))->toBe([['playlist_id' => $this->playlist->id, 'user_id' => $this->user->id, 'overwrite_existing' => true, 'import' => true]])
        ->and(app(RustWorker::class)->pushedData('vod.process'))->toBe([['channel_ids' => null, 'playlist_id' => $this->playlist->id, 'force' => false]]);
    expect($this->playlist->fresh()->progress)->toEqual(0)
        ->and(fn () => ProcessPlaylistVod::run(['ids' => [$this->playlist->id], 'overwrite_existing' => 'yes'], $this->user))
        ->toThrow(ValidationException::class);
});

it('duplicates a playlist under the name given', function () {
    expect(DuplicatePlaylists::run(['ids' => [$this->playlist->id], 'name' => 'Copy'], $this->user))
        ->toBe(['duplicating' => $this->playlist->id])
        ->and(fn () => DuplicatePlaylists::run(['ids' => [$this->playlist->id]], $this->user))
        ->toThrow(ValidationException::class)
        ->and(fn () => DuplicatePlaylists::run(['ids' => [$this->playlist->id], 'name' => 'Copy'], User::factory()->create()))
        ->toThrow(AuthorizationException::class);

    Bus::assertDispatched(DuplicatePlaylist::class, fn (DuplicatePlaylist $job): bool => $job->name === 'Copy' && $job->playlist->is($this->playlist));
    Bus::assertDispatchedTimes(DuplicatePlaylist::class, 1);
});

it('copies changes onto another of the user\'s playlists, matching by URL unless told otherwise', function () {
    $target = Playlist::factory()->for($this->user)->create();

    expect(CopyPlaylistChanges::run(['ids' => [$this->playlist->id], 'target_playlist_id' => $target->id, 'channel_attributes' => ['name', 'logo']], $this->user))
        ->toBe(['copying' => $this->playlist->id, 'target' => $target->id])
        ->and(fn () => CopyPlaylistChanges::run(['ids' => [$this->playlist->id]], $this->user))
        ->toThrow(ValidationException::class)
        ->and(fn () => CopyPlaylistChanges::run(['ids' => [$this->playlist->id], 'target_playlist_id' => Playlist::factory()->create()->id], $this->user))
        ->toThrow(AuthorizationException::class)
        ->and(fn () => CopyPlaylistChanges::run(['ids' => [$this->playlist->id], 'target_playlist_id' => 999999], $this->user))
        ->toThrow(HttpException::class);

    Bus::assertDispatched(CopyAttributesToPlaylist::class, fn (CopyAttributesToPlaylist $job): bool => $job->source->is($this->playlist)
        && $job->targetId === $target->id
        && $job->channelAttributes === ['name', 'logo']
        && $job->channelMatchAttributes === ['url']
        && ! $job->allAttributes && ! $job->overwrite && ! $job->createIfMissing);
    Bus::assertDispatchedTimes(CopyAttributesToPlaylist::class, 1);
});

it('fetches TMDB metadata for a playlist\'s VOD, or for VOD groups and series categories', function () {
    $groups = Group::factory()->for($this->user)->for($this->playlist)->count(2)->create();
    $category = Category::factory()->for($this->user)->for($this->playlist)->create();

    expect(FetchTmdbMetadata::run(['type' => 'vod', 'scope' => 'playlist', 'ids' => [$this->playlist->id], 'overwrite_existing' => true], $this->user))
        ->toBe(['fetching' => [$this->playlist->id]])
        ->and(FetchTmdbMetadata::run(['type' => 'vod', 'scope' => 'groups', 'ids' => $groups->modelKeys()], $this->user))
        ->toBe(['fetching' => $groups->modelKeys()])
        ->and(FetchTmdbMetadata::run(['type' => 'series', 'scope' => 'groups', 'ids' => [$category->id]], $this->user))
        ->toBe(['fetching' => [$category->id]])
        ->and(fn () => FetchTmdbMetadata::run(['type' => 'movies', 'scope' => 'playlist', 'ids' => [$this->playlist->id]], $this->user))
        ->toThrow(ValidationException::class)
        ->and(fn () => FetchTmdbMetadata::run(['type' => 'series', 'scope' => 'groups', 'ids' => [$category->id]], User::factory()->create()))
        ->toThrow(AuthorizationException::class);

    expect(app(RustWorker::class)->followUps())->toBe([
        ['step' => 'tmdb_lookup', 'vod_playlist_id' => $this->playlist->id, 'series_playlist_id' => null, 'overwrite_existing' => true, 'user_id' => $this->user->id],
        ['step' => 'tmdb_lookup', 'vod_group_ids' => $groups->modelKeys(), 'series_category_ids' => null, 'overwrite_existing' => false, 'user_id' => $this->user->id],
        ['step' => 'tmdb_lookup', 'vod_group_ids' => null, 'series_category_ids' => [$category->id], 'overwrite_existing' => false, 'user_id' => $this->user->id],
    ]);
});

it('purges only the selected playlist\'s series', function () {
    Series::factory()->for($this->user)->for($this->playlist)->count(2)->create();
    $other = Series::factory()->for($this->user)->for(Playlist::factory()->for($this->user))->create();

    expect(PurgePlaylistSeries::run(['ids' => [$this->playlist->id]], $this->user))->toBe(['purged' => 2])
        ->and(Series::query()->pluck('id')->all())->toBe([$other->id])
        ->and(fn () => PurgePlaylistSeries::run(['ids' => [$other->playlist_id]], User::factory()->create()))
        ->toThrow(AuthorizationException::class);
});

it('sets one column on the selected channels, with the side effects their bulk actions had', function () {
    $channels = Channel::factory()->for($this->user)->for($this->playlist)->count(3)->createQuietly([
        'enabled' => false, 'can_merge' => true, 'stream_profile_id' => null,
    ]);
    $managed = $channels->last();
    $managed->forceFill(['aio_integration_id' => MediaServerIntegration::factory()->for($this->user)->createQuietly()->id, 'can_merge' => false])->saveQuietly();
    $ids = $channels->modelKeys();
    [$first, $second, $third] = StreamProfile::factory()->for($this->user)->count(3)->create()->modelKeys();

    expect(UpdateChannels::run(['ids' => $ids, 'values' => ['enabled' => true]], $this->user))->toBe(['updated' => 3])
        ->and(UpdateChannels::run(['ids' => $ids, 'values' => ['can_merge' => true]], $this->user))->toBe(['updated' => 2])
        ->and(UpdateChannels::run(['ids' => $ids, 'values' => ['can_merge' => false]], $this->user))->toBe(['updated' => 2])
        ->and(UpdateChannels::run(['ids' => $ids, 'values' => ['tvg_type' => '  movie ']], $this->user))->toBe(['updated' => 3])
        ->and(UpdateChannels::run(['ids' => $ids, 'values' => ['stream_id_custom' => '0']], $this->user))->toBe(['updated' => 3])
        ->and(UpdateChannels::run(['ids' => [$ids[0]], 'values' => ['stream_profile_id' => $first]], $this->user))->toBe(['updated' => 1])
        ->and(UpdateChannels::run(['ids' => $ids, 'values' => ['stream_profile_id' => $second]], $this->user))->toBe(['updated' => 2])
        ->and(UpdateChannels::run(['ids' => $ids, 'values' => ['stream_profile_id' => $third], 'overwrite' => true], $this->user))->toBe(['updated' => 3])
        ->and(Channel::query()->whereKey($ids)->pluck('tvg_type')->unique()->all())->toBe(['movie'])
        ->and(Channel::query()->whereKey($ids)->whereNull('stream_id_custom')->count())->toBe(3)
        ->and(Channel::query()->whereKey($ids)->where('enabled', true)->count())->toBe(3);
});

it('refuses a channel selection with another user\'s or a missing channel, two columns, or an unknown one', function () {
    $channel = Channel::factory()->for($this->user)->for($this->playlist)->createQuietly(['enabled' => false]);
    $foreign = Channel::factory()->createQuietly();

    expect(fn () => UpdateChannels::run(['ids' => [$channel->id, $foreign->id], 'values' => ['enabled' => true]], $this->user))
        ->toThrow(HttpException::class, 'This action is unauthorized.')
        ->and(fn () => UpdateChannels::run(['ids' => [$channel->id, 999999], 'values' => ['enabled' => true]], $this->user))
        ->toThrow(HttpException::class, 'Channel not found.')
        ->and(fn () => UpdateChannels::run(['ids' => [$channel->id], 'values' => ['enabled' => true, 'shift' => 1]], $this->user))
        ->toThrow(ValidationException::class)
        ->and(fn () => UpdateChannels::run(['ids' => [$channel->id], 'values' => ['title' => 'x']], $this->user))
        ->toThrow(ValidationException::class)
        ->and(fn () => UpdateChannels::run(['ids' => [$channel->id], 'values' => ['enabled' => 'yes']], $this->user))
        ->toThrow(ValidationException::class)
        ->and($channel->fresh()->enabled)->toBeFalse();
});

describe('with the worker enabled', function () {
    beforeEach(function () {
        $worker = Mockery::mock(RustWorker::class)->makePartial();
        $worker->shouldReceive('isEnabled')->andReturnTrue();
        $worker->shouldReceive('recordReset');
        app()->instance(RustWorker::class, $worker);
        config(['services.rust_worker.http_url' => 'http://rust.test']);
    });

    it('signs the call to the Rust app and returns its answer', function () {
        Http::fake(['rust.test/*' => Http::response(['reset' => [$this->playlist->id]])]);

        expect(ResetPlaylists::run(['ids' => [$this->playlist->id]], $this->user))
            ->toBe(['reset' => [$this->playlist->id]]);

        Http::assertSent(function (ClientRequest $request): bool {
            $path = '/internal/panel/playlists/reset';

            return $request->url() === 'http://rust.test'.$path
                && hash_equals(RustPanel::signature($request->header('X-Panel-Timestamp')[0], $this->user->id, 'POST', $path, $request->body()), $request->header('X-Panel-Signature')[0]);
        });
        // The Rust app did the work, so PHP didn't
        expect($this->playlist->fresh()->status)->toBe(Status::Processing);
    });

    it('runs the PHP action when the Rust app hands the request back', function () {
        Http::fake(['rust.test/*' => Http::response('', 200, ['X-Accel-Redirect' => '/@php'])]);

        ResetPlaylists::run(['ids' => [$this->playlist->id]], $this->user);

        expect($this->playlist->fresh()->status)->toBe(Status::Pending);
    });

    it('turns the Rust app\'s refusals into the PHP action\'s exceptions', function () {
        Http::fakeSequence('rust.test/*')
            ->push(['message' => 'The ids field is required.', 'errors' => ['ids' => ['The ids field is required.']]], 422)
            ->push(['message' => 'This action is unauthorized.'], 403)
            ->push(['message' => 'Playlist not found.'], 404);
        $run = fn () => ResetPlaylists::run(['ids' => [1]], $this->user);

        expect($run)->toThrow(ValidationException::class)
            ->and($run)->toThrow(AuthorizationException::class)
            ->and($run)->toThrow(HttpException::class, 'Playlist not found.');
    });
});
