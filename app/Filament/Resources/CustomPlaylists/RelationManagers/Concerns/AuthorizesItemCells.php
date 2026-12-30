<?php

namespace App\Filament\Resources\CustomPlaylists\RelationManagers\Concerns;

use Filament\Support\Components\Attributes\Exposed;

trait AuthorizesItemCells
{
    /**
     * The editable cells write to the channel or series itself, which can belong to someone
     * other than the custom playlist's owner, so they follow its policy (GHSA-9rjv-m8rr-9qvm).
     */
    #[Exposed]
    public function updateTableColumnState(string $column, string $record, mixed $input): mixed
    {
        $item = $this->getTableRecord($record);

        if ($item && ! auth()->user()?->can('update', $item)) {
            return ['error' => __('filament-tables::table.columns.editable.unavailable')];
        }

        return parent::updateTableColumnState($column, $record, $input);
    }
}
