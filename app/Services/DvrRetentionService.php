<?php

namespace App\Services;

use App\Models\DvrSetting;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\Storage;

/**
 * DVR retention's PHP side. The Rust worker enforces the policies (the hourly `dvr.retention`
 * schedule hands it the disks), in order: keepLast per series rule, retention_days and global_disk_quota_gb
 * per DvrSetting, then sends the owners the "recordings missing" notifications.
 */
class DvrRetentionService
{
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
}
