<?php

namespace App\Services;

use App\Models\DvrSetting;
use Filament\Notifications\Notification;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\Storage;

/**
 * DVR retention's PHP side. The Rust worker enforces the policies (DvrRetentionCleanup hands
 * it the disks), in order: keepLast per series rule, retention_days and global_disk_quota_gb
 * per DvrSetting; its App\Jobs\RustWorker\DvrRetentionEnforced callback sends the owners the
 * "recordings missing" notifications.
 */
class DvrRetentionService
{
    /**
     * How long a file must stay missing, while other library files are present, before
     * the worker treats its recordings as gone rather than temporarily unavailable.
     */
    private const MISSING_FILE_GRACE_DAYS = 7;

    /**
     * The local disks the enabled settings keep their recordings on, by name: their root
     * directories, for the Rust worker. A disk that isn't local is left out (the worker only
     * reaches the filesystem), so the worker skips its settings.
     *
     * @return array<string, string>
     */
    public static function localDisks(): array
    {
        $names = DvrSetting::where('enabled', true)->pluck('storage_disk')
            ->map(fn (?string $disk): string => $disk ?: config('dvr.storage_disk'))
            ->push(config('dvr.storage_disk'))
            ->unique();

        $disks = [];
        foreach ($names as $name) {
            if (config("filesystems.disks.{$name}.driver") !== 'local') {
                Log::warning("DVR retention: skipping the recordings on disk [{$name}], which isn't a local disk");

                continue;
            }
            $disks[$name] = rtrim(Storage::disk($name)->path(''), '/');
        }

        return $disks;
    }

    /**
     * Tell the setting's owner that files went missing (sent by
     * App\Jobs\RustWorker\DvrRetentionEnforced).
     */
    public static function notifyFilesMissing(DvrSetting $setting, int $count): void
    {
        if (! $user = $setting->user) {
            return;
        }

        Notification::make()
            ->warning()
            ->title(__('DVR recordings missing from storage'))
            ->body(__('Files for :count recordings are missing from DVR storage. If storage is unavailable, the disk quota may be paused until it returns. Recordings removed on purpose leave the library after :days days.', [
                'count' => $count,
                'days' => self::MISSING_FILE_GRACE_DAYS,
            ]))
            ->broadcast($user)
            ->sendToDatabase($user);
    }
}
