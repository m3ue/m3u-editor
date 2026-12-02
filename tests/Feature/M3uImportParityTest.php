<?php

/**
 * Golden-file test shared with the Rust worker (rust-worker/tests/m3u_import_parity.rs), so the
 * PHP and Rust M3U imports can't drift apart. Both read tests/Fixtures/m3u-import-parity/
 * playlist.m3u with the settings below and must produce exactly expected.json. PHP is the
 * reference: after an intentional change to the PHP import or the m3u-parser library,
 * regenerate with `PARITY_REGENERATE=1 php artisan test --filter=M3uImportParity` and update
 * the Rust worker until its parity test passes too.
 */

use App\Jobs\ProcessM3uImport;
use App\Jobs\ProcessM3uImportChunk;
use App\Jobs\ProcessM3uImportComplete;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\User;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;
use M3uParser\M3uParser;

beforeEach(function () {
    $this->tempJobsDb = sys_get_temp_dir().'/jobs_parity_'.uniqid('', true).'.sqlite';
    touch($this->tempJobsDb);
    config(['database.connections.jobs.database' => $this->tempJobsDb]);
    DB::purge('jobs');
    (require database_path('migrations/2025_02_13_215803_create_jobs_table.php'))->up();

    config(['services.rust_worker.enabled' => false]);
    Bus::fake();
});

afterEach(function () {
    DB::purge('jobs');
    config(['database.connections.jobs.database' => database_path('jobs.sqlite')]);
    @unlink($this->tempJobsDb);
});

it('imports the parity fixture exactly as the golden file describes', function () {
    $fixtures = base_path('tests/Fixtures/m3u-import-parity');
    $expectedPath = "{$fixtures}/expected.json";
    $settings = [
        'ignored_file_types' => ['.mkv'],
        'enabled_groups' => ['News'],
        'url_rules' => [['find' => 'http://old.test', 'replace_with' => 'https://new.test', 'use_regex' => false]],
        'auto_sort' => true,
    ];

    $user = User::factory()->create(['id' => 3]);
    $playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($user)->create([
        'id' => 9,
        'url' => "{$fixtures}/playlist.m3u",
        'uploads' => null,
        'xtream' => false,
        'auto_sort' => $settings['auto_sort'],
        'auto_sort_groups' => false,
        'enable_channels' => false,
        'import_prefs' => ['ignored_file_types' => $settings['ignored_file_types']],
        'url_find_replace_rules' => array_map(fn (array $rule): array => [...$rule, 'enabled' => true], $settings['url_rules']),
    ]));
    foreach ($settings['enabled_groups'] as $name) {
        Group::create(['name' => $name, 'name_internal' => $name, 'playlist_id' => $playlist->id, 'user_id' => $user->id, 'type' => 'live', 'enabled' => true]);
    }

    (new ProcessM3uImport($playlist->fresh(), force: true))->handle();

    $first = Bus::dispatched(ProcessM3uImportComplete::class)->first() === null
        ? Bus::dispatched(ProcessM3uImportChunk::class)->first()
        : null;
    foreach ($first ? [$first, ...array_map('unserialize', $first->chained)] : [] as $job) {
        if (! $job instanceof ProcessM3uImportComplete) {
            $job->handle();
        }
    }

    $parser = new M3uParser;
    $parser->addDefaultTags();
    foreach ($parser->parseFile("{$fixtures}/playlist.m3u", max_length: 65536) as $entry) {
        // drain the generator for its parse errors
    }

    $actual = [
        'settings' => $settings,
        'parse_errors' => $parser->getParseErrors(),
        'channels' => DB::table('channels')->where('playlist_id', $playlist->id)->orderBy('id')->get()
            ->map(fn (object $channel): array => [
                'title' => $channel->title,
                'name' => $channel->name,
                'url' => $channel->url,
                'group' => $channel->group,
                'group_internal' => $channel->group_internal,
                'stream_id' => $channel->stream_id,
                'station_id' => $channel->station_id,
                'logo_internal' => $channel->logo_internal,
                'channel' => $channel->channel === null ? null : (int) $channel->channel,
                'channel_minor' => $channel->channel_minor === null ? null : (int) $channel->channel_minor,
                'lang' => $channel->lang,
                'country' => $channel->country,
                'catchup' => $channel->catchup,
                'catchup_source' => $channel->catchup_source,
                'shift' => (int) $channel->shift,
                'tvg_shift' => $channel->tvg_shift,
                'stream_type' => $channel->stream_type,
                'enabled' => (bool) $channel->enabled,
                'sort' => $channel->sort === null ? null : (int) $channel->sort,
                'source_id' => $channel->source_id,
                'extvlcopt' => $channel->extvlcopt === null ? null : json_decode($channel->extvlcopt, true),
                'kodidrop' => $channel->kodidrop === null ? null : json_decode($channel->kodidrop, true),
            ])->all(),
    ];

    if (getenv('PARITY_REGENERATE')) {
        file_put_contents($expectedPath, json_encode($actual, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE)."\n");
    }

    expect($actual)->toBe(json_decode(file_get_contents($expectedPath), true));
});
