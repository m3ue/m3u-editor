<?php

namespace App\Panel\Series;

use App\Models\Series;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Validator;

/**
 * The Series table's column bulk actions (enable, poster URL): one column of `values` set on
 * every selected series, 100 ids at a time. An empty poster URL clears it.
 */
class UpdateSeries extends PanelAction
{
    public const PATH = 'series/update';

    /**
     * The columns a bulk update may set, and the rules for each one's value.
     *
     * @var array<string, list<string>>
     */
    public const COLUMNS = [
        'enabled' => ['required', 'boolean'],
        'cover' => ['nullable', 'string'],
    ];

    /**
     * @param  array<string, mixed>  $input
     * @return array{updated: int}
     */
    public function handle(User $user, array $input): array
    {
        $rules = ['values' => ['required', 'array:'.implode(',', array_keys(self::COLUMNS)), 'size:1']];
        foreach (self::COLUMNS as $column => $columnRules) {
            $rules["values.{$column}"] = ['sometimes', ...$columnRules];
        }
        $options = Validator::make($input, $rules)->validate();
        $ids = $this->owned($user, $input, Series::class);

        $column = array_key_first($options['values']);
        $value = $options['values'][$column];
        $value = $column === 'cover' ? (empty($value) ? null : $value) : (bool) $value;

        $updated = 0;
        foreach (array_chunk($ids, 100) as $chunk) {
            $updated += Series::query()->whereKey($chunk)->update([$column => $value]);
        }

        return ['updated' => $updated];
    }
}
