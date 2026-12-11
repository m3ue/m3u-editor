<?php

/**
 * The DVR recording panel actions (App\Panel\DvrRecordings\...), run in-process as the SQLite
 * tests do: the Rust app serves the same contract (rust-worker/src/http/handlers/panel/dvr_recordings.rs),
 * held to it by the http parity suite.
 */

use App\Enums\DvrRecordingStatus;
use App\Models\DvrRecording;
use App\Models\User;
use App\Panel\DvrRecordings\CancelDvrRecordings;
use App\Panel\DvrRecordings\GenerateDvrNfos;
use App\Panel\DvrRecordings\ReprocessDvrComskip;
use App\Panel\DvrRecordings\RetryDvrRecordings;
use App\Services\RustWorker;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Symfony\Component\HttpKernel\Exception\HttpException;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();
    $this->user = User::factory()->create();
    $this->recording = fn (array $attributes = []) => DvrRecording::withoutEvents(
        fn () => DvrRecording::factory()->for($this->user)->create($attributes)
    );
});

it('retries post-processing with the error cleared', function () {
    $failed = ($this->recording)(['status' => DvrRecordingStatus::Failed, 'error_message' => 'ffmpeg exited']);

    expect(RetryDvrRecordings::run(['ids' => [$failed->id]], $this->user))->toBe(['queued' => [$failed->id]])
        ->and($failed->refresh()->only(['status', 'error_message']))->toBe(['status' => DvrRecordingStatus::PostProcessing, 'error_message' => null]);
    expect(collect(app(RustWorker::class)->pushed)->where('job', 'dvr.post_process')->pluck('data')->all())
        ->toBe([['recording_id' => $failed->id]]);
});

it('queues cancellation and comskip for owned recordings only', function () {
    $recording = ($this->recording)(['status' => DvrRecordingStatus::Recording]);

    expect(CancelDvrRecordings::run(['ids' => [$recording->id]], $this->user))->toBe(['queued' => [$recording->id]])
        ->and(ReprocessDvrComskip::run(['ids' => [$recording->id]], $this->user))->toBe(['queued' => [$recording->id]]);
    expect(collect(app(RustWorker::class)->pushed)->where('job', 'dvr.stop')->pluck('data')->all())
        ->toBe([['recording_id' => $recording->id]]);
    expect(collect(app(RustWorker::class)->pushed)->where('job', 'dvr.comskip')->pluck('data')->all())
        ->toBe([['recording_id' => $recording->id]]);

    $foreign = DvrRecording::withoutEvents(fn () => DvrRecording::factory()->create());
    expect(fn () => CancelDvrRecordings::run(['ids' => [$foreign->id]], $this->user))
        ->toThrow(HttpException::class, 'This action is unauthorized.');
});

it('queues the Rust NFO generation, skipping recordings without a file', function () {
    $withFile = ($this->recording)(['status' => DvrRecordingStatus::Completed, 'file_path' => 'dvr/show.ts']);
    $withoutFile = ($this->recording)(['status' => DvrRecordingStatus::Completed]);

    expect(GenerateDvrNfos::run(['ids' => [$withFile->id, $withoutFile->id]], $this->user))
        ->toBe(['queued' => [$withFile->id], 'skipped' => [$withoutFile->id]]);
    expect(collect(app(RustWorker::class)->pushed)->where('job', 'dvr.nfo')->pluck('data')->all())
        ->toBe([['recording_id' => $withFile->id]]);
});
