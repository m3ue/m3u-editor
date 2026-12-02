<?php

namespace App\Services;

use App\Models\Epg;
use Carbon\CarbonInterface;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Redis;
use Illuminate\Support\Str;

/**
 * Hands jobs to the opt-in Laravel for Rust worker (rust-worker/).
 *
 * Jobs go onto the worker's Redis queue in Laravel for Rust's payload format. The worker
 * reports back by pushing plain `Class@method` jobs onto the editor's own queues (see
 * App\Jobs\RustWorker), so PHP keeps every follow-up step: notifications, status, mapping.
 */
class RustWorker
{
    /**
     * Whether supported jobs should go to the Rust worker. It only speaks PostgreSQL,
     * so other databases keep the PHP jobs even when the worker is enabled.
     */
    public function isEnabled(): bool
    {
        return config('services.rust_worker.enabled') === true
            && DB::connection()->getDriverName() === 'pgsql';
    }

    /**
     * Queue the Rust EPG channel import in place of ProcessEpgImport's parse and chunk jobs.
     * The context comes back unchanged to App\Jobs\RustWorker\EpgChannelsImported (or
     * EpgChannelsImportFailed), which then owns the download at $downloadPath.
     */
    public function importEpgChannels(Epg $epg, string $filePath, ?string $downloadPath, float $queuedAt, CarbonInterface $startedAt): string
    {
        return $this->push('epg.import-channels', [
            'epg_id' => $epg->id,
            'file' => $filePath,
            'context' => [
                'download_path' => $downloadPath,
                'queued_at' => $queuedAt,
                'started_at' => (float) $startedAt->format('U.u'),
            ],
        ]);
    }

    /**
     * Push a job onto the Rust worker's queue (Laravel for Rust queue payload version 1).
     *
     * @param  array<string, mixed>  $data  the Rust job struct's fields
     */
    public function push(string $job, array $data): string
    {
        $id = Str::uuid7()->toString();
        $queue = config('services.rust_worker.queue');
        $payload = json_encode([
            'version' => 1,
            'id' => $id,
            'job' => $job,
            'data' => $data,
            'dispatched_at' => now()->getTimestamp(),
        ], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES);

        // Same writes as the Rust redis driver's push: the payload by delivery id, the delivery id
        // on the available list, and a token for workers blocked waiting on the queue.
        Redis::connection('rust-worker')->command('eval', [
            <<<'LUA'
                redis.call('hset', KEYS[2], ARGV[1], ARGV[2])
                redis.call('rpush', KEYS[1], ARGV[1])
                redis.call('rpush', KEYS[3], 1)
                LUA,
            3,
            "queues:{{$queue}}",
            "queues:{{$queue}}:payloads",
            "queues:{{$queue}}:notify",
            Str::uuid7()->toString(),
            $payload,
        ]);

        return $id;
    }
}
