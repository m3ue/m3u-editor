<?php

namespace App\Jobs;

use App\Models\Category;
use App\Models\User;
use App\Services\RustWorker;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\DB;

class CategoryFindAndReplaceReset implements ShouldQueue
{
    use Queueable;

    /**
     * Create a new job instance.
     */
    public function __construct(
        public int $user_id,
        public ?Collection $categories = null,
        public ?int $playlist_id = null,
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
            $rustWorker->findReplace(static::class, $this->rustOptions(), $this->user_id, true, $rustWorker->takeChain($this));

            return;
        }

        $start = now();
        $totalUpdated = 0;

        if (! $this->categories) {
            Category::query()
                ->where('user_id', $this->user_id)
                ->when($this->playlist_id, fn ($query) => $query->where('playlist_id', $this->playlist_id))
                ->whereColumn('name', '!=', 'name_internal')
                ->chunkById(1000, function ($categories) use (&$totalUpdated) {
                    $categoryIds = $categories->pluck('id')->toArray();

                    if (count($categoryIds) > 0) {
                        $updated = DB::table('categories')
                            ->whereIn('id', $categoryIds)
                            ->update([
                                'name' => DB::raw('name_internal'),
                                'updated_at' => now(),
                            ]);

                        $totalUpdated += $updated;
                    }
                });
        } else {
            $this->categories
                ->filter(fn ($category) => $category->name !== $category->name_internal)
                ->chunk(1000)
                ->each(function ($chunk) use (&$totalUpdated) {
                    $categoryIds = $chunk->pluck('id')->toArray();

                    if (count($categoryIds) > 0) {
                        $updated = DB::table('categories')
                            ->whereIn('id', $categoryIds)
                            ->update([
                                'name' => DB::raw('name_internal'),
                                'updated_at' => now(),
                            ]);

                        $totalUpdated += $updated;
                    }
                });
        }

        $completedIn = round($start->diffInSeconds(now()), 2);

        self::notifyCompleted($this->user_id, $totalUpdated, $completedIn);
    }

    /**
     * The job for the Rust worker's `find-replace` (see App\Services\RustWorker).
     *
     * @return array<string, mixed>
     */
    public function rustOptions(): array
    {
        return [
            'target' => 'categories',
            'reset' => true,
            'scope' => [
                'ids' => $this->categories?->modelKeys(),
                'user_id' => $this->user_id,
                'playlist_id' => $this->playlist_id ?: null,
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
            ->title('Find & Replace reset')
            ->body("Category find & replace reset has completed successfully. {$updated} categories updated.")
            ->broadcast($user);
        Notification::make()
            ->success()
            ->title('Find & Replace reset completed')
            ->body("Category find & replace reset has completed successfully. {$updated} categories updated in {$completedIn} seconds.")
            ->sendToDatabase($user);
    }
}
