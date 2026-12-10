<?php

/**
 * The hand-off of ProcessEpgImport's channel parse to the Rust worker, which then completes the
 * import itself (rust-worker/tests/epg_import_completed.rs).
 */

use App\Enums\Status;
use App\Jobs\ProcessEpgImport;
use App\Models\Epg;
use App\Models\User;
use App\Services\RustWorker;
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
