<?php

namespace App\Jobs;

use App\Events\SyncCompleted;
use App\Models\Category;
use App\Models\CustomPlaylist;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\User;
use App\Rules\ValidRegexPattern;
use App\Services\PlaylistService;
use App\Services\RustWorker;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Spatie\Tags\Tag;

class AutoSyncGroupsToCustomPlaylist implements ShouldQueue
{
    use Queueable;

    /**
     * The number of seconds the job can run before timing out.
     */
    public int $timeout = 900;

    /**
     * Create a new job instance.
     *
     * @param  array<int>  $groupIds  IDs of Group or Category records to process
     * @param  array<string, mixed>  $data  Form data: mode, category, new_category
     * @param  string  $syncMode  'full_sync' removes channels no longer in source groups; 'add_only' never removes
     * @param  array<int>  $channelIds  Optional channel IDs to restrict the sync to (live/VOD rules only)
     * @param  array<string>  $channelNamePatterns  Optional delimiter-less regex patterns matched against channel titles/names
     *
     * When either channel filter is set, only channels that match at least one of them
     * (picked ID or name pattern) are synced out of the selected groups.
     */
    public function __construct(
        public int $userId,
        public int $playlistId,
        public array $groupIds,
        public int $customPlaylistId,
        public array $data,
        public string $type = 'channel',
        public string $syncMode = 'full_sync',
        public array $channelIds = [],
        public array $channelNamePatterns = [],
    ) {}

    /**
     * Execute the job.
     */
    public function handle(): void
    {
        // Queued on its own (outside the sync pipeline): the Rust worker syncs the rule and its
        // PlaylistRulesRun finishes it and resumes this job's chain
        $rustWorker = app(RustWorker::class);
        $rustWorker->syncCustomPlaylist($this->playlistId, $this->rustOptions(), [
            'sync_run_id' => null,
            'rule' => $this->arguments(),
            'pending' => [],
            'chain' => $rustWorker->takeChain($this),
        ]);
    }

    /**
     * What the Rust worker needs to run this rule (`custom_playlist_sync::Options`). Resolves
     * and attaches the custom playlist's tags first, as handle() does before its queries:
     * Spatie's tags carry translated names, slugs and their own sort order.
     *
     * @return array<string, mixed>
     */
    public function rustOptions(): array
    {
        $playlist = CustomPlaylist::findOrFail($this->customPlaylistId);
        User::findOrFail($this->userId);

        $meta = PlaylistService::resolveCustomPlaylistRelationMeta($playlist, $this->type);
        $isSeries = $meta['isSeries'];
        $sharedTag = PlaylistService::resolveSharedTagForMode($playlist, $this->data, $meta['tagType']);
        $mode = $this->data['mode'] ?? 'original';

        $playlistTagIds = $playlist->{$meta['tagFunction']}()->pluck('tags.id')->all();

        $groups = [];
        foreach ($this->groupIds as $groupId) {
            $group = $isSeries ? Category::find($groupId) : Group::find($groupId);
            if (! $group) {
                continue;
            }

            $tag = $sharedTag;
            if ($mode === 'original') {
                $originalName = $group->name ?? $group->name_internal ?? null;
                if ($originalName === null || trim((string) $originalName) === '') {
                    continue;
                }
                $tag = Tag::findOrCreate($originalName, $meta['tagType']);
                $playlist->attachTag($tag);
            }

            $groups[] = ['id' => (int) $group->id, 'tag_id' => $tag?->id];
        }

        $options = [
            'custom_playlist_id' => $this->customPlaylistId,
            'playlist_id' => $this->playlistId,
            'is_series' => $isSeries,
            'tag_type' => $meta['tagType'],
            'groups' => $groups,
            'group_ids' => array_map('intval', $this->groupIds),
            'playlist_tag_ids' => array_map('intval', $playlistTagIds),
            'channel_ids' => $isSeries ? [] : array_map('intval', $this->channelIds),
            'channel_name_patterns' => $isSeries ? [] : $this->compiledChannelPatterns(),
            'sync_mode' => $this->syncMode,
        ];

        if ($this->syncMode === 'full_sync') {
            $options['active_group_ids'] = $this->activeGroupIds($isSeries);
            ['ownsAllTrackedRows' => $options['owns_all_tracked_rows'], 'siblingGroupIds' => $options['sibling_group_ids']] = $this->siblingRuleScope($isSeries);
        }

        return $options;
    }

    /**
     * The constructor arguments, to queue the job again from them (fromArguments()).
     *
     * @return array<string, mixed>
     */
    public function arguments(): array
    {
        return [
            'userId' => $this->userId,
            'playlistId' => $this->playlistId,
            'groupIds' => $this->groupIds,
            'customPlaylistId' => $this->customPlaylistId,
            'data' => $this->data,
            'type' => $this->type,
            'syncMode' => $this->syncMode,
            'channelIds' => $this->channelIds,
            'channelNamePatterns' => $this->channelNamePatterns,
        ];
    }

    /**
     * @param  array<string, mixed>  $arguments  From arguments()
     */
    public static function fromArguments(array $arguments): self
    {
        return new self(...$arguments);
    }

    /**
     * The rest of handle() once the Rust worker has synced the rule.
     *
     * @param  array<int>  $activeGroupIds
     */
    public function completeFromRust(array $activeGroupIds): void
    {
        $playlist = CustomPlaylist::findOrFail($this->customPlaylistId);
        $user = User::findOrFail($this->userId);

        if ($this->syncMode === 'full_sync') {
            $this->pruneInactiveGroups($this->type === 'series', $activeGroupIds);
        }

        $this->notifyCompleted($playlist, $user);
    }

    /**
     * The selected groups that still exist (not soft-deleted).
     *
     * @return array<int>
     */
    private function activeGroupIds(bool $isSeries): array
    {
        return $isSeries
            ? Category::whereIn('id', $this->groupIds)->pluck('id')->all()
            : Group::whereIn('id', $this->groupIds)->pluck('id')->all();
    }

    /**
     * @param  array<int>  $activeGroupIds
     */
    private function pruneInactiveGroups(bool $isSeries, array $activeGroupIds): void
    {
        if ($isSeries) {
            return;
        }

        $inactiveGroupIds = array_values(array_diff($this->groupIds, $activeGroupIds));
        if (empty($inactiveGroupIds)) {
            return;
        }

        $sourcePlaylist = Playlist::find($this->playlistId);
        Group::withTrashed()
            ->whereIn('id', $inactiveGroupIds)
            ->get(['id', 'type'])
            ->groupBy('type')
            ->each(function ($groups, $groupType) use ($sourcePlaylist): void {
                $ruleType = $groupType === 'vod' ? 'vod_groups' : 'live_groups';
                $sourcePlaylist?->pruneAutoSyncGroupIds(
                    $groups->pluck('id')->map(fn ($id) => (int) $id)->all(),
                    $ruleType
                );
            });
    }

    private function notifyCompleted(CustomPlaylist $playlist, User $user): void
    {
        $notification = Notification::make()
            ->success()
            ->title(__('Auto-sync to custom playlist completed'))
            ->body(__('Groups have been synced to the custom playlist for ":playlist".', ['playlist' => $playlist->name]));

        $notification->broadcast($user)->sendToDatabase($user);

        if ($playlist->hasEnabledProcessingRules()) {
            SyncCompleted::dispatch($playlist, 'custom_playlist');
        }
    }

    /**
     * How far this rule's full-sync cleanup may reach. auto_synced_playlist_id records which
     * source playlist added a row, not which of its rules did, so a rule may only treat every
     * tracked row as its own when it is the only rule on the source playlist that targets this
     * custom playlist with the same item type (live and VOD channels share one pivot table,
     * series use their own). This rule is recognised by its stored group selection; a "New
     * Groups Only" rule never matches one (its groups are this run's new groups), so it always
     * stays within its own groups.
     *
     * @return array{ownsAllTrackedRows: bool, siblingGroupIds: array<int>}
     */
    private function siblingRuleScope(bool $isSeries): array
    {
        $ownGroupIds = array_map('intval', $this->groupIds);
        sort($ownGroupIds);

        $foundSelf = false;
        $hasSiblings = false;
        $siblingGroupIds = [];

        foreach ((array) (Playlist::find($this->playlistId)?->auto_sync_to_custom_config ?? []) as $rule) {
            if (! is_array($rule)
                || (int) ($rule['custom_playlist_id'] ?? 0) !== $this->customPlaylistId
                || (($rule['type'] ?? null) === 'series_categories') !== $isSeries) {
                continue;
            }

            $ruleGroupIds = array_map('intval', (array) ($rule['groups'] ?? []));
            sort($ruleGroupIds);

            if (! $foundSelf && ($rule['group_filter'] ?? 'selected') !== 'new_only' && $ruleGroupIds === $ownGroupIds) {
                $foundSelf = true;

                continue;
            }

            $hasSiblings = true;
            array_push($siblingGroupIds, ...$ruleGroupIds);
        }

        return [
            'ownsAllTrackedRows' => $foundSelf && ! $hasSiblings,
            'siblingGroupIds' => array_values(array_unique($siblingGroupIds)),
        ];
    }

    /**
     * @return array<int, string>
     */
    private function compiledChannelPatterns(): array
    {
        return array_values(array_map(
            fn (string $pattern): string => ValidRegexPattern::compile($pattern),
            array_filter($this->channelNamePatterns, fn ($pattern): bool => is_string($pattern) && $pattern !== ''),
        ));
    }
}
