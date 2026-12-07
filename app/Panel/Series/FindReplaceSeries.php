<?php

namespace App\Panel\Series;

use App\Jobs\SeriesFindAndReplace;
use App\Models\Series;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Validator;
use Illuminate\Validation\Rule;

/**
 * Find & Replace (series): in the selected series (`ids`), one series (`series_id`), or all
 * the user's (`all_series`), in the background.
 */
class FindReplaceSeries extends QueuedPanelAction
{
    public const PATH = 'series/find-replace';

    protected function validated(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'column' => ['required', Rule::in(['name', 'genre', 'plot'])],
            'use_regex' => ['sometimes', 'boolean'],
            'find_replace' => ['required', 'string'],
            'replace_with' => ['nullable', 'string'],
            'all_series' => ['sometimes', 'boolean'],
            'series_id' => [
                Rule::requiredIf(! array_key_exists('ids', $input) && ! ($input['all_series'] ?? false)),
                'nullable',
                'integer',
            ],
        ])->validate();
        if (array_key_exists('ids', $input)) {
            return [...$options, 'ids' => $this->owned($user, $input, Series::class)];
        }
        if (! ($options['all_series'] ?? false)) {
            $this->authorizedOne($user, $options['series_id'], Series::class);
        }

        return $options;
    }

    public function queue(User $user, array $input): void
    {
        Bus::dispatch(new SeriesFindAndReplace(
            user_id: $user->id,
            use_regex: (bool) ($input['use_regex'] ?? true),
            column: $input['column'],
            find_replace: $input['find_replace'],
            replace_with: $input['replace_with'] ?? '',
            all_series: (bool) ($input['all_series'] ?? false),
            series_id: isset($input['series_id']) ? (int) $input['series_id'] : null,
            series_ids: isset($input['ids']) ? array_map(intval(...), $input['ids']) : null,
        ));
    }
}
