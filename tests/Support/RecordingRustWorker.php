<?php

namespace Tests\Support;

use App\Services\RustWorker;
use Illuminate\Support\Str;
use Spatie\Tags\Tag;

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
     * The items of the custom playlist chunks handed over so far, by the name of the tag each
     * chunk applies ('' for untagged), in order.
     *
     * @return array<string, list<int>>
     */
    public function customPlaylistItemsByTag(): array
    {
        $items = [];
        foreach ($this->pushed as ['job' => $job, 'data' => $data]) {
            if ($job !== 'custom-playlist.items') {
                continue;
            }
            foreach ($data['options']['chunks'] as $chunk) {
                $name = $chunk['tag_id'] === null ? '' : (string) Tag::findOrFail($chunk['tag_id'])->name;
                $items[$name] = [...$items[$name] ?? [], ...$chunk['item_ids']];
            }
        }

        return $items;
    }

    public function push(string $job, array $data, string $queueSuffix = '', int $delaySeconds = 0): string
    {
        $this->pushed[] = ['job' => $job, 'data' => $data, 'queue_suffix' => $queueSuffix, 'delay_seconds' => $delaySeconds];

        return Str::uuid7()->toString();
    }
}
