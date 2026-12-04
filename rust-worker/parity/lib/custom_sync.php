<?php

/**
 * The custom-sync suite: a playlist's Custom Playlist Sync rules (AutoSyncGroupsToCustomPlaylist),
 * case after case on the same database (each case sees what the earlier ones synced), in PHP or
 * as the options the editor hands the Rust worker and its PlaylistRulesRun finish.
 *
 * Usage: DB_DATABASE=<copy> php custom_sync.php setup <playlist_id> <other_playlist_id>
 *        DB_DATABASE=<copy> php custom_sync.php cases
 *        DB_DATABASE=<copy> php custom_sync.php php <playlist_id> <case>
 *        DB_DATABASE=<copy> php custom_sync.php options <playlist_id> <case> <out.json>
 *        DB_DATABASE=<copy> php custom_sync.php callback <out.json>
 *
 * The setup saves the rules on the playlist (a sibling rule, a "New Groups Only" rule, a VOD
 * rule, a series rule, a filtered rule), attaches a groupless custom channel and channels of an
 * unrelated group by hand, and gives a second source playlist a group with the same name as one
 * the main rule syncs, already tagged in the custom playlist.
 */

use App\Events\SyncCompleted;
use App\Jobs\AutoSyncGroupsToCustomPlaylist;
use App\Models\CustomPlaylist;
use App\Models\Playlist;
use App\Services\RustWorker;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Event;
use Illuminate\Support\Str;
use Spatie\Tags\Tag;

require __DIR__.'/bootstrap.php';

Bus::fake();
// Only the processing rules' trigger: model events stay live (tags get their slugs from them)
Event::fake([SyncCompleted::class]);
$mode = $argv[1];

// [rule (index into the playlist's auto_sync_to_custom_config), sync mode, prep]
$cases = [
    'sibling' => [1, 'add_only', null],
    'new-groups-only' => [4, 'add_only', null],
    'main-add-only' => [0, 'add_only', null],
    // Channels moved to an unselected group (#1695), channels deleted outright
    'main-full' => [0, 'full_sync', 'moved-and-deleted'],
    // A selected group soft-deleted: its channels go, and the rule forgets it
    'main-soft-deleted' => [0, 'full_sync', 'soft-delete'],
    // A selected group renamed "0"
    'main-zero-name' => [0, 'full_sync', 'zero-name'],
    'vod-create' => [2, 'full_sync', null],
    'series-original' => [3, 'full_sync', null],
    'series-removed' => [3, 'full_sync', 'series-gone'],
    'filtered' => [5, 'full_sync', null],
    // The filter narrows: channels that no longer match go, hand-attached ones stay
    'filtered-narrowed' => [5, 'full_sync', 'narrow-filter'],
];

if ($mode === 'cases') {
    echo implode(' ', array_keys($cases)), "\n";

    return;
}

if ($mode === 'callback') {
    $pushed = json_decode(file_get_contents($argv[2]), true);
    $queueJob = Mockery::mock(Job::class);
    $queueJob->shouldReceive('delete');
    // PlaylistRulesRun's finish of a rule outside the pipeline
    AutoSyncGroupsToCustomPlaylist::fromArguments($pushed['context']['rule'])->completeFromRust($pushed['options']['active_group_ids'] ?? []);

    return;
}

$playlist = Playlist::findOrFail((int) $argv[2]);
$id = $playlist->id;
$groups = fn (string $type): array => DB::table('groups')->where('playlist_id', $id)->where('type', $type)->whereNull('deleted_at')->orderBy('id')->pluck('id')->all();

if ($mode === 'setup') {
    $other = Playlist::findOrFail((int) $argv[3]);
    $user = $playlist->user_id;
    $live = $groups('live');
    $vod = $groups('vod');
    $categories = DB::table('categories')->where('playlist_id', $id)->orderBy('id')->pluck('id')->all();
    $custom = fn (string $name): CustomPlaylist => CustomPlaylist::withoutEvents(fn () => CustomPlaylist::create(['name' => $name, 'user_id' => $user, 'uuid' => Str::uuid()->toString()]));
    $channels = $custom('Parity Custom Channels');
    $series = $custom('Parity Custom Series');

    // Series of the synced categories, so the series rule has something to sync
    DB::table('series')->where('playlist_id', $id)->whereIn('category_id', array_slice($categories, 0, 2))->update(['enabled' => true]);

    $playlist->forceFill(['auto_sync_to_custom_config' => [
        ['enabled' => true, 'custom_playlist_id' => $channels->id, 'type' => 'live_groups', 'groups' => array_slice($live, 0, 3), 'sync_mode' => 'full_sync', 'mode' => 'original'],
        ['enabled' => true, 'custom_playlist_id' => $channels->id, 'type' => 'live_groups', 'groups' => [$live[3]], 'sync_mode' => 'add_only', 'mode' => 'select', 'category' => 'Sibling'],
        ['enabled' => true, 'custom_playlist_id' => $channels->id, 'type' => 'vod_groups', 'groups' => array_slice($vod, 0, 2), 'sync_mode' => 'full_sync', 'mode' => 'create', 'new_category' => 'My Movies'],
        ['enabled' => true, 'custom_playlist_id' => $series->id, 'type' => 'series_categories', 'groups' => array_slice($categories, 0, 2), 'sync_mode' => 'full_sync', 'mode' => 'original'],
        ['enabled' => true, 'custom_playlist_id' => $channels->id, 'type' => 'live_groups', 'groups' => [$live[5]], 'sync_mode' => 'add_only', 'mode' => 'original', 'group_filter' => 'new_only'],
        ['enabled' => true, 'custom_playlist_id' => $channels->id, 'type' => 'live_groups', 'groups' => [$live[7]], 'sync_mode' => 'full_sync', 'mode' => 'original',
            'channels' => DB::table('channels')->where('group_id', $live[7])->orderBy('id')->limit(2)->pluck('id')->all(), 'channel_name_patterns' => ['Channel \\d*[13]$', '(unclosed']],
    ]])->saveQuietly();

    // By hand: a groupless custom channel, and channels of an unrelated group and the filtered one
    $groupless = DB::table('channels')->insertGetId([
        'title' => 'Parity Custom', 'name' => 'Parity Custom', 'url' => 'http://parity.test/custom.ts', 'is_custom' => true, 'enabled' => true,
        'is_vod' => false, 'user_id' => $user, 'playlist_id' => null, 'group_id' => null, 'created_at' => now(), 'updated_at' => now(),
    ]);
    $byHand = [
        $groupless,
        ...DB::table('channels')->where('group_id', $live[9])->orderBy('id')->limit(3)->pluck('id')->all(),
        // One of the filtered rule's group, which no filter keeps once it narrows
        DB::table('channels')->where('group_id', $live[7])->orderByDesc('id')->value('id'),
    ];
    foreach ($byHand as $channelId) {
        DB::table('channel_custom_playlist')->insert(['custom_playlist_id' => $channels->id, 'channel_id' => $channelId]);
    }

    // The other source playlist: a group named like the main rule's first group, its channels
    // already in the custom playlist under that group's tag
    $firstName = DB::table('groups')->where('id', $live[0])->value('name');
    $otherGroup = DB::table('groups')->insertGetId(['name' => $firstName, 'name_internal' => $firstName, 'user_id' => $user, 'playlist_id' => $other->id, 'type' => 'live', 'import_batch_no' => 'parity', 'created_at' => now(), 'updated_at' => now()]);
    $tag = Tag::findOrCreate($firstName, $channels->uuid);
    $channels->attachTag($tag);
    foreach ([1, 2] as $number) {
        $channelId = DB::table('channels')->insertGetId([
            'title' => "Other {$number}", 'name' => "Other {$number}", 'url' => "http://parity.test/other{$number}.ts", 'enabled' => true, 'is_vod' => false,
            'user_id' => $user, 'playlist_id' => $other->id, 'group_id' => $otherGroup, 'group' => $firstName, 'created_at' => now(), 'updated_at' => now(),
        ]);
        DB::table('channel_custom_playlist')->insert(['custom_playlist_id' => $channels->id, 'channel_id' => $channelId]);
        DB::table('taggables')->insert(['tag_id' => $tag->id, 'taggable_type' => 'App\\Models\\Channel', 'taggable_id' => $channelId]);
    }

    return;
}

[$index, $syncMode, $prep] = $cases[$argv[3]];
$live = DB::table('groups')->where('playlist_id', $id)->where('type', 'live')->orderBy('id')->pluck('id')->all();

// What happened between the syncs
match ($prep) {
    'moved-and-deleted' => (function () use ($live): void {
        DB::table('channels')->whereIn('id', DB::table('channels')->where('group_id', $live[0])->orderBy('id')->limit(5)->pluck('id'))->update(['group_id' => $live[6]]);
        DB::table('channels')->whereIn('id', DB::table('channels')->where('group_id', $live[1])->orderBy('id')->limit(3)->pluck('id'))->delete();
    })(),
    'soft-delete' => DB::table('groups')->where('id', $live[2])->update(['deleted_at' => now()]),
    'zero-name' => DB::table('groups')->where('id', $live[1])->update(['name' => '0']),
    'series-gone' => (function () use ($playlist): void {
        $categories = DB::table('categories')->where('playlist_id', $playlist->id)->orderBy('id')->limit(3)->pluck('id')->all();
        $seriesIds = DB::table('series')->where('category_id', $categories[0])->orderBy('id')->limit(3)->pluck('id')->all();
        DB::table('series')->where('id', $seriesIds[0])->delete();
        DB::table('series')->where('id', $seriesIds[1])->update(['category_id' => $categories[2]]);
    })(),
    'narrow-filter' => (function () use ($playlist): void {
        $config = $playlist->auto_sync_to_custom_config;
        $config[5]['channels'] = array_slice($config[5]['channels'], 0, 1);
        $config[5]['channel_name_patterns'] = ['Channel \\d*1$'];
        $playlist->forceFill(['auto_sync_to_custom_config' => $config])->saveQuietly();
    })(),
    default => null,
};

// The job the sync queues for the rule (as SyncListener builds it)
$rule = $playlist->fresh()->auto_sync_to_custom_config[$index];
$job = new AutoSyncGroupsToCustomPlaylist(
    userId: $playlist->user_id,
    playlistId: $id,
    groupIds: array_map('intval', $rule['groups']),
    customPlaylistId: (int) $rule['custom_playlist_id'],
    data: ['mode' => $rule['mode'], 'category' => $rule['category'] ?? null, 'new_category' => $rule['new_category'] ?? null],
    type: $rule['type'] === 'series_categories' ? 'series' : 'channel',
    syncMode: $syncMode,
    channelIds: array_map('intval', $rule['channels'] ?? []),
    channelNamePatterns: $rule['channel_name_patterns'] ?? [],
);

if ($mode === 'php') {
    $job->handle();
} elseif ($mode === 'options') {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $worker->shouldReceive('push')->once()->andReturnUsing(function (string $name, array $data) use ($argv): string {
        file_put_contents($argv[4], json_encode($data, JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));
        file_put_contents($argv[4].'.options', json_encode($data['options'], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));

        return 'parity';
    });
    app()->instance(RustWorker::class, $worker);
    $job->setJob(Mockery::mock(Job::class));
    $job->handle();
}
