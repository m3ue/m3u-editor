<?php

namespace App\Panel\Categories;

use App\Jobs\CategoryFindAndReplace;
use App\Models\Category;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Validator;

/**
 * Find & Replace on category names: the selected categories (`ids`), or those of one
 * playlist (`playlist_id`) or all the user's (`all_playlists`), in the background.
 */
class FindReplaceCategories extends QueuedPanelAction
{
    public const PATH = 'categories/find-replace';

    protected function validated(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'use_regex' => ['sometimes', 'boolean'],
            'find_replace' => ['required', 'string'],
            'replace_with' => ['sometimes', 'nullable', 'string'],
        ])->validate();

        return [...$options, ...$this->scope($user, $input, Category::class)];
    }

    public function queue(User $user, array $input): void
    {
        Bus::dispatch(new CategoryFindAndReplace(
            user_id: $user->id,
            use_regex: (bool) ($input['use_regex'] ?? true),
            find_replace: $input['find_replace'],
            replace_with: $input['replace_with'] ?? '',
            categories: isset($input['ids']) ? Category::query()->whereKey($input['ids'])->get() : null,
            playlist_id: isset($input['playlist_id']) ? (int) $input['playlist_id'] : null,
        ));
    }
}
