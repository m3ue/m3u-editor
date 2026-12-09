<?php

/**
 * The cached-content suite: DownloadCachedContentFile over rows whose sources are the parity
 * provider's cache files (see the api-tester's app/cache_source.py), each side downloading
 * into its own cache directory (PARITY_CACHE_DIR/<database>), in PHP or as the options the
 * editor hands the Rust worker.
 *
 * Usage: DB_DATABASE=<copy> php cached_content.php setup <playlist_id> <provider>
 *        DB_DATABASE=<copy> php cached_content.php php <cache_dir>
 *        DB_DATABASE=<copy> php cached_content.php rows
 *        DB_DATABASE=<copy> php cached_content.php options <cache_dir> <out_dir> <row_id>
 *        DB_DATABASE=<copy> php cached_content.php callback <out_dir> <row_id>
 *
 * The rows: movies and an episode downloaded whole, without a Content-Length, through three
 * redirects (absolute and relative), past the redirect limit, redirected to a link-local
 * address and to a file:// URL; an HLS manifest, an empty body, a 404, a 503 every time, a
 * source that answers only the playlist's User-Agent, a URL override, a URL without an
 * extension (the item's container extension is used), and a private source URL.
 *
 * The php mode runs the job's PHP transfer from git (PARITY_PHP_REV), since the editor's job
 * now hands it to the worker.
 *
 * The private network guard refuses the provider's 127.0.0.1, so both sides treat that one
 * address as public: PHP through a copy of PrivateNetworkGuard loaded in its place, the worker
 * through its options' guard_exempt_ips.
 */

use App\Enums\CachedContentFileStatus;
use App\Jobs\DownloadCachedContentFile;
use App\Jobs\ParityPhpDownloadCachedContentFile;
use App\Jobs\RustWorker\CachedContentDownloaded;
use App\Models\CachedContentFile;
use App\Models\Channel;
use App\Models\Episode;
use App\Models\Playlist;
use App\Services\RustWorker;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;

// PrivateNetworkGuard with the provider's address treated as public, loaded before the app
// could autoload the real one
$guard = file_get_contents(dirname(__DIR__, 3).'/app/Support/PrivateNetworkGuard.php');
$guard = str_replace(
    "public static function ipIsPrivate(string \$ip): bool\n    {",
    "public static function ipIsPrivate(string \$ip): bool\n    {\n        if (\$ip === '127.0.0.1') {\n            return false;\n        }",
    $guard,
);
eval(substr($guard, strlen('<?php')));

require __DIR__.'/bootstrap.php';

Bus::fake();
$mode = $argv[1];

if ($mode === 'setup') {
    $playlist = Playlist::findOrFail((int) $argv[2]);
    $source = rtrim($argv[3], '/').'/parity/cache';
    $playlist->forceFill(['user_agent' => 'Parity Agent/1.0', 'available_streams' => 0])->saveQuietly();
    // Caching on (written directly: GeneralSettings can't save on a parity copy)
    DB::table('settings')->where('group', 'general')->where('name', 'enable_cache')->update(['payload' => 'true']);

    $movies = Channel::query()->where('playlist_id', $playlist->id)->where('is_vod', true)->orderBy('id')->limit(14)->get();
    // The imported playlist has no episodes: one for its first series
    $series = DB::table('series')->where('playlist_id', $playlist->id)->orderBy('id')->first();
    $season = DB::table('seasons')->insertGetId(['name' => 'Season 1', 'season_number' => 1, 'import_batch_no' => 'parity', 'user_id' => $playlist->user_id, 'playlist_id' => $playlist->id, 'series_id' => $series->id]);
    $episode = Episode::withoutEvents(fn () => Episode::query()->create([
        'title' => 'Parity Episode', 'season' => 1, 'episode_num' => 1, 'import_batch_no' => 'parity', 'container_extension' => 'mkv',
        'user_id' => $playlist->user_id, 'playlist_id' => $playlist->id, 'series_id' => $series->id, 'season_id' => $season,
    ]));
    $rows = [
        [$movies[0], "{$source}/file/movie.mp4", null, null],
        [$episode, "{$source}/file/episode.mkv", null, null],
        [$movies[1], "{$source}/chunked/movie.mp4", null, null],
        [$movies[2], "{$source}/redirect-3/clip.ts", null, null],
        [$movies[3], "{$source}/redirect-6/clip.ts", null, null],
        [$movies[4], "{$source}/private/clip.ts", null, null],
        [$movies[5], "{$source}/scheme/clip.ts", null, null],
        [$movies[6], "{$source}/hls/clip.ts", null, null],
        [$movies[7], "{$source}/empty/clip.ts", null, null],
        [$movies[8], "{$source}/missing/clip.ts", null, null],
        [$movies[9], "{$source}/unavailable/clip.ts", null, null],
        [$movies[10], "{$source}/agent/clip.ts", null, null],
        [$movies[11], "{$source}/missing/clip.ts", "{$source}/file/clip.ts", null],
        [$movies[12], "{$source}/file/noext", null, 'mkv'],
        [$movies[13], 'http://10.0.0.1/movie.mp4', null, null],
    ];
    foreach ($rows as $index => [$item, $url, $custom, $container]) {
        $values = ['url' => $url, 'container_extension' => $container];
        if ($item instanceof Channel) {
            $values['url_custom'] = $custom;
        }
        $item->forceFill($values)->saveQuietly();
        CachedContentFile::withoutEvents(fn () => CachedContentFile::create([
            ...CachedContentFile::buildAttributes($item),
            'uuid' => sprintf('00000000-0000-4000-8000-%012d', 500 + $index),
            'user_id' => $playlist->user_id,
            'playlist_id' => $playlist->id,
            'status' => CachedContentFileStatus::Pending,
        ]));
    }
    echo count($rows), " rows\n";

    return;
}

$rows = fn () => CachedContentFile::query()->orderBy('id')->pluck('id');
config(['filesystems.disks.cache.root' => $argv[2] ?? null]);

if ($mode === 'php') {
    // The PHP transfer, as the job had it before it moved to the worker (PARITY_PHP_REV, a
    // commit from before the cut; HEAD while it's uncommitted), under its own class name
    $rev = getenv('PARITY_PHP_REV') ?: 'HEAD';
    $source = shell_exec('git -C '.escapeshellarg(dirname(__DIR__, 3)).' show '.escapeshellarg("{$rev}:app/Jobs/DownloadCachedContentFile.php"));
    if (! is_string($source) || ! str_contains($source, 'function streamResponseToDisk')) {
        fwrite(STDERR, "No PHP download at {$rev}: set PARITY_PHP_REV to a commit from before the cut\n");
        exit(1);
    }
    eval(substr(str_replace('class DownloadCachedContentFile ', 'class ParityPhpDownloadCachedContentFile ', $source), strlen('<?php')));
    foreach ($rows() as $id) {
        try {
            (new ParityPhpDownloadCachedContentFile($id))->handle();
        } catch (Throwable) {
            // The queue would retry; the row is already Failed
        }
    }
    echo '  PHP ', CachedContentFile::query()->where('status', 'completed')->count(), " completed\n";
} elseif ($mode === 'rows') {
    echo $rows()->implode(' '), "\n";
} elseif ($mode === 'options') {
    // One row's hand-off, as the worker's options (with the provider's address exempt). One row
    // per run: the playlist's download lock stays held until the row's callback
    [$outDir, $id] = [$argv[3], (int) $argv[4]];
    @unlink("{$outDir}/cache-{$id}.options");
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $worker->shouldReceive('push')->andReturnUsing(function (string $job, array $data) use ($outDir, $id): string {
        file_put_contents("{$outDir}/cache-{$id}.json", json_encode($data, JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));
        file_put_contents("{$outDir}/cache-{$id}.options", json_encode([...$data['options'], 'guard_exempt_ips' => ['127.0.0.1']], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));

        return 'parity';
    });
    app()->instance(RustWorker::class, $worker);
    $job = new DownloadCachedContentFile($id);
    $job->setJob(Mockery::mock(Job::class));
    $job->handle();
} elseif ($mode === 'callback') {
    // A retryable failure queues the next attempt through the worker: stubbed so it isn't
    // pushed onto the parity Redis queue
    app(RustWorker::class)->shouldReceive('requestEditorJob')->andReturn('parity');
    $data = json_decode(file_get_contents("{$argv[2]}/cache-{$argv[3]}.json"), true);
    $output = file_get_contents("{$argv[2]}/cache-{$argv[3]}.out");
    $result = json_decode(substr($output, strrpos($output, '{"')), true);
    $queueJob = Mockery::mock(Job::class);
    $queueJob->shouldReceive('delete');
    (new CachedContentDownloaded)->handle($queueJob, ['result' => $result, 'context' => $data['context']]);
    echo "  Rust row {$argv[3]}: {$result['status']}\n";
}
