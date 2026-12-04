<?php

/**
 * DVR storage usage figures.
 *
 * The storage widget summed every row with a size, including recordings retention had
 * already purged and files two recordings share, so it disagreed with the disk quota.
 * It now counts each library file once (its largest recorded size), like the quota
 * the Rust worker's retention enforces (the dvr-retention parity suite covers that);
 * files are sparse here so they have their real size without using the space.
 */

declare(strict_types=1);

use App\Enums\DvrRecordingStatus;
use App\Filament\Widgets\DvrStorageOverviewWidget;
use App\Models\DvrRecording;
use App\Models\DvrSetting;
use App\Models\PlaylistAuth;
use App\Models\User;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Queue;
use Illuminate\Support\Facades\Storage;

beforeEach(function (): void {
    Storage::fake('dvr');
    Queue::fake();
    Http::preventStrayRequests();
    $this->user = User::factory()->create();
    $this->setting = DvrSetting::factory()->enabled()->for($this->user)->create([
        'storage_disk' => 'dvr',
        'global_disk_quota_gb' => 1,
        'retention_days' => null,
    ]);
});

/** A completed recording whose file is $bytes long on disk (unless $onDisk is false). */
function quotaRecording(DvrSetting $setting, User $user, string $path, int $bytes, int $hoursAgo, bool $onDisk = true, ?int $recordedBytes = -1): DvrRecording
{
    $recording = DvrRecording::factory()->completed()->for($setting, 'dvrSetting')->for($user)->create([
        'file_path' => $path,
        'file_size_bytes' => $recordedBytes === -1 ? $bytes : $recordedBytes,
        'actual_end' => now()->subHours($hoursAgo),
    ]);
    if ($onDisk && ! Storage::disk('dvr')->exists($path)) {
        Storage::disk('dvr')->put($path, '');
        truncate(Storage::disk('dvr')->path($path), $bytes);
    }

    return $recording;
}

function truncate(string $file, int $bytes): void
{
    $handle = fopen($file, 'r+');
    ftruncate($handle, $bytes); // sparse: the right size without using the space
    fclose($handle);
}

function widgetBytes(User $user): int
{
    $widget = new DvrStorageOverviewWidget;
    $data = (new ReflectionMethod($widget, 'getViewData'))->invoke($widget);

    return collect($data['rows'])->first(fn (array $row): bool => $row['user']?->is($user))['used_bytes'];
}

it('excludes purged recordings from the usage figure', function (): void {
    quotaRecording($this->setting, $this->user, 'library/2026/A/A - 2026-11-03.mkv', 100_000_000, 2);
    DvrRecording::factory()->for($this->setting, 'dvrSetting')->for($this->user)->create([
        'status' => DvrRecordingStatus::Purged,
        'file_path' => null,
        'file_size_bytes' => 900_000_000,
    ]);

    expect(widgetBytes($this->user))->toBe(100_000_000);
});

it('counts a file two recordings share once in the storage widget', function (): void {
    $shared = 'library/2026/News/News - 2026-11-03.mkv';
    quotaRecording($this->setting, $this->user, $shared, 400_000_000, 3);
    quotaRecording($this->setting, $this->user, $shared, 400_000_000, 2);
    DvrRecording::factory()->for($this->setting, 'dvrSetting')->for($this->user)->create([
        'status' => DvrRecordingStatus::Purged,
        'file_path' => null,
        'file_size_bytes' => 900_000_000,
    ]);

    expect(widgetBytes($this->user))->toBe(400_000_000);
});

it('shows the largest recorded size of a file in the widget when a newer row has none', function (): void {
    $shared = 'library/2026/News/News - 2026-11-02.mkv';
    quotaRecording($this->setting, $this->user, $shared, 700_000_000, 30);
    quotaRecording($this->setting, $this->user, $shared, 700_000_000, 29, recordedBytes: null);

    expect(widgetBytes($this->user))->toBe(700_000_000);
});

it('stops counting a file retention found missing in the widget', function (): void {
    quotaRecording($this->setting, $this->user, 'library/2026/P/P.mkv', 100_000_000, 10);
    quotaRecording($this->setting, $this->user, 'library/2026/Q/Q.mkv', 100_000_000, 15);
    $missing = quotaRecording($this->setting, $this->user, 'library/2026/G/G.mkv', 800_000_000, 20, onDisk: false);

    expect(widgetBytes($this->user))->toBe(1_000_000_000);

    $missing->update(['file_missing_since' => now()]);

    expect(widgetBytes($this->user))->toBe(200_000_000);
});

it('excludes purged rows from guest and setting storage usage', function (): void {
    $auth = PlaylistAuth::factory()->for($this->user)->create(['dvr_enabled' => true, 'dvr_storage_quota_gb' => 1]);
    $purged = quotaRecording($this->setting, $this->user, 'library/2026/P/P.mkv', 2_000_000_000, 10);
    $purged->update(['playlist_auth_id' => $auth->id, 'status' => DvrRecordingStatus::Purged->value, 'file_path' => null]);

    expect($auth->fresh()->hasReachedStorageQuota())->toBeFalse()
        ->and($auth->fresh()->storage_used_bytes)->toBe(0)
        ->and($this->setting->fresh()->storage_used_bytes)->toBe(0);
});
