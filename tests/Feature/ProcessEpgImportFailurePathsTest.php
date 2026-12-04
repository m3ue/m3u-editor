<?php

/**
 * Drives ProcessEpgImport up to its hand-off to the Rust worker: resolving the XMLTV file
 * (local, or a fresh download beside the guide file) and the failures that must leave a
 * previously imported EPG intact. The parse itself is covered by the epg-import parity suite.
 */

use App\Enums\Status;
use App\Jobs\ProcessEpgImport;
use App\Jobs\RustWorker\EpgChannelsImportFailed;
use App\Models\Epg;
use App\Models\EpgChannel;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\SchedulesDirectService;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Storage;

beforeEach(function () {
    Bus::fake();

    $this->user = User::factory()->create();
    $this->xmltvPath = sys_get_temp_dir().'/epg_import_'.uniqid().'.xml';
    $this->epg = Epg::factory()->for($this->user)->createQuietly([
        'url' => $this->xmltvPath,
        'uploads' => null,
        'auto_resync_on_failure' => false,
    ]);
    $this->existing = EpgChannel::factory()->for($this->user)->for($this->epg)->create(['import_batch_no' => 'previous-batch']);

    $this->runImport = fn () => (new ProcessEpgImport($this->epg->fresh(), force: true))->handle(app(SchedulesDirectService::class));
});

afterEach(function () {
    if (file_exists($this->xmltvPath)) {
        @unlink($this->xmltvPath);
    }
});

it('hands a local XMLTV file to the Rust worker', function () {
    file_put_contents($this->xmltvPath, '<tv></tv>');

    ($this->runImport)();

    $pushed = app(RustWorker::class)->pushed;
    expect($pushed)->toHaveCount(1)
        ->and($pushed[0]['job'])->toBe('epg.import-channels')
        ->and($pushed[0]['data']['file'])->toBe($this->xmltvPath)
        ->and($pushed[0]['data']['context']['download_path'])->toBeNull()
        ->and($this->epg->fresh()->processing)->toBeTrue();
});

it('fails without touching existing channels when the XMLTV file cannot be read', function () {
    $this->epg->updateQuietly(['url' => null]);

    ($this->runImport)();

    $epg = $this->epg->fresh();
    expect($epg->status)->toBe(Status::Failed)
        ->and($epg->errors)->toContain('Invalid EPG file')
        ->and($epg->processing)->toBeFalse()
        ->and(EpgChannel::find($this->existing->id))->not->toBeNull()
        ->and(app(RustWorker::class)->pushed)->toBe([]);
});

it('fails the EPG when the hand-off throws', function () {
    file_put_contents($this->xmltvPath, '<tv></tv>');
    $this->mock(RustWorker::class)->shouldReceive('importEpgChannels')->andThrow(new RuntimeException('Redis is down'));

    ($this->runImport)();

    $epg = $this->epg->fresh();
    expect($epg->status)->toBe(Status::Failed)
        ->and($epg->errors)->toBe('Redis is down')
        ->and($epg->processing)->toBeFalse()
        ->and(EpgChannel::find($this->existing->id))->not->toBeNull();
});

it('schedules a resync when the worker reports a failed import', function () {
    $this->epg->updateQuietly(['auto_resync_on_failure' => true, 'auto_resync_retries' => 3, 'resync_attempt' => 0]);
    $job = Mockery::mock(QueueJob::class);
    $job->shouldReceive('delete')->once();

    (new EpgChannelsImportFailed)->handle($job, [
        'epg_id' => $this->epg->id,
        'error' => 'No channels found in the EPG file. The source may have returned an error page instead of XMLTV guide data. The existing EPG data was kept.',
        'context' => ['download_path' => null, 'queued_at' => microtime(true) - 5, 'started_at' => (float) now()->format('U.u')],
    ]);

    expect($this->epg->fresh()->resync_attempt)->toBe(1);
    Bus::assertDispatched(ProcessEpgImport::class);
});

describe('URL download', function () {
    beforeEach(function () {
        Storage::fake('local');
        Http::preventStrayRequests();
        $this->epg->updateQuietly(['url' => 'http://epg.example.test/guide.xml']);
        Storage::disk('local')->put($this->epg->file_path, 'last good guide');
    });

    it('hands the download to the worker beside the guide file it may replace', function () {
        Http::fake(['epg.example.test/*' => Http::response('<tv><channel id="a"><display-name>A</display-name></channel></tv>')]);

        ($this->runImport)();

        $pushed = app(RustWorker::class)->pushed;
        $download = "{$this->epg->file_path}.download";
        expect($pushed)->toHaveCount(1)
            ->and($pushed[0]['data']['file'])->toBe(Storage::disk('local')->path($download))
            ->and($pushed[0]['data']['context']['download_path'])->toBe($download)
            ->and(Storage::disk('local')->exists($download))->toBeTrue()
            ->and(Storage::disk('local')->get($this->epg->file_path))->toBe('last good guide');
    });

    it('keeps the last good guide file when the download fails', function () {
        Http::fake(['epg.example.test/*' => Http::response('<html><body>503</body></html>', 503)]);

        ($this->runImport)();

        $epg = $this->epg->fresh();
        expect($epg->status)->toBe(Status::Failed)
            ->and($epg->channels()->count())->toBe(1)
            ->and(Storage::disk('local')->get($epg->file_path))->toBe('last good guide')
            ->and(Storage::disk('local')->exists("{$epg->file_path}.download"))->toBeFalse()
            ->and(app(RustWorker::class)->pushed)->toBe([]);
    });
});
