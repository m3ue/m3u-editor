<?php

/**
 * The custom-playlist suite: the worker's custom playlist add/detach jobs (in place of
 * AddItemsToCustomPlaylist, AddGroupsToCustomPlaylist and DetachItemsFromCustomPlaylist), the
 * processing rules and the duplicate (DuplicateCustomPlaylist), against one custom playlist,
 * one after another. PHP's side is the goldens recorded before those jobs moved to the worker.
 *
 * Usage: DB_DATABASE=<copy> php custom_playlist.php setup <playlist_id>
 *        DB_DATABASE=<copy> php custom_playlist.php cases
 *        DB_DATABASE=<copy> php custom_playlist.php options <playlist_id> <case> <out.json>
 *
 * An add or detach case's options are the job's `{operation, request}` for the worker's
 * `custom-playlist:edit`, and the duplicate's the options of `custom-playlist:duplicate`; the
 * processing case's are what its editor job pushes.
 */

use App\Jobs\RunCustomPlaylistProcessing;
use App\Models\CustomPlaylist;
use App\Models\Playlist;
use App\Services\RustWorker;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;

require __DIR__.'/bootstrap.php';

Bus::fake();
$mode = $argv[1];

if ($mode === 'setup') {
    $playlist = Playlist::findOrFail((int) $argv[2]);
    CustomPlaylist::withoutEvents(fn () => CustomPlaylist::create([
        'name' => 'Parity Custom',
        'uuid' => '00000000-0000-4000-8000-000000000200',
        'user_id' => $playlist->user_id,
    ]));

    return;
}

$cases = function (Playlist $playlist): array {
    $custom = CustomPlaylist::where('name', 'Parity Custom')->firstOrFail();
    $live = fn (int $offset, int $limit): array => DB::table('channels')->where('playlist_id', $playlist->id)->where('is_vod', false)->orderBy('id')->offset($offset)->limit($limit)->pluck('id')->all();
    $user = $playlist->user_id;

    // What the editor queues for the worker's add/detach jobs
    $edit = fn (string $operation, array $ids, array $data = [], string $type = 'channel'): array => [
        'operation' => $operation,
        'request' => ['user_id' => $user, 'custom_playlist_id' => $custom->id, 'ids' => $ids, 'data' => $data, 'type' => $type],
    ];

    return [
        // 2,500 channels under one new tag (three chunks)
        'add-shared-tag' => fn () => $edit('add-items', $live(0, 2500), ['mode' => 'create', 'new_category' => 'Parity Favorites']),
        // Channels tagged with their own groups (some already added, moved to their group's tag)
        'add-original' => fn () => $edit('add-items', $live(2000, 800), ['mode' => 'original']),
        // Whole series categories, tagged with their names
        'add-categories' => fn () => $edit('add-groups', DB::table('categories')->where('playlist_id', $playlist->id)->orderBy('id')->limit(4)->pluck('id')->all(), ['mode' => 'original'], 'series'),
        // Untagged series added by selection
        'add-series-untagged' => fn () => $edit('add-items', DB::table('series')->where('playlist_id', $playlist->id)->orderBy('id')->offset(200)->limit(30)->pluck('id')->all(), ['mode' => 'select'], 'series'),
        // Its processing rules: one tag's channels sorted by title (descending), every live
        // channel sorted by number, then renumbered from 100
        'processing' => function () use ($custom): RunCustomPlaylistProcessing {
            $custom->updateQuietly(['processing_config' => [
                ['enabled' => true, 'action' => 'sort_alpha', 'type' => 'all', 'groups' => ['Parity Favorites'], 'column' => 'title', 'sort' => 'DESC'],
                ['enabled' => true, 'action' => 'sort_alpha', 'type' => 'live', 'groups' => ['all'], 'column' => 'channel', 'sort' => 'ASC'],
                ['enabled' => false, 'action' => 'recount', 'type' => 'all', 'start' => 1],
                ['enabled' => true, 'action' => 'recount', 'type' => 'live', 'groups' => ['all'], 'start' => 100],
            ]]);

            return new RunCustomPlaylistProcessing($custom->fresh());
        },
        // The custom playlist duplicated (its links and tags copied to the copy's tags)
        'duplicate' => fn () => ['custom_playlist_id' => $custom->id, 'name' => null],
        // Channels and series detached again
        'detach-channels' => fn () => $edit('detach-items', $live(1500, 1200)),
        'detach-series' => fn () => $edit('detach-items', DB::table('series')->where('playlist_id', $playlist->id)->orderBy('id')->limit(20)->pluck('id')->all(), [], 'series'),
    ];
};

if ($mode === 'cases') {
    echo implode(' ', ['add-shared-tag', 'add-original', 'add-categories', 'add-series-untagged', 'processing', 'duplicate', 'detach-channels', 'detach-series']), "\n";

    return;
}

$playlist = Playlist::findOrFail((int) $argv[2]);
$job = $cases($playlist)[$argv[3]]();

if ($mode === 'options') {
    if (is_array($job)) {
        file_put_contents($argv[4], json_encode($job, JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));

        return;
    }
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $worker->shouldReceive('push')->once()->andReturnUsing(function (string $name, array $data) use ($argv): string {
        file_put_contents($argv[4], json_encode($data['options'], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));

        return 'parity';
    });
    app()->instance(RustWorker::class, $worker);
    $job->setJob(Mockery::mock(Job::class));
    $job->handle();
}
