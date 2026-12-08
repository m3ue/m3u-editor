<?php

/**
 * The sync-listener suite: SyncListener for a finished playlist, custom playlist or EPG sync,
 * in PHP (the queue faked) or as the worker's `sync:completed`. Each side prints a case's label,
 * then one JSON line per job, chain, editor request and plugin hook it fired: PHP's jobs as the
 * worker job each hands its work to (a chain's later jobs under `then`), so both sides read
 * alike. The playlists cover their name rules, channel merges (live, VOD, a missing preferred
 * playlist), recurring scrubbers, live probe, series merge and custom playlist rules, the
 * pipeline runs that already did some of it, and failed and unfinished syncs; then custom
 * playlists with and without processing rules, and completed and failed EPGs. A Plex DVR
 * integration is eligible, so PHP queues the DVR sync the worker requests. The suite then
 * compares what the EPG cache rebuild left on the EPGs and the tags the custom playlist rules
 * resolved. PHP's side is a golden recorded from 8fddba421, before the listener handed off to
 * the worker; the `php` mode reproduces it only from there.
 *
 * Usage: DB_DATABASE=<copy> php sync_listener.php setup <playlist_id>
 *        DB_DATABASE=<copy> php sync_listener.php php <playlist_id>
 *        DB_DATABASE=<copy> php sync_listener.php cases <playlist_id> <out.json>
 *        DB_DATABASE=<copy> php sync_listener.php status <playlist_id>
 */

use App\Enums\Status;
use App\Enums\SyncRunPhase;
use App\Events\SyncCompleted;
use App\Jobs\AutoSyncGroupsToCustomPlaylist;
use App\Jobs\GenerateEpgCache;
use App\Jobs\MergeChannels;
use App\Jobs\MergeEpisodes;
use App\Jobs\ProbeChannelStreams;
use App\Jobs\ProcessChannelScrubber;
use App\Jobs\RunCustomPlaylistProcessing;
use App\Jobs\RunPlaylistFindReplaceRules;
use App\Jobs\RunPlaylistSortAlpha;
use App\Jobs\SyncPlexDvrJob;
use App\Listeners\SyncListener;
use App\Models\ChannelScrubber;
use App\Models\CustomPlaylist;
use App\Models\Epg;
use App\Models\Group;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\PostProcess;
use App\Models\SyncRun;
use App\Plugins\PluginHookDispatcher;
use App\Services\RustWorker;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\DB;
use Spatie\Tags\Tag;

require __DIR__.'/bootstrap.php';

$mode = $argv[1];
$playlist = Playlist::findOrFail((int) $argv[2]);

/** A fixture playlist, custom playlist or EPG by its name. */
$named = fn (string $class, string $name): ?int => $class::query()->where('name', "Listener {$name}")->value('id');

/**
 * Each case: its model and id, and the pipeline run it finished, by the run's trigger.
 *
 * @return list<array{label: string, model: string, id: int, sync_run_id: ?int}>
 */
$cases = function () use ($playlist, $named): array {
    $run = fn (string $trigger): ?int => SyncRun::query()->where('trigger', "listener-{$trigger}")->value('id');
    $case = fn (string $label, string $model, ?int $id, ?int $runId = null): array => ['label' => $label, 'model' => $model, 'id' => $id ?? 999999, 'sync_run_id' => $runId];

    return [
        $case('full', 'playlist', $playlist->id),
        $case('full-other-run', 'playlist', $playlist->id, $run('other')),
        $case('run-all-done', 'playlist', $playlist->id, $run('all-done')),
        $case('run-merge-done', 'playlist', $playlist->id, $run('merge-done')),
        $case('run-probe-done', 'playlist', $playlist->id, $run('probe-done')),
        $case('find-replace-only', 'playlist', $named(Playlist::class, 'Find Replace')),
        $case('sort-only', 'playlist', $named(Playlist::class, 'Sort')),
        $case('vod-merge-scrubber', 'playlist', $named(Playlist::class, 'VOD Merge')),
        $case('scrubbers-only', 'playlist', $named(Playlist::class, 'Scrubbers')),
        $case('missing-preferred', 'playlist', $named(Playlist::class, 'Missing Preferred')),
        $case('failed', 'playlist', $named(Playlist::class, 'Failed')),
        $case('processing', 'playlist', $named(Playlist::class, 'Processing')),
        $case('playlist-missing', 'playlist', null),
        $case('custom-processing', 'custom_playlist', $named(CustomPlaylist::class, 'Processing')),
        $case('custom-no-rules', 'custom_playlist', $named(CustomPlaylist::class, 'Disabled Rules')),
        $case('custom-missing', 'custom_playlist', null),
        $case('epg-completed', 'epg', $named(Epg::class, 'Completed')),
        $case('epg-failed', 'epg', $named(Epg::class, 'Failed')),
        $case('epg-missing', 'epg', null),
    ];
};

if ($mode === 'setup') {
    $user = $playlist->user;
    $postProcess = fn (string $name): PostProcess => PostProcess::factory()->for($user)->create(['name' => "Listener {$name}", 'event' => 'synced', 'enabled' => true]);
    $synced = $postProcess('Synced');
    $disabled = $postProcess('Disabled');
    $disabled->update(['enabled' => false]);
    $other = $postProcess('Other Event');
    $other->update(['event' => 'created']);

    $plain = Playlist::factory()->for($user)->createQuietly(['name' => 'Listener Failover']);
    $findReplace = [
        ['enabled' => true, 'target' => 'channels', 'column' => 'title', 'find_replace' => 'HD', 'replace_with' => '', 'use_regex' => false],
        ['enabled' => false, 'target' => 'channels', 'column' => 'name', 'find_replace' => 'x', 'replace_with' => 'y', 'use_regex' => false],
    ];
    $sort = [['enabled' => true, 'target' => 'live_groups', 'column' => 'title', 'sort' => 'ASC', 'group' => []]];

    // The imported playlist: every step configured
    $live = Group::query()->where('playlist_id', $playlist->id)->where('type', 'live')->orderBy('id')->limit(3)->pluck('id')->all();
    $vod = Group::query()->where('playlist_id', $playlist->id)->where('type', 'vod')->orderBy('id')->limit(2)->pluck('id')->all();
    $categories = DB::table('categories')->where('playlist_id', $playlist->id)->orderBy('id')->limit(2)->pluck('id')->all();
    DB::table('groups')->where('id', $live[2])->update(['deleted_at' => now()]);
    $liveTarget = CustomPlaylist::factory()->for($user)->createQuietly(['name' => 'Listener Live Target', 'uuid' => 'listener-live']);
    $seriesTarget = CustomPlaylist::factory()->for($user)->createQuietly(['name' => 'Listener Series Target', 'uuid' => 'listener-series']);
    Tag::findOrCreate('Listener Picks', 'listener-live');
    $playlist->forceFill([
        'status' => Status::Completed,
        'find_replace_rules' => $findReplace,
        'sort_alpha_config' => $sort,
        'auto_merge_channels_enabled' => true,
        'auto_merge_deactivate_failover' => true,
        'auto_merge_config' => [
            'merge_vod' => '1',
            'merge_series' => true,
            'merge_key' => 'tmdb_id',
            'check_resolution' => true,
            'new_channels_only' => false,
            'preferred_playlist_id' => (string) $plain->id,
            'failover_playlists' => [['playlist_failover_id' => $plain->id], $playlist->id],
            'priority_keywords' => ['FHD'],
        ],
        'auto_probe_streams' => true,
        'auto_probe_streams_only_unprobed' => false,
        'auto_probe_streams_include_disabled' => true,
        'probe_timeout' => 25,
        'probe_use_batching' => true,
        'auto_sync_to_custom_config' => [
            ['enabled' => true, 'custom_playlist_id' => $liveTarget->id, 'type' => 'live_groups', 'groups' => [$live[0], (string) $live[1], $live[2], 999999], 'mode' => 'original', 'sync_mode' => 'full_sync', 'channels' => [3, '7'], 'channel_name_patterns' => ['^News', 5]],
            ['enabled' => '1', 'custom_playlist_id' => (string) $liveTarget->id, 'type' => 'vod_groups', 'groups' => $vod, 'mode' => 'select', 'category' => 'listener-picks', 'sync_mode' => 'add_only'],
            ['enabled' => true, 'custom_playlist_id' => $seriesTarget->id, 'type' => 'series_categories', 'groups' => $categories, 'mode' => 'create', 'new_category' => 'Listener Binge', 'channels' => [1]],
            // The listener takes a "new only" rule's saved groups as selected ones
            ['enabled' => true, 'custom_playlist_id' => $liveTarget->id, 'type' => 'live_groups', 'group_filter' => 'new_only', 'groups' => [$live[1]], 'mode' => 'original'],
            ['enabled' => true, 'custom_playlist_id' => $liveTarget->id, 'type' => 'live_groups', 'group_filter' => 'new_only', 'mode' => 'original'],
            ['enabled' => false, 'custom_playlist_id' => $liveTarget->id, 'type' => 'live_groups', 'groups' => [$live[0]]],
            ['enabled' => true, 'custom_playlist_id' => 999999, 'type' => 'live_groups', 'groups' => [$live[0]]],
            ['enabled' => true, 'custom_playlist_id' => 0, 'type' => 'live_groups', 'groups' => [$live[0]]],
        ],
    ])->saveQuietly();
    $playlist->postProcesses()->attach([$synced->id, $disabled->id, $other->id]);
    foreach ([[true, 'Recurring A'], [false, 'One-off'], [true, 'Recurring B']] as [$recurring, $name]) {
        ChannelScrubber::query()->insert(['name' => "Listener {$name}", 'user_id' => $user->id, 'playlist_id' => $playlist->id, 'recurring' => $recurring, 'created_at' => now(), 'updated_at' => now()]);
    }
    // Two sync statuses: the listener's post processes name the latest
    foreach ([now()->subDay(), now()->subHour()] as $createdAt) {
        DB::table('playlist_sync_statuses')->insert(['playlist_id' => $playlist->id, 'user_id' => $user->id, 'name' => 'Listener sync', 'created_at' => $createdAt, 'updated_at' => $createdAt]);
    }

    // Pipeline runs: one for another playlist, one that did everything, one each that merged or probed
    $runFor = function (string $trigger, int $playlistId, array $done) use ($user): void {
        SyncRun::create([
            'playlist_id' => $playlistId,
            'user_id' => $user->id,
            'trigger' => "listener-{$trigger}",
            'status' => 'completed',
            'phases' => [...array_map(fn (SyncRunPhase $phase): string => $phase->value, $done), SyncRunPhase::SyncCompleted->value],
            'phase_statuses' => (object) collect($done)->mapWithKeys(fn (SyncRunPhase $phase): array => [$phase->value => ['status' => 'completed']])->all(),
            'context' => ['playlist_id' => $playlistId],
            'started_at' => now(),
        ]);
    };
    $runFor('other', $plain->id, [SyncRunPhase::FindReplace, SyncRunPhase::ChannelMerge, SyncRunPhase::LiveProbe]);
    $runFor('all-done', $playlist->id, [SyncRunPhase::FindReplace, SyncRunPhase::ChannelMerge, SyncRunPhase::LiveProbe, SyncRunPhase::SeriesMerge, SyncRunPhase::CustomPlaylistSync]);
    $runFor('merge-done', $playlist->id, [SyncRunPhase::ChannelMerge]);
    $runFor('probe-done', $playlist->id, [SyncRunPhase::LiveProbe]);

    // The other playlists, each with one part configured
    $make = fn (string $name, array $attributes): Playlist => Playlist::factory()->for($user)->createQuietly(['name' => "Listener {$name}", 'status' => Status::Completed, ...$attributes]);
    $make('Find Replace', ['find_replace_rules' => $findReplace, 'sort_alpha_config' => [['enabled' => false, 'target' => 'live_groups']]]);
    $make('Sort', ['sort_alpha_config' => $sort]);
    $vodMerge = $make('VOD Merge', ['auto_merge_channels_enabled' => false, 'auto_merge_config' => ['merge_vod' => true, 'merge_key' => 'title']]);
    $scrubbers = $make('Scrubbers', ['auto_probe_streams' => true]);
    foreach ([$vodMerge, $scrubbers, $scrubbers] as $index => $owner) {
        ChannelScrubber::query()->insert(['name' => "Listener scrubber {$index}", 'user_id' => $user->id, 'playlist_id' => $owner->id, 'recurring' => true, 'created_at' => now(), 'updated_at' => now()]);
    }
    $make('Missing Preferred', ['auto_merge_channels_enabled' => true, 'auto_probe_streams' => true, 'auto_merge_config' => ['merge_vod' => true, 'merge_series' => true, 'preferred_playlist_id' => 999999]]);
    $failed = $make('Failed', ['status' => Status::Failed, 'find_replace_rules' => $findReplace, 'auto_probe_streams' => true]);
    $failed->postProcesses()->attach($synced->id);
    $make('Processing', ['status' => Status::Processing, 'sort_alpha_config' => $sort]);

    CustomPlaylist::factory()->for($user)->createQuietly([
        'name' => 'Listener Processing',
        'processing_config' => [['enabled' => true, 'type' => 'sort', 'target' => 'groups'], ['enabled' => false, 'type' => 'renumber'], ['enabled' => '1', 'type' => 'renumber', 'start' => 100]],
    ]);
    CustomPlaylist::factory()->for($user)->createQuietly(['name' => 'Listener Disabled Rules', 'processing_config' => [['enabled' => false, 'type' => 'sort']]]);

    $epg = fn (string $name, Status $status, array $attributes = []): Epg => Epg::factory()->for($user)->createQuietly(['name' => "Listener {$name}", 'status' => $status, ...$attributes]);
    $completed = $epg('Completed', Status::Completed, ['is_cached' => true, 'cache_meta' => ['programmes' => 12], 'processing_phase' => 'cache', 'processing_started_at' => now()]);
    $completed->postProcesses()->attach($synced->id);
    $epg('Failed', Status::Failed)->postProcesses()->attach($synced->id);

    // An eligible Plex DVR integration: PHP queues the DVR sync the worker requests
    MediaServerIntegration::factory()->for($user)->create(['name' => 'Listener Plex', 'type' => 'plex'])
        ->forceFill(['enabled' => true, 'plex_management_enabled' => true, 'plex_dvr_id' => 'dvr-1', 'plex_dvr_tuners' => ['t1']])->saveQuietly();

    echo json_encode(['cases' => count($cases())]), "\n";

    return;
}

if ($mode === 'cases') {
    file_put_contents($argv[3], json_encode($cases()));

    return;
}

if ($mode === 'status') {
    foreach (Epg::query()->where('name', 'like', 'Listener %')->orderBy('id')->get() as $epg) {
        echo json_encode(['epg' => $epg->name, 'status' => $epg->status, 'is_cached' => $epg->is_cached, 'cache_meta' => $epg->cache_meta, 'processing_started_at' => $epg->processing_started_at, 'processing_phase' => $epg->processing_phase]), "\n";
    }
    foreach (DB::table('tags')->orderBy('id')->get(['name', 'slug', 'type']) as $tag) {
        echo json_encode(['tag' => $tag]), "\n";
    }
    foreach (DB::table('taggables')->join('tags', 'tags.id', '=', 'taggables.tag_id')->where('taggable_type', (new CustomPlaylist)->getMorphClass())->orderBy('taggable_id')->orderBy('tags.id')->get(['taggable_id', 'tags.name', 'tags.type']) as $attached) {
        echo json_encode(['attached' => $attached]), "\n";
    }

    return;
}

// PHP's side: each case's SyncCompleted, the queue faked
$pushed = [];
$worker = Mockery::mock(RustWorker::class)->makePartial();
$worker->shouldReceive('push')->andReturnUsing(function (string $job, array $data) use (&$pushed): string {
    $pushed[] = [$job, $data];

    return 'parity';
});
app()->instance(RustWorker::class, $worker);
$hooks = [];
$dispatcher = Mockery::mock(PluginHookDispatcher::class);
$dispatcher->shouldReceive('dispatch')->andReturnUsing(function (string $hook, array $payload = [], array $options = []) use (&$hooks) {
    $hooks[] = ['job' => 'hook', 'hook' => $hook, 'payload' => $payload, 'options' => $options];

    return collect();
});
app()->instance(PluginHookDispatcher::class, $dispatcher);

$timezone = date_default_timezone_get();
$request = fn (string $job, array $data): array => ['job' => 'request', 'request' => $job, 'data' => $data];

/** The worker job a PHP job hands its work to, as the worker side prints it (null: none). */
$line = function (object $job) use ($timezone, $request): ?array {
    return match (true) {
        $job instanceof RunPlaylistFindReplaceRules, $job instanceof RunPlaylistSortAlpha => (function () use ($job, $timezone): array {
            $playlist = $job->playlist->fresh();
            $findReplace = $job instanceof RunPlaylistFindReplaceRules;

            return ['job' => 'playlist.find-replace-rules', 'playlist_id' => $playlist->id, 'user_id' => $playlist->user_id, 'rules' => $findReplace ? count($playlist->find_replace_rules ?? []) : 0, 'sort_rules' => $findReplace ? 0 : count($playlist->sort_alpha_config ?? []), 'timezone' => $timezone, 'context' => ['sync_run_id' => null]];
        })(),
        $job instanceof MergeChannels => Playlist::find($job->playlistId) === null ? null
            : ['job' => 'playlist.channel-merge', 'playlist_id' => $job->playlistId, 'merges' => [$job->rustOptions()], 'timezone' => $timezone, 'context' => ['sync_run_id' => null, 'user_id' => $job->user->id]],
        $job instanceof MergeEpisodes => Playlist::find($job->playlistId) === null ? null
            : ['job' => 'playlist.series-merge', 'playlist_id' => $job->playlistId, 'merge' => $job->rustOptions(), 'timezone' => $timezone, 'context' => ['sync_run_id' => null, 'user_id' => $job->user->id]],
        $job instanceof ProbeChannelStreams => ['job' => 'playlist.probe-live-streams', 'options' => $job->rustOptions(Playlist::find($job->playlistId)), 'timezone' => $timezone, 'context' => ['sync_run_id' => null, 'channel_ids' => null]],
        $job instanceof ProcessChannelScrubber => $request('process_channel_scrubber', ['channel_scrubber_id' => $job->channelScrubberId]),
        $job instanceof GenerateEpgCache => $request('generate_epg_cache', ['uuid' => $job->uuid]),
        $job instanceof SyncPlexDvrJob => $request('plex_dvr_sync', ['trigger' => $job->trigger]),
        $job instanceof RunCustomPlaylistProcessing => ['job' => 'custom-playlist.processing', 'options' => ['custom_playlist_id' => $job->customPlaylist->id, 'uuid' => $job->customPlaylist->uuid, 'rules' => $job->customPlaylist->enabledProcessingRules()->all()], 'context' => ['custom_playlist_id' => $job->customPlaylist->id]],
        $job instanceof AutoSyncGroupsToCustomPlaylist => (function () use ($job): ?array {
            try {
                // With the defaults the worker reads for a partial sync's missing full sync fields
                $options = $job->rustOptions() + ['active_group_ids' => [], 'owns_all_tracked_rows' => false, 'sibling_group_ids' => []];

                return ['job' => 'playlist.custom-playlist-sync', 'playlist_id' => $job->playlistId, 'options' => $options, 'context' => ['sync_run_id' => null, 'rule' => $job->arguments(), 'pending' => []]];
            } catch (Throwable) {
                return null;
            }
        })(),
        default => ['job' => $job::class],
    };
};

$models = ['playlist' => Playlist::class, 'custom_playlist' => CustomPlaylist::class, 'epg' => Epg::class];
foreach ($cases() as $case) {
    Bus::fake();
    // The unique jobs' locks (the Plex DVR sync's) from the case before
    Cache::getStore()->locks = [];
    $pushed = [];
    $hooks = [];
    $model = $models[$case['model']]::find($case['id']);
    if ($model !== null) {
        (new SyncListener)->handle(new SyncCompleted($model, 'playlist', $case['sync_run_id']));
    }

    $lines = [];
    // Every job the fake recorded, of any class
    $dispatched = (fn (): array => $this->commands)->call(Bus::getFacadeRoot());
    foreach (array_merge(...array_values($dispatched)) as $job) {
        $first = $line($job);
        // A missing preferred playlist's merge does nothing, so its chain goes straight on
        $chain = array_values(array_filter(array_map(fn (string $serialized): ?array => $line(unserialize($serialized)), $job->chained ?? [])));
        if ($first === null) {
            if ($chain === []) {
                continue;
            }
            $first = array_shift($chain);
        }
        if ($chain !== []) {
            $first['then'] = $chain;
        }
        $lines[] = $first;
    }
    foreach ($pushed as [$name, $data]) {
        $lines[] = $name === 'post-process.run'
            ? ['job' => 'post-process.run', 'post_process_id' => $data['post_process_id'], 'target' => $data['target'], 'sync_status_id' => $data['sync_status_id']]
            : ['job' => 'pushed', 'name' => $name];
    }
    array_push($lines, ...$hooks);

    echo json_encode(['case' => $case['label']]), "\n";
    $encoded = array_map(fn (array $line): string => json_encode($line), $lines);
    sort($encoded);
    echo implode("\n", $encoded), $encoded === [] ? '' : "\n";
}
