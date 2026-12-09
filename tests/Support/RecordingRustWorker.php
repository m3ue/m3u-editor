<?php

namespace Tests\Support;

use App\Services\RustWorker;
use Illuminate\Support\Str;

/**
 * The RustWorker every test gets unless it binds its own: it records the jobs handed to the
 * worker instead of pushing them onto the real (unprefixed) Redis queue, where a local worker
 * would run them against the development database.
 */
class RecordingRustWorker extends RustWorker
{
    /**
     * @var list<array{job: string, data: array<string, mixed>, queue_suffix: string, delay_seconds: int}>
     */
    public array $pushed = [];

    /**
     * The custom playlist adds and detaches handed over so far (`editCustomPlaylist()`), as
     * the operation and the request the worker gets.
     *
     * @return list<array{operation: string, request: array{user_id: int, custom_playlist_id: int, ids: list<int>, data: array<string, mixed>, type: string}}>
     */
    public function customPlaylistEdits(): array
    {
        $edits = [];
        foreach ($this->pushed as ['job' => $job, 'data' => $data]) {
            if (in_array($job, ['custom-playlist.add-items', 'custom-playlist.add-groups', 'custom-playlist.detach-items'], true)) {
                $edits[] = ['operation' => Str::after($job, 'custom-playlist.'), 'request' => $data['request']];
            }
        }

        return $edits;
    }

    public function push(string $job, array $data, string $queueSuffix = '', int $delaySeconds = 0): string
    {
        $this->pushed[] = ['job' => $job, 'data' => $data, 'queue_suffix' => $queueSuffix, 'delay_seconds' => $delaySeconds];

        return Str::uuid7()->toString();
    }
}
