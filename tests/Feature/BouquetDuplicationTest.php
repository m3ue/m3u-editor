<?php

use App\Jobs\DuplicateCustomPlaylist;
use App\Models\Bouquet;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\PlaylistAlias;
use App\Models\Series;
use App\Models\User;
use App\Services\RustWorker;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Http;

beforeEach(function () {
    Http::preventStrayRequests();
    $this->user = User::factory()->create();
});

it('DuplicateCustomPlaylist copies bouquets without alias attachments', function () {
    $custom = CustomPlaylist::create(['name' => 'CP', 'user_id' => $this->user->id, 'id_channel_by' => 'stream_id']);
    $bouquet = Bouquet::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => null,
        'custom_playlist_id' => $custom->id,
        'group_selections' => ['selected_groups' => ['My Group']],
    ]);
    $alias = PlaylistAlias::create([
        'name' => 'A', 'uuid' => fake()->uuid(), 'user_id' => $this->user->id,
        'playlist_id' => null, 'custom_playlist_id' => $custom->id, 'xtream_config' => null,
    ]);
    $alias->bouquets()->attach($bouquet);

    // The copy and its bouquets are made here; the Rust worker copies the channel and series links
    $worker = Mockery::mock(RustWorker::class);
    $worker->shouldReceive('push')->once()->with('custom-playlist.duplicate-items', Mockery::any())->andReturn('id');
    app()->instance(RustWorker::class, $worker);

    (new DuplicateCustomPlaylist($custom, name: 'CP Copy'))->handle();

    $copy = CustomPlaylist::where('name', 'CP Copy')->firstOrFail();
    $copiedBouquet = Bouquet::where('custom_playlist_id', $copy->id)->firstOrFail();

    expect($copiedBouquet->group_selections)->toBe(['selected_groups' => ['My Group']])
        ->and($copiedBouquet->playlist_id)->toBeNull()
        ->and(DB::table('bouquet_playlist_alias')->where('bouquet_id', $copiedBouquet->id)->count())->toBe(0)
        // Source attachments and selections untouched.
        ->and($alias->bouquets()->count())->toBe(1)
        ->and($bouquet->refresh()->custom_playlist_id)->toBe($custom->id);
});
