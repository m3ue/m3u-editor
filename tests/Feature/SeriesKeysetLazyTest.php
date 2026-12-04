<?php

declare(strict_types=1);

use App\Http\Controllers\PlaylistGenerateController;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;

uses(RefreshDatabase::class);

beforeEach(function () {
    Bus::fake();
});

it('streams series by sort and id, then the series without a sort', function () {
    $user = User::factory()->create();
    $playlist = Playlist::factory()->create(['user_id' => $user->id]);
    $make = fn (?int $sort) => Series::factory()->create([
        'user_id' => $user->id,
        'playlist_id' => $playlist->id,
        'enabled' => true,
        'sort' => $sort,
    ])->id;

    $unsortedFirst = $make(null);
    $third = $make(3);
    $firstTied = $make(1);
    $unsortedSecond = $make(null);
    $secondTied = $make(1);
    $unsortedThird = $make(null);
    $make(2);
    $second = Series::query()->where('sort', 2)->value('id');

    // A page size of 2 makes pages end on a NULL sort, which a single keyset can't page past
    $ids = PlaylistGenerateController::seriesKeysetLazy($playlist->series()->where('series.enabled', true), 2)
        ->map(fn (Series $series) => $series->id)
        ->all();

    expect($ids)->toBe([$firstTied, $secondTied, $second, $third, $unsortedFirst, $unsortedSecond, $unsortedThird]);
});
