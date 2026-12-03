<?php

namespace App\Jobs;

use App\Facades\SortFacade;
use App\Models\CustomPlaylist;
use App\Models\User;
use App\Services\RustWorker;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\Log;
use Throwable;

class RunCustomPlaylistProcessing implements ShouldQueue
{
    use Queueable;

    public int $timeout = 900;

    public function __construct(
        public CustomPlaylist $customPlaylist,
    ) {}

    public function handle(): void
    {
        $rules = $this->customPlaylist->enabledProcessingRules();

        if ($rules->isEmpty()) {
            return;
        }

        // The Rust worker runs the rules; App\Jobs\RustWorker\CustomPlaylistProcessed notifies
        $rustWorker = app(RustWorker::class);
        if ($rustWorker->canHandOff($this)) {
            $rustWorker->push('custom-playlist.processing', [
                'options' => [
                    'custom_playlist_id' => $this->customPlaylist->id,
                    'uuid' => $this->customPlaylist->uuid,
                    'rules' => $rules->all(),
                ],
                'context' => ['custom_playlist_id' => $this->customPlaylist->id],
            ]);

            return;
        }

        $start = now();
        $sortRulesRun = 0;
        $renumberRulesRun = 0;

        try {
            foreach ($rules as $rule) {
                $action = $rule['action'] ?? 'sort_alpha';
                $type = $rule['type'] ?? 'all';
                $selectedGroups = (array) ($rule['groups'] ?? ['all']);
                $isAllGroups = empty($selectedGroups) || \in_array('all', $selectedGroups);

                $query = match ($type) {
                    'live' => $this->customPlaylist->live_channels(),
                    'vod' => $this->customPlaylist->vod_channels(),
                    default => $this->customPlaylist->channels(),
                };

                if (! $isAllGroups) {
                    $tagType = $this->customPlaylist->uuid;
                    $query->where(function ($q) use ($selectedGroups, $tagType): void {
                        foreach ($selectedGroups as $groupName) {
                            $q->orWhereHas('tags', function ($tagQuery) use ($groupName, $tagType): void {
                                $tagQuery->where('type', $tagType)->where('name->en', $groupName);
                            });
                        }
                    });
                }

                $channels = $query->get();

                if ($channels->isEmpty()) {
                    continue;
                }

                if ($action === 'sort_alpha') {
                    $column = $rule['column'] ?? 'title';
                    $order = $rule['sort'] ?? 'ASC';
                    SortFacade::bulkSortAlphaCustomPlaylistChannels($this->customPlaylist, $channels, $order, $column);
                    $sortRulesRun++;
                } elseif ($action === 'recount') {
                    $startNumber = (int) ($rule['start'] ?? 1);
                    SortFacade::bulkRecountCustomPlaylistChannels($this->customPlaylist, $channels, $startNumber);
                    $renumberRulesRun++;
                }
            }
        } catch (Throwable $e) {
            Log::error("RunCustomPlaylistProcessing failed for custom playlist {$this->customPlaylist->id}: {$e->getMessage()}");
            $this->notifyFailure();

            return;
        }

        $this->notifyCompleted($sortRulesRun, $renumberRulesRun, round($start->diffInSeconds(now()), 2));
    }

    /**
     * The completion notification (also sent by App\Jobs\RustWorker\CustomPlaylistProcessed).
     */
    public function notifyCompleted(int $sortRulesRun, int $renumberRulesRun, float $completedIn): void
    {
        $user = User::find($this->customPlaylist->user_id);

        if (! $user) {
            return;
        }

        $parts = [];
        if ($sortRulesRun > 0) {
            $parts[] = "{$sortRulesRun} sort ".($sortRulesRun === 1 ? 'rule' : 'rules');
        }
        if ($renumberRulesRun > 0) {
            $parts[] = "{$renumberRulesRun} renumber ".($renumberRulesRun === 1 ? 'rule' : 'rules');
        }
        $summary = implode(' and ', $parts);

        Notification::make()
            ->success()
            ->title(__('Processing completed'))
            ->body("Ran {$summary} for \"{$this->customPlaylist->name}\" in {$completedIn}s.")
            ->broadcast($user)
            ->sendToDatabase($user);
    }

    public function failed(Throwable $exception): void
    {
        Log::error("RunCustomPlaylistProcessing job failed for custom playlist {$this->customPlaylist->id}: {$exception->getMessage()}");
        $this->notifyFailure();
    }

    public function notifyFailure(): void
    {
        $user = User::find($this->customPlaylist->user_id);

        if (! $user) {
            return;
        }

        Notification::make()
            ->danger()
            ->title(__('Processing failed'))
            ->body(__('An error occurred while processing ":playlist". Please check the logs for details.', ['playlist' => $this->customPlaylist->name]))
            ->broadcast($user)
            ->sendToDatabase($user);
    }
}
