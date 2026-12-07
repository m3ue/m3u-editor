<?php

namespace App\Panel\Episodes;

use App\Models\Episode;
use App\Models\Series;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Support\Facades\Validator;
use Illuminate\Validation\Rule;

/**
 * The Episodes bulk actions (enable, probing): one column of `values` set on the selected
 * episodes (`ids`) or every episode of the selected series (`series_ids`), 100 ids at a time.
 * Selected episodes change only where they differ (their Filament actions saved model by
 * model); probing is never enabled on AIOStreams-managed episodes.
 */
class UpdateEpisodes extends PanelAction
{
    public const PATH = 'episodes/update';

    /**
     * The columns a bulk update may set, and the rules for each one's value.
     *
     * @var array<string, list<string>>
     */
    public const COLUMNS = [
        'enabled' => ['required', 'boolean'],
        'probe_enabled' => ['required', 'boolean'],
    ];

    /**
     * @param  array<string, mixed>  $input
     * @return array{updated: int}
     */
    public function handle(User $user, array $input): array
    {
        $rules = [
            'values' => ['required', 'array:'.implode(',', array_keys(self::COLUMNS)), 'size:1'],
            'series_ids' => [Rule::requiredIf(! array_key_exists('ids', $input)), 'array', 'min:1'],
            'series_ids.*' => ['required', 'integer', 'distinct'],
        ];
        foreach (self::COLUMNS as $column => $columnRules) {
            $rules["values.{$column}"] = ['sometimes', ...$columnRules];
        }
        $options = Validator::make($input, $rules)->validate();
        $bySeries = ! array_key_exists('ids', $input);
        $ids = $bySeries
            ? $this->owned($user, ['ids' => $options['series_ids']], Series::class)
            : $this->owned($user, $input, Episode::class);

        $column = array_key_first($options['values']);
        $value = (bool) $options['values'][$column];

        $updated = 0;
        foreach (array_chunk($ids, 100) as $chunk) {
            $updated += Episode::query()
                ->when($bySeries, fn (Builder $query) => $query->whereIn('series_id', $chunk), fn (Builder $query) => $query->whereKey($chunk))
                ->when($column === 'probe_enabled' && $value, fn (Builder $query) => $query->notAioManaged())
                ->when(! $bySeries && ! ($column === 'probe_enabled' && $value), fn (Builder $query) => $query->where($column, '!=', $value))
                ->update([$column => $value]);
        }

        return ['updated' => $updated];
    }
}
