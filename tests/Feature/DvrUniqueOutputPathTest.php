<?php

/**
 * DVR output paths must be unique per recording.
 *
 * buildOutputPath() names non-episodic recordings "<title> - <Y-m-d>.<ext>" and
 * episodic ones "<title> - SxxEyy.<ext>", so two recordings of the same programme on
 * the same day (or a repeat of the same episode) used to post-process into the same
 * file: the later one silently replaced the earlier and both rows pointed at it.
 *
 * The Rust app post-processes recordings (its `tests/dvr_post_process.rs` covers the
 * pipeline); these naming rules stay for `dvr:seed-demo`, which files demo clips the same way.
 */

declare(strict_types=1);

use App\Enums\DvrRecordingStatus;
use App\Models\DvrRecording;
use App\Models\DvrSetting;
use App\Services\DvrPostProcessorService;
use Illuminate\Support\Carbon;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Queue;
use Illuminate\Support\Facades\Storage;

beforeEach(function (): void {
    Storage::fake('dvr');
    Queue::fake();
    Http::preventStrayRequests();
    $this->setting = DvrSetting::factory()->create(['dvr_output_format' => 'mkv', 'enable_metadata_enrichment' => false]);
    $this->service = app(DvrPostProcessorService::class);
});

function sameDayRecording(DvrSetting $setting, string $time, array $overrides = []): DvrRecording
{
    $start = Carbon::parse("2026-11-03 {$time}", 'UTC');

    return DvrRecording::factory()->create(array_merge([
        'user_id' => $setting->user_id,
        'dvr_setting_id' => $setting->id,
        'title' => 'Match of the Day',
        'season' => null,
        'episode' => null,
        'scheduled_start' => $start,
        'scheduled_end' => $start->copy()->addHour(),
        'programme_start' => $start,
        'programme_end' => $start->copy()->addHour(),
        'status' => DvrRecordingStatus::PostProcessing,
    ], $overrides));
}

it('gives two same-title recordings on the same day different files', function (): void {
    $first = sameDayRecording($this->setting, '15:00');
    $second = sameDayRecording($this->setting, '20:00');

    $a = $this->service->reserveOutputPath($first, 'dvr');
    $b = $this->service->reserveOutputPath($second, 'dvr');

    expect($a)->toBe('library/2026/Match of the Day/Match of the Day - 2026-11-03.mkv')
        ->and($b)->toBe('library/2026/Match of the Day/Match of the Day - 2026-11-03 (2).mkv')
        ->and($first->fresh()->file_path)->toBe($a)
        ->and($second->fresh()->file_path)->toBe($b);
    Storage::disk('dvr')->assertExists([$a, $b]);
});

it('gives a repeat of the same season/episode its own file', function (): void {
    $first = sameDayRecording($this->setting, '15:00', ['season' => 2, 'episode' => 5]);
    $repeat = sameDayRecording($this->setting, '23:00', ['season' => 2, 'episode' => 5]);

    $a = $this->service->reserveOutputPath($first, 'dvr');
    $b = $this->service->reserveOutputPath($repeat, 'dvr');

    expect($a)->toEndWith('Match of the Day - S02E05.mkv')
        ->and($b)->toEndWith('Match of the Day - S02E05 (2).mkv');
});

it('never overwrites a file that already exists on disk', function (): void {
    $base = 'library/2026/Match of the Day/Match of the Day - 2026-11-03.mkv';
    Storage::disk('dvr')->put($base, 'an existing recording nobody references');

    $path = $this->service->reserveOutputPath(sameDayRecording($this->setting, '15:00'), 'dvr');

    expect($path)->toEndWith('2026-11-03 (2).mkv')
        ->and(Storage::disk('dvr')->get($base))->toBe('an existing recording nobody references');
});

it('does not reuse a path another recording row points at, even if its file is missing', function (): void {
    $base = 'library/2026/Match of the Day/Match of the Day - 2026-11-03.mkv';
    sameDayRecording($this->setting, '09:00', ['status' => DvrRecordingStatus::Completed, 'file_path' => $base]);

    $path = $this->service->reserveOutputPath(sameDayRecording($this->setting, '15:00'), 'dvr');

    expect($path)->toEndWith('2026-11-03 (2).mkv');
});

it('reuses its own reservation when post-processing is retried', function (): void {
    $recording = sameDayRecording($this->setting, '15:00');

    $first = $this->service->reserveOutputPath($recording, 'dvr');
    $again = $this->service->reserveOutputPath($recording->fresh(), 'dvr');

    expect($again)->toBe($first)
        ->and(Storage::disk('dvr')->allFiles('library'))->toHaveCount(1);
});

it('builds a new path with the new extension when the output format changed before a re-run', function (): void {
    $recording = sameDayRecording($this->setting, '15:00');
    $first = $this->service->reserveOutputPath($recording, 'dvr');

    $this->setting->update(['dvr_output_format' => 'mp4']);
    $again = $this->service->reserveOutputPath($recording->fresh(), 'dvr');

    expect($first)->toEndWith('.mkv')
        ->and($again)->toBe('library/2026/Match of the Day/Match of the Day - 2026-11-03.mp4')
        ->and($recording->fresh()->file_path)->toBe($again);
});

it('keeps the existing name format for the first recording of a day', function (): void {
    $recording = sameDayRecording($this->setting, '15:00');

    expect($this->service->reserveOutputPath($recording, 'dvr'))
        ->toBe($this->service->buildOutputPath($recording));
});

// --- recordings that already share one file (made before names were unique) ----------

it('keeps a shared legacy file when one of the recordings using it is deleted', function (): void {
    $shared = 'library/2026/Match of the Day/Match of the Day - 2026-11-03.mkv';
    Storage::disk('dvr')->put($shared, 'video');
    $older = sameDayRecording($this->setting, '15:00', ['status' => DvrRecordingStatus::Completed, 'file_path' => $shared]);
    $newer = sameDayRecording($this->setting, '20:00', ['status' => DvrRecordingStatus::Completed, 'file_path' => $shared]);

    $older->delete();
    Storage::disk('dvr')->assertExists($shared);

    $newer->delete();
    Storage::disk('dvr')->assertMissing($shared);
});
