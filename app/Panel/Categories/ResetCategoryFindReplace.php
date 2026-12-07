<?php

namespace App\Panel\Categories;

use App\Jobs\CategoryFindAndReplaceReset;
use App\Models\Category;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use Illuminate\Support\Facades\Bus;

/**
 * Find & Replace reset on category names: the selected categories (`ids`), or those of one
 * playlist (`playlist_id`) or all the user's (`all_playlists`), back to their imported names
 * in the background.
 */
class ResetCategoryFindReplace extends QueuedPanelAction
{
    public const PATH = 'categories/find-replace-reset';

    protected function validated(User $user, array $input): array
    {
        return $this->scope($user, $input, Category::class);
    }

    public function queue(User $user, array $input): void
    {
        Bus::dispatch(new CategoryFindAndReplaceReset(
            user_id: $user->id,
            categories: isset($input['ids']) ? Category::query()->whereKey($input['ids'])->get() : null,
            playlist_id: isset($input['playlist_id']) ? (int) $input['playlist_id'] : null,
        ));
    }
}
