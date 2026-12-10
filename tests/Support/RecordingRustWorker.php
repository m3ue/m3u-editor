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

    /**
     * The data of each push of `$job` so far.
     *
     * @return list<array<string, mixed>>
     */
    public function pushedData(string $job): array
    {
        return array_values(array_map(
            fn (array $pushed): array => $pushed['data'],
            array_filter($this->pushed, fn (array $pushed): bool => $pushed['job'] === $job),
        ));
    }

    /**
     * Every follow-up step pushed so far (`runFollowUps()`), in order.
     *
     * @return list<array<string, mixed>>
     */
    public function followUps(): array
    {
        return array_merge(...array_map(fn (array $data): array => $data['steps'], $this->pushedData('follow-ups')));
    }

    public function push(string $job, array $data, string $queueSuffix = '', int $delaySeconds = 0): string
    {
        $this->pushed[] = ['job' => $job, 'data' => $data, 'queue_suffix' => $queueSuffix, 'delay_seconds' => $delaySeconds];

        return Str::uuid7()->toString();
    }
}
