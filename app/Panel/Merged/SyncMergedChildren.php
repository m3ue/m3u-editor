<?php

namespace App\Panel\Merged;

use App\Models\Category;
use App\Models\Group;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Validator;

/**
 * Manage Groups / Manage Categories and Add to Merged Group / Category: makes the given groups
 * (`kind` group) or categories (`kind` category) children of the merged one, and with
 * `detach_missing` releases its current children not in the list. Only non-merged records of
 * the same user, playlist (and group type) are merged in; the rest are skipped.
 */
class SyncMergedChildren extends PanelAction
{
    public const PATH = 'merged/children';

    /**
     * @param  array<string, mixed>  $input
     * @return array{count: int, name: string|null}
     */
    public function handle(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'kind' => ['required', 'in:group,category'],
            'merged_id' => ['required', 'integer'],
            'children' => ['present', 'array'],
            'children.*' => ['integer', 'distinct'],
            'detach_missing' => ['sometimes', 'boolean'],
        ])->validate();
        $model = $options['kind'] === 'group' ? Group::class : Category::class;
        /** @var Group|Category $merged */
        $merged = $this->authorizedOne($user, $options['merged_id'], $model);
        if (! $merged->is_merged) {
            return ['count' => 0, 'name' => $merged->name];
        }

        $eligibleIds = $model::query()
            ->assignableTarget()
            ->where('user_id', $merged->user_id)
            ->where('playlist_id', $merged->playlist_id)
            ->when($merged instanceof Group, fn ($query) => $query->where('type', $merged->type))
            ->whereIn('id', array_map(intval(...), $options['children']))
            ->pluck('id');

        if ($options['detach_missing'] ?? true) {
            $model::query()
                ->where('parent_id', $merged->id)
                ->whereNotIn('id', $eligibleIds)
                ->update(['parent_id' => null]);
        }

        if ($eligibleIds->isNotEmpty()) {
            $model::query()
                ->whereIn('id', $eligibleIds)
                ->update(['parent_id' => $merged->id]);
        }

        return ['count' => $model::query()->where('parent_id', $merged->id)->count(), 'name' => $merged->name];
    }
}
