<?php

/**
 * The opt-in hand-off of the sync pipeline's Find & Replace and Channel Enable/Disable Rules
 * phases to the Rust worker, and the handlers the worker queues back. The Rust side's rules
 * are checked against the PHP jobs by the recorded-sync parity runs.
 */

use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Jobs\AutoSyncGroupsToCustomPlaylist;
use App\Jobs\CompleteSyncPhase;
use App\Jobs\MergeChannels;
use App\Jobs\RunPlaylistChannelEnableDisableRules;
use App\Jobs\RunPlaylistFindReplaceRules;
use App\Jobs\RunPlaylistSortAlpha;
use App\Jobs\RustWorker\PlaylistRulesFailed;
use App\Jobs\RustWorker\PlaylistRulesRun;
use App\Models\CustomPlaylist;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Notification;
use Spatie\Tags\Tag;

beforeEach(function () {
    Bus::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create([
        'find_replace_rules' => [['enabled' => true, 'target' => 'channels', 'column' => 'title', 'find_replace' => 'HD', 'replace_with' => '']],
        'sort_alpha_config' => [['enabled' => true, 'target' => 'live_groups', 'column' => 'title', 'sort' => 'ASC']],
        'channel_enable_rules' => [['enabled' => true, 'pattern' => 'NO EVENT', 'action' => 'disable']],
    ]));
    $this->run = SyncRun::factory()->create([
        'playlist_id' => $this->playlist->id,
        'status' => SyncRunStatus::Running->value,
        'phases' => [SyncRunPhase::FindReplace->value, SyncRunPhase::ChannelEnableRules->value, SyncRunPhase::ChannelMerge->value, SyncRunPhase::SyncCompleted->value],
        'phase_statuses' => [],
        'context' => ['playlist_id' => $this->playlist->id],
        'finished_at' => null,
    ]);
    $this->queueJob = function (): QueueJob {
        $job = Mockery::mock(QueueJob::class);
        $job->shouldReceive('delete')->once();

        return $job;
    };
});

it('hands the Find & Replace phase to the Rust worker', function () {
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('runFindReplaceRules')->once()->withArgs(
            fn (Playlist $playlist, array $context): bool => $playlist->is($this->playlist)
                && $context === ['sync_run_id' => $this->run->id]
        );
    });

    app(SyncPipelineService::class)->dispatchPhase($this->run, SyncRunPhase::FindReplace);

    Bus::assertNotDispatched(RunPlaylistFindReplaceRules::class);
    Bus::assertNotDispatched(CompleteSyncPhase::class);
});

it('hands the Channel Enable/Disable Rules phase to the Rust worker', function () {
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('runChannelEnableRules')->once()->withArgs(
            fn (Playlist $playlist, array $context): bool => $context === ['sync_run_id' => $this->run->id]
        );
    });

    app(SyncPipelineService::class)->dispatchPhase($this->run, SyncRunPhase::ChannelEnableRules);

    Bus::assertNotDispatched(RunPlaylistChannelEnableDisableRules::class);
});

it('keeps the PHP jobs when the worker is disabled', function () {
    app(SyncPipelineService::class)->dispatchPhase($this->run, SyncRunPhase::FindReplace);

    Bus::assertChained([RunPlaylistFindReplaceRules::class, RunPlaylistSortAlpha::class, CompleteSyncPhase::class]);
});

it('hands a phase with only sort rules to the Rust worker', function () {
    $this->playlist->updateQuietly(['find_replace_rules' => []]);
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('runFindReplaceRules')->once();
    });

    app(SyncPipelineService::class)->dispatchPhase($this->run, SyncRunPhase::FindReplace);

    Bus::assertNotDispatched(RunPlaylistSortAlpha::class);
});

it('summarizes the find & replace and sort rules and completes the phase', function () {
    Notification::fake();

    (new PlaylistRulesRun)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'kind' => 'find_replace',
        'result' => [
            'find_replace' => ['live_channels' => 2, 'vod_channels' => 0, 'series' => 1, 'live_groups' => 0, 'vod_groups' => 0, 'categories' => 0, 'completed_in' => 0.4],
            'sort_alpha' => ['live' => 1, 'vod' => 0, 'series' => 2, 'completed_in' => 0.2],
        ],
        'context' => ['sync_run_id' => $this->run->id],
    ]);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), '2 live channel rules and 1 series rule'));
    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), '1 live rule and 2 Series rules'));
    Bus::assertDispatched(CompleteSyncPhase::class, fn (CompleteSyncPhase $job): bool => $job->phase === SyncRunPhase::FindReplace);
    Bus::assertNotDispatched(RunPlaylistSortAlpha::class);
});

it('skips the notifications of rules that did not run', function () {
    Notification::fake();

    (new PlaylistRulesRun)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'kind' => 'find_replace',
        'result' => ['find_replace' => null, 'sort_alpha' => null],
        'context' => ['sync_run_id' => $this->run->id],
    ]);

    Notification::assertNothingSent();
    Bus::assertDispatched(CompleteSyncPhase::class);
});

it('reports the enable/disable rules and completes their phase', function () {
    Notification::fake();

    (new PlaylistRulesRun)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'kind' => 'channel_enable',
        'result' => ['ran' => true, 'enabled' => 3, 'disabled' => 2, 'invalid_rules' => ['Broken'], 'completed_in' => 0.2],
        'context' => ['sync_run_id' => $this->run->id],
    ]);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), 'Enabled 3 and disabled 2 channels')
        && str_contains(json_encode($notification->data), 'Skipped invalid rules: Broken.'));
    Bus::assertDispatched(CompleteSyncPhase::class, fn (CompleteSyncPhase $job): bool => $job->phase === SyncRunPhase::ChannelEnableRules);
});

it('hands the Channel Merge phase to the Rust worker with each merge job\'s settings', function () {
    $this->playlist->updateQuietly([
        'auto_merge_channels_enabled' => true,
        'auto_merge_config' => ['merge_vod' => true, 'check_resolution' => true, 'regex_patterns' => ['/^US/i']],
    ]);
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('mergeChannels')->once()->withArgs(function (Playlist $playlist, array $merges, array $context): bool {
            [$live, $vod] = $merges;
            $options = $live->rustOptions();

            return $context === ['sync_run_id' => $this->run->id]
                && count($merges) === 2
                && $options['user_id'] === $this->user->id
                && $options['playlist_id'] === $this->playlist->id
                && $options['check_resolution'] === true
                && $options['regex_patterns'] === ['/^US/i']
                && $options['content_type'] === 'live'
                && $vod->rustOptions()['content_type'] === 'vod';
        });
    });

    app(SyncPipelineService::class)->dispatchPhase($this->run, SyncRunPhase::ChannelMerge);

    Bus::assertNotDispatched(MergeChannels::class);
});

it('reports each merge and completes the Channel Merge phase', function () {
    Notification::fake();

    (new PlaylistRulesRun)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'kind' => 'channel_merge',
        'result' => ['merges' => [
            ['processed' => 4, 'deactivated' => 2, 'enabled_changed' => true],
            ['processed' => 0, 'deactivated' => 0, 'enabled_changed' => false],
        ]],
        'context' => ['sync_run_id' => $this->run->id],
    ]);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), 'Merged 4 channels successfully. 2 failover channels were deactivated.'));
    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), 'No channels were merged.'));
    Bus::assertDispatched(CompleteSyncPhase::class, fn (CompleteSyncPhase $job): bool => $job->phase === SyncRunPhase::ChannelMerge);
});

it('fails the run when the rules fail', function () {
    (new PlaylistRulesFailed)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'kind' => 'find_replace',
        'result' => ['message' => 'preg_match(): Compilation failed'],
        'context' => ['sync_run_id' => $this->run->id],
    ]);

    expect($this->run->fresh()->status)->toBe(SyncRunStatus::Failed->value);
});

it('hands the first Custom Playlist Sync rule to the Rust worker with its tags resolved', function () {
    $customPlaylist = CustomPlaylist::factory()->create(['user_id' => $this->user->id]);
    $sports = Group::factory()->create(['user_id' => $this->user->id, 'playlist_id' => $this->playlist->id, 'type' => 'live', 'name' => 'Sports']);
    $news = Group::factory()->create(['user_id' => $this->user->id, 'playlist_id' => $this->playlist->id, 'type' => 'live', 'name' => 'News']);
    $this->playlist->updateQuietly(['auto_sync_to_custom_config' => [
        ['enabled' => true, 'type' => 'live_groups', 'groups' => [$sports->id], 'custom_playlist_id' => $customPlaylist->id, 'mode' => 'original', 'sync_mode' => 'full_sync', 'channel_name_patterns' => ['^US']],
        ['enabled' => true, 'type' => 'live_groups', 'groups' => [$news->id], 'custom_playlist_id' => $customPlaylist->id, 'mode' => 'create', 'new_category' => 'Headlines', 'sync_mode' => 'add_only'],
    ]]);
    $this->mock(RustWorker::class, function ($mock) use ($customPlaylist, $sports) {
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('syncCustomPlaylist')->once()->withArgs(function (int $playlistId, array $options, array $context) use ($customPlaylist, $sports): bool {
            $tag = Tag::findFromString('Sports', $customPlaylist->uuid);

            return $playlistId === $this->playlist->id
                && $options['groups'] === [['id' => $sports->id, 'tag_id' => $tag->id]]
                && $options['channel_name_patterns'] === ['/^US/u']
                && $options['active_group_ids'] === [$sports->id]
                && $options['owns_all_tracked_rows'] === false
                && $context['sync_run_id'] === $this->run->id
                && $context['rule']['groupIds'] === [$sports->id]
                && count($context['pending']) === 1
                && $context['pending'][0]['syncMode'] === 'add_only';
        });
    });

    app(SyncPipelineService::class)->dispatchPhase($this->run, SyncRunPhase::CustomPlaylistSync);

    expect($customPlaylist->groupTags()->pluck('name')->all())->toBe(['Sports']);
    Bus::assertNotDispatched(AutoSyncGroupsToCustomPlaylist::class);
    Bus::assertNotDispatched(CompleteSyncPhase::class);
});

it('finishes a Custom Playlist Sync rule and hands over the next one', function () {
    Notification::fake();
    $customPlaylist = CustomPlaylist::factory()->create(['user_id' => $this->user->id]);
    $arguments = (new AutoSyncGroupsToCustomPlaylist(
        userId: $this->user->id,
        playlistId: $this->playlist->id,
        groupIds: [],
        customPlaylistId: $customPlaylist->id,
        data: ['mode' => 'original'],
    ))->arguments();
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('syncCustomPlaylist')->once()->withArgs(
            fn (int $playlistId, array $options, array $context): bool => $context['pending'] === []
        );
    });

    (new PlaylistRulesRun)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'kind' => 'custom_playlist_sync',
        'result' => ['added' => 2, 'removed' => 0, 'detached_tags' => 0, 'active_group_ids' => []],
        'context' => ['sync_run_id' => $this->run->id, 'rule' => $arguments, 'pending' => [$arguments]],
    ]);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), 'Auto-sync to custom playlist completed'));
    Bus::assertNotDispatched(CompleteSyncPhase::class);
});

it('completes the Custom Playlist Sync phase after the last rule', function () {
    Notification::fake();
    $customPlaylist = CustomPlaylist::factory()->create(['user_id' => $this->user->id]);
    $arguments = (new AutoSyncGroupsToCustomPlaylist(
        userId: $this->user->id,
        playlistId: $this->playlist->id,
        groupIds: [],
        customPlaylistId: $customPlaylist->id,
        data: ['mode' => 'original'],
    ))->arguments();

    (new PlaylistRulesRun)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'kind' => 'custom_playlist_sync',
        'result' => ['added' => 0, 'removed' => 0, 'detached_tags' => 0, 'active_group_ids' => []],
        'context' => ['sync_run_id' => $this->run->id, 'rule' => $arguments, 'pending' => []],
    ]);

    Bus::assertDispatched(CompleteSyncPhase::class, fn (CompleteSyncPhase $job): bool => $job->phase === SyncRunPhase::CustomPlaylistSync);
});

it('fails the run when a Custom Playlist Sync rule\'s custom playlist is gone', function () {
    $arguments = ['userId' => $this->user->id, 'playlistId' => $this->playlist->id, 'groupIds' => [1], 'customPlaylistId' => 999999, 'data' => ['mode' => 'original']];

    app(SyncPipelineService::class)->syncNextCustomPlaylistRule($this->run->id, [AutoSyncGroupsToCustomPlaylist::fromArguments($arguments)]);

    expect($this->run->fresh()->status)->toBe(SyncRunStatus::Failed->value);
});
