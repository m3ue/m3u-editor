<?php

/**
 * A provider's series category rename, carried into the playlist's selections, bouquets and
 * aliases by the editor-side steps of an Xtream import (PlaylistImportDeferred). Syncing the
 * source categories themselves is the Rust worker's import (the import parity suites).
 */

use App\Jobs\RustWorker\PlaylistImportDeferred;
use App\Models\Bouquet;
use App\Models\Playlist;
use App\Models\PlaylistAlias;
use App\Models\User;
use Illuminate\Support\Str;

beforeEach(function () {
    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create([
        'import_prefs' => ['selected_categories' => ['Comedy']],
    ]));
});

it('carries a provider rename into selections, bouquets and aliases', function () {
    $bouquet = Bouquet::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'group_selections' => ['selected_categories' => ['Comedy', 'Drama']],
    ]);
    $alias = PlaylistAlias::create([
        'name' => 'Alias',
        'uuid' => Str::uuid()->toString(),
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'xtream_config' => null,
        'group_filter' => ['selected_categories' => ['Comedy']],
    ]);

    // What the worker reports for the renamed category, applied as PlaylistImportDeferred does
    PlaylistImportDeferred::apply($this->playlist, [
        'import_prefs' => ['selected_categories' => ['Stand-up']],
        'renames' => [['series', [['Comedy', 'Stand-up']]]],
    ]);

    expect($this->playlist->fresh()->import_prefs['selected_categories'])->toBe(['Stand-up'])
        ->and($bouquet->fresh()->group_selections['selected_categories'])->toBe(['Stand-up', 'Drama'])
        ->and($alias->fresh()->group_filter['selected_categories'])->toBe(['Stand-up']);
});
