<?php

/**
 * The hand-off of ProcessEpgImport's channel parse to the Rust worker, and the two handlers the
 * worker queues back (App\Jobs\RustWorker). The Rust side's parsing is covered by rust-worker's
 * own tests and the epg-import parity suite.
 */

use App\Enums\Status;
use App\Jobs\Middleware\SkipIfSyncReset;
use App\Jobs\ProcessEpgImport;
use App\Jobs\ProcessEpgImportComplete;
use App\Jobs\RustWorker\EpgChannelsImported;
use App\Jobs\RustWorker\EpgChannelsImportFailed;
use App\Models\Epg;
use App\Models\EpgChannel;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\SchedulesDirectService;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Redis;
use Illuminate\Support\Facades\Storage;
use Illuminate\Support\Str;

beforeEach(function () {
    Bus::fake();
    Storage::fake('local');
    Http::preventStrayRequests();

    $this->user = User::factory()->create();
    $this->epg = Epg::factory()->for($this->user)->createQuietly([
        'url' => 'http://epg.example.test/guide.xml',
        'uploads' => null,
        'auto_resync_on_failure' => false,
        'status' => Status::Processing,
        'processing' => true,
    ]);

    $this->context = fn (?string $downloadPath = null, ?float $queuedAt = null): array => [
        'download_path' => $downloadPath,
        'queued_at' => $queuedAt ?? microtime(true) - 5,
        'started_at' => (float) now()->subSeconds(5)->format('U.u'),
    ];
});

it('only enables the worker on PostgreSQL', function () {
    expect(app(RustWorker::class)->isEnabled())->toBeFalse(); // the test suite runs on SQLite
});

it('pushes jobs in the Laravel for Rust queue format without the key prefix', function () {
    config(['services.rust_worker.queue' => 'rust']);
    $connection = Mockery::mock();
    Redis::shouldReceive('connection')->with('rust-worker')->andReturn($connection);
    $connection->shouldReceive('command')->once()->withArgs(function (string $command, array $parameters): bool {
        [, $keys, $available, $payloads, $notify, $delayed, $delivery, $payload, $dueAt] = $parameters;
        $decoded = json_decode($payload, true);

        return $command === 'eval'
            && $keys === 4
            && $available === 'queues:{rust}'
            && $payloads === 'queues:{rust}:payloads'
            && $notify === 'queues:{rust}:notify'
            && $delayed === 'queues:{rust}:delayed'
            && $dueAt === '0'
            && Str::isUuid($delivery)
            && $decoded['version'] === 1
            && $decoded['job'] === 'epg.import-channels'
            && $decoded['data']['epg_id'] === $this->epg->id
            && $decoded['data']['file'] === '/data/guide.xml'
            && $decoded['data']['context']['download_path'] === 'epg/x/epg.xml.download';
    });

    $id = (new RustWorker)->importEpgChannels($this->epg, '/data/guide.xml', 'epg/x/epg.xml.download', 1.5, now());

    expect(Str::isUuid($id))->toBeTrue();
});

it('hands the parse to the Rust worker and keeps the download for it', function () {
    Http::fake(['epg.example.test/*' => Http::response('<tv><channel id="a"><display-name>A</display-name></channel></tv>')]);
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('runPostProcesses');
        $mock->shouldReceive('importEpgChannels')->once()->withArgs(
            fn (Epg $epg, string $file, ?string $download) => $epg->is($this->epg)
                && $download === "{$this->epg->file_path}.download"
                && $file === Storage::disk('local')->path($download)
        )->andReturn('job-id');
    });

    (new ProcessEpgImport($this->epg->fresh(), force: true))->handle(app(SchedulesDirectService::class));

    Bus::assertNotDispatched(ProcessEpgImportComplete::class);
    expect(Storage::disk('local')->exists("{$this->epg->file_path}.download"))->toBeTrue()
        ->and($this->epg->fresh()->progress)->toEqual(10)
        ->and($this->epg->fresh()->channels()->count())->toBe(0);
});

it('completes the import the worker reports and installs the download as the guide file', function () {
    EpgChannel::factory()->for($this->user)->for($this->epg)->create(['import_batch_no' => 'rust-batch']);
    EpgChannel::factory()->for($this->user)->for($this->epg)->create(['import_batch_no' => 'old-batch']);
    $this->epg->updateQuietly(['channel_count' => 1]);
    Storage::disk('local')->put("{$this->epg->file_path}.download", 'new guide');
    $job = Mockery::mock(QueueJob::class);
    $job->shouldReceive('delete')->once();

    (new EpgChannelsImported)->handle($job, [
        'epg_id' => $this->epg->id,
        'user_id' => $this->user->id,
        'batch_no' => 'rust-batch',
        'channels' => 1,
        'programmes' => 0,
        'context' => ($this->context)("{$this->epg->file_path}.download"),
    ]);

    $epg = $this->epg->fresh();
    expect($epg->channels()->pluck('import_batch_no')->all())->toBe(['rust-batch'])
        ->and($epg->synced)->not->toBeNull()
        ->and($epg->processing)->toBeFalse()
        ->and(Storage::disk('local')->get($epg->file_path))->toBe('new guide')
        ->and(Storage::disk('local')->exists("{$epg->file_path}.download"))->toBeFalse();
});

it('has the worker retry the import a minute later when it reports no channels', function () {
    $this->epg->updateQuietly(['channel_count' => 0, 'auto_resync_on_failure' => true, 'auto_resync_retries' => 3, 'resync_attempt' => 0]);
    $job = Mockery::mock(QueueJob::class);
    $job->shouldReceive('delete')->once();

    (new EpgChannelsImported)->handle($job, [
        'epg_id' => $this->epg->id,
        'user_id' => $this->user->id,
        'batch_no' => 'rust-batch',
        'channels' => 0,
        'programmes' => 0,
        'context' => ($this->context)(),
    ]);

    $epg = $this->epg->fresh();
    $pushed = app(RustWorker::class)->pushed;
    expect($epg->status)->toBe(Status::Pending)
        ->and($epg->resync_attempt)->toBe(1)
        ->and($pushed)->toHaveCount(1)
        ->and($pushed[0]['job'])->toBe('editor.request-job')
        ->and($pushed[0]['data']['job'])->toBe('process_epg_import')
        ->and($pushed[0]['data']['data']['epg_id'])->toBe($epg->id)
        ->and($pushed[0]['delay_seconds'])->toBe(60);
    Bus::assertNotDispatched(ProcessEpgImport::class);
});

it('skips the completion when the sync was reset while the worker ran', function () {
    EpgChannel::factory()->for($this->user)->for($this->epg)->create(['import_batch_no' => 'old-batch']);
    Storage::disk('local')->put("{$this->epg->file_path}.download", 'new guide');
    $queuedAt = microtime(true) - 5;
    SkipIfSyncReset::recordReset($this->epg);
    $job = Mockery::mock(QueueJob::class);
    $job->shouldReceive('delete')->once();

    (new EpgChannelsImported)->handle($job, [
        'epg_id' => $this->epg->id,
        'user_id' => $this->user->id,
        'batch_no' => 'rust-batch',
        'channels' => 1,
        'programmes' => 0,
        'context' => ($this->context)("{$this->epg->file_path}.download", $queuedAt),
    ]);

    $epg = $this->epg->fresh();
    expect($epg->channels()->count())->toBe(1)
        ->and($epg->synced)->toBeNull()
        ->and(Storage::disk('local')->exists("{$epg->file_path}.download"))->toBeFalse();
});

it('fails the EPG like the PHP import when the worker reports a failure', function () {
    EpgChannel::factory()->for($this->user)->for($this->epg)->create();
    Storage::disk('local')->put($this->epg->file_path, 'last good guide');
    Storage::disk('local')->put("{$this->epg->file_path}.download", 'truncated');
    $job = Mockery::mock(QueueJob::class);
    $job->shouldReceive('delete')->once();

    (new EpgChannelsImportFailed)->handle($job, [
        'epg_id' => $this->epg->id,
        'error' => 'The EPG file ended early or is malformed (unexpected end of file). The existing EPG data was kept.',
        'context' => ($this->context)("{$this->epg->file_path}.download"),
    ]);

    $epg = $this->epg->fresh();
    expect($epg->status)->toBe(Status::Failed)
        ->and($epg->processing)->toBeFalse()
        ->and($epg->errors)->toBe('The EPG file ended early or is malformed (unexpected end of file). The existing EPG data was kept.')
        ->and($epg->channels()->count())->toBe(1)
        ->and(Storage::disk('local')->get($epg->file_path))->toBe('last good guide')
        ->and(Storage::disk('local')->exists("{$epg->file_path}.download"))->toBeFalse();
});
