<?php

/**
 * The custom-playlist suite: the add/detach jobs (AddItemsToCustomPlaylist,
 * AddGroupsToCustomPlaylist, DetachItemsFromCustomPlaylist) against one custom playlist, one
 * after another, in PHP (their chunk batch run in order) or as the chunks the editor hands
 * the Rust worker.
 *
 * Usage: DB_DATABASE=<copy> php custom_playlist.php setup <playlist_id>
 *        DB_DATABASE=<copy> php custom_playlist.php cases
 *        DB_DATABASE=<copy> php custom_playlist.php php <playlist_id> <case>
 *        DB_DATABASE=<copy> php custom_playlist.php options <playlist_id> <case> <out.json>
 */

use App\Jobs\AddGroupsToCustomPlaylist;
use App\Jobs\AddItemsToCustomPlaylist;
use App\Jobs\DetachItemsFromCustomPlaylist;
use App\Jobs\DuplicateCustomPlaylist;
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

    return [
        // 2,500 channels under one new tag (three chunks)
        'add-shared-tag' => fn () => new AddItemsToCustomPlaylist($user, $live(0, 2500), $custom->id, ['mode' => 'create', 'new_category' => 'Parity Favorites']),
        // Channels tagged with their own groups (some already added, moved to their group's tag)
        'add-original' => fn () => new AddItemsToCustomPlaylist($user, $live(2000, 800), $custom->id, ['mode' => 'original']),
        // Whole series categories, tagged with their names
        'add-categories' => fn () => new AddGroupsToCustomPlaylist($user, DB::table('categories')->where('playlist_id', $playlist->id)->orderBy('id')->limit(4)->pluck('id')->all(), $custom->id, ['mode' => 'original'], 'series'),
        // Untagged series added by selection
        'add-series-untagged' => fn () => new AddItemsToCustomPlaylist($user, DB::table('series')->where('playlist_id', $playlist->id)->orderBy('id')->offset(200)->limit(30)->pluck('id')->all(), $custom->id, ['mode' => 'select'], 'series'),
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
        'duplicate' => fn () => new DuplicateCustomPlaylist($custom->fresh()),
        // Channels and series detached again
        'detach-channels' => fn () => new DetachItemsFromCustomPlaylist($user, $live(1500, 1200), $custom->id),
        'detach-series' => fn () => new DetachItemsFromCustomPlaylist($user, DB::table('series')->where('playlist_id', $playlist->id)->orderBy('id')->limit(20)->pluck('id')->all(), $custom->id, 'series'),
    ];
};

if ($mode === 'cases') {
    echo implode(' ', ['add-shared-tag', 'add-original', 'add-categories', 'add-series-untagged', 'processing', 'duplicate', 'detach-channels', 'detach-series']), "\n";

    return;
}

$playlist = Playlist::findOrFail((int) $argv[2]);
$job = $cases($playlist)[$argv[3]]();

if ($mode === 'php') {
    $job->handle();
    // The batch, its chunks run in order
    foreach (Bus::dispatchedBatches()[0]?->jobs ?? [] as $chunk) {
        $chunk->handle();
    }
} elseif ($mode === 'options') {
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
