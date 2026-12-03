<?php

namespace App\Jobs;

use App\Models\Series;
use App\Models\User;
use App\Services\RustWorker;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\DB;

class SeriesFindAndReplace implements ShouldQueue
{
    use Queueable;

    /**
     * Create a new job instance.
     */
    public function __construct(
        public int $user_id, // The ID of the user who owns the series
        public bool $use_regex,
        public string $column,
        public string $find_replace,
        public string $replace_with,
        public ?Collection $series = null,
        public ?bool $all_series = false,
        public ?int $series_id = null,
        public ?int $playlist_id = null,
        public bool $silent = false,
        public ?array $series_ids = null,
    ) {
        //
    }

    /**
     * Execute the job.
     */
    public function handle(): void
    {
        // The Rust worker does the work; App\Jobs\RustWorker\FindReplaceRun sends the
        // notification and resumes the chain
        $rustWorker = app(RustWorker::class);
        if ($rustWorker->canHandOff($this)) {
            $rustWorker->findReplace(static::class, $this->rustOptions(), $this->user_id, ! $this->silent, $rustWorker->takeChain($this));

            return;
        }

        // Clock the time
        $start = now();
        $updated = 0;

        // Process channels in chunks for better performance
        if ($this->series_ids !== null) {
            // Selected IDs (e.g. from a bulk action): load each chunk on demand
            // instead of serializing and rehydrating the whole selection. Not
            // scoped to user_id, matching the channel jobs: the IDs come from
            // the table's access-scoped selection.
            foreach (array_chunk($this->series_ids, 1000) as $seriesIds) {
                $series = Series::query()
                    ->whereKey($seriesIds)
                    ->get();

                $updated += $this->processSeriesChunk($series);
            }
        } elseif (! $this->series) {
            // Use chunking to process large datasets efficiently
            Series::query()
                ->where('user_id', $this->user_id)
                ->when(! $this->all_series && $this->series_id, fn ($query) => $query->where('id', $this->series_id))
                ->when(! $this->all_series && $this->playlist_id, fn ($query) => $query->where('playlist_id', $this->playlist_id))
                ->chunkById(1000, function ($series) use (&$updated) {
                    $updated += $this->processSeriesChunk($series);
                });
        } else {
            // Process the provided collection in chunks
            $this->series
                ->chunk(1000)
                ->each(function ($chunk) use (&$updated) {
                    $updated += $this->processSeriesChunk($chunk);
                });
        }

        // Notify the user we're done!
        $completedIn = $start->diffInSeconds(now());
        $completedInRounded = round($completedIn, 2);

        if (! $this->silent) {
            self::notifyCompleted($this->user_id, $updated, $completedInRounded);
        }
    }

    /**
     * The job for the Rust worker's `find-replace` (see App\Services\RustWorker).
     *
     * @return array<string, mixed>
     */
    public function rustOptions(): array
    {
        return [
            'target' => 'series',
            'column' => $this->column,
            'use_regex' => $this->use_regex,
            'find_replace' => $this->find_replace,
            'replace_with' => $this->replace_with,
            'scope' => [
                'ids' => $this->series_ids ?? $this->series?->modelKeys(),
                'user_id' => $this->user_id,
                'series_id' => ! $this->all_series && $this->series_id ? $this->series_id : null,
                'playlist_id' => ! $this->all_series && $this->playlist_id ? $this->playlist_id : null,
            ],
        ];
    }

    /**
     * The completion notifications, also sent by App\Jobs\RustWorker\FindReplaceRun.
     */
    public static function notifyCompleted(int $userId, int $updated, float $completedIn): void
    {
        $user = User::find($userId);

        Notification::make()
            ->success()
            ->title('Find & Replace completed')
            ->body("Series find & replace has completed successfully. {$updated} series updated.")
            ->broadcast($user);
        Notification::make()
            ->success()
            ->title('Find & Replace completed')
            ->body("Series find & replace has completed successfully. Operation completed in {$completedIn} seconds and updated {$updated} series.")
            ->sendToDatabase($user);
    }

    /**
     * Process a chunk of series and perform find/replace operations
     */
    private function processSeriesChunk($series): int
    {
        $updatesMap = [];
        $find = $this->find_replace;
        $replace = $this->replace_with;

        foreach ($series as $s) {
            $providerValue = $s->{$this->column};

            // Get the value we're modifying
            $valueToModify = $providerValue;

            // Check if the value to modify is empty
            if (empty($valueToModify)) {
                continue;
            }

            $newValue = null;

            // Determine the value to replace
            if ($this->use_regex) {
                // Escape existing delimiters in user input
                $delimiter = '/';
                $pattern = str_replace($delimiter, '\\'.$delimiter, $find);
                $finalPattern = $delimiter.$pattern.$delimiter.'ui';

                // Check if the find string is in the value to modify
                if (! preg_match($finalPattern, $valueToModify)) {
                    continue;
                }

                // Perform a regex replacement
                $newValue = preg_replace($finalPattern, $replace, $valueToModify);
            } else {
                // Check if the find string is in the value to modify
                if (! stristr($valueToModify, $find)) {
                    continue;
                }

                // Perform a case-insensitive replacement
                $newValue = str_ireplace($find, $replace, $valueToModify);
            }

            // Compare against null, not truthiness: an empty string ("Leave empty to
            // remove") and the literal "0" are valid replacements. preg_replace
            // returns null on error.
            if ($newValue !== null && $newValue !== $valueToModify) {
                $updatesMap[$s->id] = $newValue;
            }
        }

        // Perform batch update if we have changes
        if (! empty($updatesMap)) {
            // Build the update cases for batch update
            $cases = [];
            $ids = array_keys($updatesMap);

            foreach ($updatesMap as $id => $value) {
                $cases[] = "WHEN {$id} THEN ".DB::connection()->getPdo()->quote($value);
            }

            $caseStatement = implode(' ', $cases);

            // Execute batch update using raw SQL for better performance
            DB::statement("
                UPDATE series 
                SET {$this->column} = CASE id {$caseStatement} END,
                    updated_at = ?
                WHERE id IN (".implode(',', $ids).')
            ', [now()]);

            return count($updatesMap);
        }

        return 0;
    }
}
