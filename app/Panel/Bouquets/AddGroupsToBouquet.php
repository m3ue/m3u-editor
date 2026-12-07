<?php

namespace App\Panel\Bouquets;

use App\Models\Bouquet;
use App\Models\Category;
use App\Models\Group;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Validator;

/**
 * Add to Bouquet: merges the selected live or VOD groups' or series categories' stable names
 * (name_internal, else name) into one of the user's playlist bouquets. The bouquet must be the
 * user's and on the records' one playlist; `status` says which check failed, if any.
 */
class AddGroupsToBouquet extends PanelAction
{
    public const PATH = 'bouquets/add-groups';

    /**
     * @param  array<string, mixed>  $input
     * @return array{status: 'added'|'not_found'|'mismatch', added?: int, existing?: int}
     */
    public function handle(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'bouquet' => ['required', 'integer'],
            'type' => ['required', 'in:live,vod,category'],
        ])->validate();
        $model = $options['type'] === 'category' ? Category::class : Group::class;
        $ids = $this->owned($user, $input, $model);

        $bouquet = Bouquet::query()->where('user_id', $user->id)->find($options['bouquet']);
        if (! $bouquet || ! $bouquet->playlist_id) {
            return ['status' => 'not_found'];
        }

        $records = $model::query()->whereKey($ids)->get()->sortBy(fn ($record): int|false => array_search($record->id, $ids))->values();
        $playlistIds = $records->pluck('playlist_id')->unique();
        if ($playlistIds->count() !== 1 || (int) $playlistIds->first() !== $bouquet->playlist_id) {
            return ['status' => 'mismatch'];
        }

        $key = match ($options['type']) {
            'vod' => 'selected_vod_groups',
            'category' => 'selected_categories',
            default => 'selected_groups',
        };

        $names = $records
            ->map(fn ($record) => $record->name_internal ?? $record->name)
            ->filter()
            ->unique()
            ->values();

        $selections = $bouquet->group_selections ?? [];
        $current = $selections[$key] ?? [];
        $updated = array_values(array_unique(array_merge($current, $names->all())));
        $added = count($updated) - count($current);
        $selections[$key] = $updated;
        $bouquet->update(['group_selections' => $selections]);

        return ['status' => 'added', 'added' => $added, 'existing' => $names->count() - $added];
    }
}
