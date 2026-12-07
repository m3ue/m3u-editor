<?php

namespace App\Panel\Groups;

use App\Jobs\SyncPlexDvrJob;
use App\Models\Group;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Validator;

/**
 * Enable or disable the selected groups, or save the stream profile their future channels
 * inherit: `values` holds the one column to set. Groups change only where they differ (the
 * Filament actions saved them one by one), and enabling or disabling a live group resyncs
 * the Plex DVR.
 */
class UpdateGroups extends PanelAction
{
    public const PATH = 'groups/update';

    /**
     * The columns the action sets, with their rules.
     */
    public const COLUMNS = [
        'enabled' => ['required', 'boolean'],
        'stream_profile_id' => ['nullable', 'integer'],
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
        $ids = $this->owned($user, $input, Group::class);

        $column = array_key_first($options['values']);
        $value = $column === 'enabled' ? (bool) $options['values'][$column] : $options['values'][$column];
        $value = $column === 'stream_profile_id' && $value !== null ? (int) $value : $value;

        $updated = 0;
        foreach (array_chunk($ids, 100) as $chunk) {
            $updated += Group::query()
                ->whereKey($chunk)
                ->where(fn ($query) => $value === null
                    ? $query->whereNotNull($column)
                    : $query->where($column, '!=', $value)->orWhereNull($column))
                ->update([$column => $value]);
        }

        if ($column === 'enabled' && Group::query()->whereKey($ids)->where('type', 'live')->exists()) {
            SyncPlexDvrJob::dispatchIfConfigured(trigger: $value ? 'group_bulk_enable_groups' : 'group_bulk_disable_groups');
        }

        return ['updated' => $updated];
    }
}
