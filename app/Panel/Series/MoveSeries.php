<?php

namespace App\Panel\Series;

use App\Models\Category;
use App\Models\Series;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Validator;
use Illuminate\Validation\ValidationException;

/**
 * Move Series to Category: the selected series of the category's playlist join it, 100 ids
 * at a time, only those not already in it changing. Series of other playlists are skipped,
 * and named so the panel can warn about each.
 */
class MoveSeries extends PanelAction
{
    public const PATH = 'series/move';

    /**
     * @param  array<string, mixed>  $input
     * @return array{category: string|null, moved: int, skipped: list<string>}
     */
    public function handle(User $user, array $input): array
    {
        $options = Validator::make($input, ['category_id' => ['required', 'integer']])->validate();
        $ids = $this->owned($user, $input, Series::class);
        $category = $this->authorizedOne($user, $options['category_id'], Category::class);
        if ($category->is_merged) {
            throw ValidationException::withMessages([
                'category_id' => __('Series cannot be assigned to a merged category; assign them to one of its child categories instead.'),
            ]);
        }

        $moved = 0;
        $skipped = [];
        foreach (array_chunk($ids, 100) as $chunk) {
            array_push($skipped, ...Series::query()
                ->whereKey($chunk)
                ->where(fn ($query) => $query->where('playlist_id', '!=', $category->playlist_id)->orWhereNull('playlist_id'))
                ->orderBy('id')
                ->pluck('name')
                ->map(fn (?string $name): string => (string) $name)
                ->all());
            $moved += Series::query()
                ->whereKey($chunk)
                ->where('playlist_id', $category->playlist_id)
                ->where(fn ($query) => $query->where('category_id', '!=', $category->id)->orWhereNull('category_id'))
                ->update(['category_id' => $category->id]);
        }

        return ['category' => $category->name, 'moved' => $moved, 'skipped' => $skipped];
    }
}
