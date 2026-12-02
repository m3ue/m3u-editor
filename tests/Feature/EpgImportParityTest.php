<?php

/**
 * Golden-file test shared with the Rust worker (rust-worker/tests/parity.rs), so the PHP and Rust
 * EPG channel imports can't drift apart. Both read tests/Fixtures/epg-import-parity/guide.xml and
 * must produce exactly expected.json. PHP is the reference: after an intentional change to the
 * PHP import, regenerate with `PARITY_REGENERATE=1 php artisan test --filter=EpgImportParity`
 * and update the Rust worker until its parity test passes too.
 */

use App\Jobs\ProcessEpgImport;
use App\Jobs\ProcessEpgImportChunk;
use App\Jobs\ProcessEpgImportComplete;
use App\Models\Epg;
use App\Models\EpgChannel;
use App\Models\User;
use App\Services\SchedulesDirectService;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;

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
    $fixtures = base_path('tests/Fixtures/epg-import-parity');
    $expectedPath = "{$fixtures}/expected.json";

    // Fixed ids: source_id hashes include them, and the Rust test uses the same ones
    $user = User::factory()->create(['id' => 3]);
    $epg = Epg::factory()->for($user)->createQuietly([
        'id' => 7,
        'url' => "{$fixtures}/guide.xml",
        'uploads' => null,
        'auto_resync_on_failure' => false,
    ]);

    (new ProcessEpgImport($epg, force: true))->handle(app(SchedulesDirectService::class));

    $first = Bus::dispatched(ProcessEpgImportChunk::class)->first()
        ?? Bus::dispatched(ProcessEpgImportComplete::class)->first();
    foreach ([$first, ...array_map('unserialize', $first->chained)] as $job) {
        $job->handle();
    }

    $epg->refresh();
    $actual = [
        'epg_id' => 7,
        'user_id' => 3,
        'programme_count' => $epg->programme_count,
        'channels' => EpgChannel::where('epg_id', 7)
            ->orderBy('source_id')
            ->get()
            ->map(fn (EpgChannel $channel): array => [
                'source_id' => $channel->source_id,
                'channel_id' => $channel->channel_id,
                'name' => $channel->name,
                'display_name' => $channel->display_name,
                'lang' => $channel->lang,
                'icon' => $channel->icon,
                'additional_display_names' => $channel->additional_display_names,
            ])
            ->all(),
    ];

    if (env('PARITY_REGENERATE')) {
        file_put_contents($expectedPath, json_encode($actual, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE)."\n");
    }

    expect($actual)->toBe(json_decode(file_get_contents($expectedPath), true));
});
