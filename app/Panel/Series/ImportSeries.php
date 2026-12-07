<?php

namespace App\Panel\Series;

use App\Jobs\SyncXtreamSeries;
use App\Models\Playlist;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Validator;

/**
 * Add Series: import series of an Xtream playlist's provider category (the chosen `series`, or
 * all of them with `import_all`), with their episodes and metadata, in the background.
 */
class ImportSeries extends QueuedPanelAction
{
    public const PATH = 'series/import';

    protected function validated(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'playlist' => ['required', 'integer'],
            'category' => ['required', 'integer'],
            'category_name' => ['required', 'string'],
            'series' => ['nullable', 'array'],
            'import_all' => ['sometimes', 'boolean'],
        ])->validate();
        $this->authorizedOne($user, $options['playlist'], Playlist::class);

        return $options;
    }

    public function queue(User $user, array $input): void
    {
        Bus::dispatch(new SyncXtreamSeries(
            playlist: (int) $input['playlist'],
            catId: (int) $input['category'],
            catName: $input['category_name'],
            series: $input['series'] ?? [],
            importAll: (bool) ($input['import_all'] ?? false),
        ));
    }
}
