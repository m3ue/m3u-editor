<?php

namespace App\Panel\Categories;

use App\Models\Category;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Validator;

/**
 * Enable or disable the selected categories. They change only where they differ (the
 * Filament actions saved them one by one).
 */
class UpdateCategories extends PanelAction
{
    public const PATH = 'categories/update';

    /**
     * @param  array<string, mixed>  $input
     * @return array{updated: int}
     */
    public function handle(User $user, array $input): array
    {
        $enabled = (bool) Validator::make($input, ['enabled' => ['required', 'boolean']])->validate()['enabled'];
        $ids = $this->owned($user, $input, Category::class);

        $updated = 0;
        foreach (array_chunk($ids, 100) as $chunk) {
            $updated += Category::query()
                ->whereKey($chunk)
                ->where(fn ($query) => $query->where('enabled', '!=', $enabled)->orWhereNull('enabled'))
                ->update(['enabled' => $enabled]);
        }

        return ['updated' => $updated];
    }
}
