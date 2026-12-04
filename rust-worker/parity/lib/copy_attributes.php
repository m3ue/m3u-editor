<?php

/**
 * The copy-attributes suite: CopyAttributesToPlaylist from the imported playlist onto a
 * changed duplicate of it, in PHP or as the options the editor hands the Rust worker.
 *
 * The setup runs on the worker's duplicate of the playlist (its options from duplicate-options).
 *
 * Usage: DB_DATABASE=<copy> php copy_attributes.php duplicate-options <playlist_id> <out.json>
 *        DB_DATABASE=<copy> php copy_attributes.php setup <playlist_id>   (prints the target id)
 *        DB_DATABASE=<copy> php copy_attributes.php php <playlist_id> <case>
 *        DB_DATABASE=<copy> php copy_attributes.php options <playlist_id> <case> <out.json>
 *        DB_DATABASE=<copy> php copy_attributes.php callback <out.json> <worker_output>
 *
 * Cases: overwrite (selected attributes onto matching channels by stream id), create (every
 * attribute by name and channel number, creating the missing channels, keeping set values),
 * migration (the planner's pairs, EPG kept, target-only channels disabled, a custom playlist
 * repointed, colliding rows dropped), resolved (reviewed pairs as the migration page sends them:
 * confirmed and unconfirmed EPG proposals over existing mappings, a dangling one, pairs left
 * out), repeat (the planner's pairs, custom playlists left alone, run twice).
 */

use App\Jobs\CopyAttributesToPlaylist;
use App\Jobs\DuplicatePlaylist;
use App\Jobs\RustWorker\PlaylistAttributesCopied;
use App\Models\CustomPlaylist;
use App\Models\Playlist;
use App\Services\ProviderMigrationPlanner;
use App\Services\RustWorker;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;
use Spatie\Tags\Tag;

require __DIR__.'/bootstrap.php';

Bus::fake();
$mode = $argv[1];
$target = fn (): int => (int) DB::table('playlists')->where('name', 'Parity Target')->value('id');

if ($mode === 'duplicate-options') {
    // The target starts as the worker's duplicate of the source (DuplicatePlaylist moved there)
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('push')->once()->andReturnUsing(function (string $name, array $data) use ($argv): string {
        file_put_contents($argv[3], json_encode($data['options'], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));

        return 'parity';
    });
    app()->instance(RustWorker::class, $worker);
    $duplicate = new DuplicatePlaylist(Playlist::findOrFail((int) $argv[2]), 'Parity Target');
    $duplicate->setJob(Mockery::mock(Job::class));
    $duplicate->handle();

    return;
}

if ($mode === 'setup') {
    $source = Playlist::findOrFail((int) $argv[2]);
    $id = $target();

    // The source: channel numbers (some sub-channels), custom names, EPG mappings
    DB::statement("update channels set channel = id % 500, channel_minor = case when id % 6 = 0 then id % 3 + 1 end, name_custom = case when id % 8 = 0 then 'Custom '||id end, title_custom = case when id % 10 = 0 then upper(title) end where playlist_id = {$source->id}");
    $epg = DB::table('epgs')->insertGetId(['name' => 'Parity EPG', 'user_id' => $source->user_id, 'uuid' => '00000000-0000-4000-8000-000000000300']);
    $epgChannel = DB::table('epg_channels')->insertGetId(['epg_id' => $epg, 'user_id' => $source->user_id, 'name' => 'Parity', 'channel_id' => 'parity.us', 'source_id' => md5('parity-copy')]);
    DB::statement("update channels set epg_channel_id = {$epgChannel} where playlist_id = {$source->id} and id % 4 = 0");

    // The target: channels the provider dropped, renamed groups, its own values
    DB::statement("delete from channels where playlist_id = {$id} and id % 9 = 0");
    // Its own provider ids, so channels created from the source don't collide with them
    DB::statement("update channels set source_id = 't'||source_id where playlist_id = {$id}");
    DB::statement("update groups set name = name||' (old)' where playlist_id = {$id} and id % 5 = 0");
    DB::statement("update channels set title_custom = 'Mine '||id, enabled = id % 2 = 0, channel = id % 300, logo = case when id % 7 = 0 then 'https://img.parity.test/mine.png' end, stream_id = case when id % 11 = 0 then '  '||upper(stream_id)||' ' else stream_id end where playlist_id = {$id}");

    // A custom playlist curating source channels, some with its group tag
    $custom = CustomPlaylist::withoutEvents(fn () => CustomPlaylist::create(['name' => 'Parity Custom', 'uuid' => '00000000-0000-4000-8000-000000000301', 'user_id' => $source->user_id]));
    $tag = Tag::findOrCreate('Parity Favorites', $custom->uuid);
    $custom->attachTag($tag);
    $channels = DB::table('channels')->where('playlist_id', $source->id)->where('is_vod', false)->orderBy('id')->limit(200)->pluck('id');
    foreach ($channels as $index => $channelId) {
        DB::table('channel_custom_playlist')->insert(['channel_id' => $channelId, 'custom_playlist_id' => $custom->id, 'sort' => $index]);
        if ($index % 2 === 0) {
            DB::table('taggables')->insert(['tag_id' => $tag->id, 'taggable_type' => 'App\Models\Channel', 'taggable_id' => $channelId]);
        }
    }

    // Target channels the source's matches already map to another EPG channel, and target
    // channels already in the custom playlist (the migration drops the source's row there)
    $other = DB::table('epg_channels')->insertGetId(['epg_id' => $epg, 'user_id' => $source->user_id, 'name' => 'Parity Other', 'channel_id' => 'other.us', 'source_id' => md5('parity-copy-other')]);
    DB::statement("update channels set epg_channel_id = {$other} where playlist_id = {$id} and id % 8 = 0");
    $collisions = DB::table('channels as target')
        ->join('channels as source', DB::raw("'t'||source.source_id"), '=', 'target.source_id')
        ->where('target.playlist_id', $id)->where('source.playlist_id', $source->id)
        ->whereIn('source.id', $channels->filter(fn ($channelId, $index): bool => $index % 5 === 0))
        ->orderBy('target.id')->pluck('target.id');
    foreach ($collisions as $index => $channelId) {
        DB::table('channel_custom_playlist')->insert(['channel_id' => $channelId, 'custom_playlist_id' => $custom->id, 'channel_number' => 900 + $index, 'sort' => 900 + $index]);
    }

    echo $id, "\n";

    return;
}

/**
 * The planner's pairs as the migration page resolves them, reviewed: some with the source's
 * EPG channel proposed (confirmed or not), one dangling, some left out.
 *
 * @return list<array{source_id: int, target_id: int, epg_channel_id: int|null, epg_confirmed: bool}>
 */
$resolved = function (Playlist $source) use ($target): array {
    $plan = app(ProviderMigrationPlanner::class)->plan($source, $target(), ['preserve_epg' => true]);
    $proposed = (int) DB::table('epg_channels')->where('name', 'Parity')->value('id');
    // Picked by source id (the planner's order follows the rows' physical order)
    $pairs = [];
    foreach ($plan['matched'] as $row) {
        $id = (int) $row['source']['id'];
        if ($id % 13 === 0) {
            continue;
        }
        $pairs[] = [
            'source_id' => $id,
            'target_id' => (int) $row['target']['id'],
            'epg_channel_id' => match (true) {
                $id % 17 === 0 => 999999999,
                $id % 3 === 0 => $proposed,
                default => $row['epg']['proposed_epg_channel_id'] ?? null,
            },
            'epg_confirmed' => $id % 2 === 0,
        ];
    }
    usort($pairs, fn (array $a, array $b): int => $a['source_id'] <=> $b['source_id']);

    return $pairs;
};

$job = function (Playlist $source, string $case) use ($target, $resolved): CopyAttributesToPlaylist {
    return match ($case) {
        'overwrite' => new CopyAttributesToPlaylist($source, $target(), ['title', 'name', 'logo_internal', 'enabled', 'group', 'channel', 'sort'], ['stream_id'], overwrite: true),
        'create' => new CopyAttributesToPlaylist($source, $target(), [], ['name', 'channel'], createIfMissing: true, allAttributes: true),
        'migration' => new CopyAttributesToPlaylist($source, $target(), [], ['stream_id'], allAttributes: true, overwrite: true, migrationMode: true, preserveEpg: true, disableTargetOnly: true),
        'resolved' => new CopyAttributesToPlaylist($source, $target(), ['enabled', 'group', 'channel'], [], overwrite: true, migrationMode: true, preserveEpg: true, resolvedMap: $resolved($source)),
        'repeat' => new CopyAttributesToPlaylist($source, $target(), ['enabled', 'name'], [], overwrite: false, migrationMode: true, preserveEpg: true, migrateCustomPlaylists: false),
    };
};

/**
 * Keep a run's results and migration report where the snapshot reads them (a cache row: the
 * report only reaches the notification, which the faked bus never sends).
 *
 * @param  array<string, int>|null  $report
 */
$keepReport = function (int $results, ?array $report): void {
    // Sorted: the worker's report keys come in no particular order
    if ($report) {
        ksort($report);
    }
    DB::table('cache')->insert([
        'key' => 'parity-copy-report-'.(DB::table('cache')->where('key', 'like', 'parity-copy-report-%')->count() + 1),
        'value' => json_encode(['results' => $results, 'report' => $report ?: null]),
        'expiration' => 0,
    ]);
};

if ($mode === 'php') {
    // The repeat case runs twice, planning again before the second run
    foreach (range(1, $argv[3] === 'repeat' ? 2 : 1) as $run) {
        $copy = $job(Playlist::findOrFail((int) $argv[2]), $argv[3]);
        $results = $copy->handle();
        $keepReport($results, $copy->report);
        echo "  PHP results={$results}\n";
    }
} elseif ($mode === 'options') {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $worker->shouldReceive('push')->once()->andReturnUsing(function (string $name, array $data) use ($argv): string {
        file_put_contents($argv[4], json_encode($data, JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));
        file_put_contents($argv[4].'.options', json_encode($data['options'], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));

        return 'parity';
    });
    app()->instance(RustWorker::class, $worker);
    $copy = $job(Playlist::findOrFail((int) $argv[2]), $argv[3]);
    $copy->setJob(Mockery::mock(Job::class));
    $copy->handle();
} elseif ($mode === 'callback') {
    $data = json_decode(file_get_contents($argv[2]), true);
    $output = file_get_contents($argv[3]);
    $at = strrpos($output, '{"results"');
    $queueJob = Mockery::mock(Job::class);
    $queueJob->shouldReceive('delete');
    if ($at === false) {
        // The worker's run failed (its console printed the error)
        (new PlaylistAttributesCopied)->failed($queueJob, ['result' => ['message' => trim($output)], 'context' => $data['context']]);
        echo "  Rust failed\n";

        return;
    }
    $result = json_decode(substr($output, $at), true);
    (new PlaylistAttributesCopied)->handle($queueJob, ['result' => $result, 'context' => $data['context']]);
    $keepReport((int) $result['results'], $result['report'] ?? null);
    echo "  Rust results={$result['results']}\n";
}
