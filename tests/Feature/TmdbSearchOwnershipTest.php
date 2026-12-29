<?php

use App\Livewire\TmdbSearch;
use App\Models\Channel;
use App\Models\Series;
use App\Models\User;
use App\Services\TmdbService;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Livewire\Livewire;

uses(RefreshDatabase::class);

beforeEach(function () {
    Bus::fake();
    $this->mock(TmdbService::class, function ($mock) {
        $ids = ['tmdb_id' => 42, 'tvdb_id' => 43, 'imdb_id' => 'tt44', 'name' => 'Show', 'title' => 'Film'];
        $mock->shouldReceive('applyTvSeriesSelection')->andReturn($ids);
        $mock->shouldReceive('applyMovieSelection')->andReturn($ids);
    });
    $this->owner = User::factory()->create();
    $this->series = Series::factory()->for($this->owner)->create(['tmdb_id' => null]);
    $this->vod = Channel::factory()->for($this->owner)->create(['is_vod' => true, 'info' => []]);
    $this->apply = fn () => collect([['tv', 'series', $this->series], ['movie', 'vod', $this->vod]])
        ->each(fn (array $case) => Livewire::test(TmdbSearch::class)
            ->set('searchType', $case[0])
            ->set('recordType', $case[1])
            ->set('recordId', $case[2]->id)
            ->call('selectResult', 42));
});

it('applies TMDB IDs to the user\'s own records', function () {
    $this->actingAs($this->owner);
    ($this->apply)();

    expect((int) $this->series->fresh()->tmdb_id)->toBe(42)
        ->and($this->vod->fresh()->info['tmdb_id'])->toBe(42);
});

it('leaves another user\'s records alone', function (bool $signedIn) {
    if ($signedIn) {
        $this->actingAs(User::factory()->create());
    }
    ($this->apply)();

    expect($this->series->fresh()->tmdb_id)->toBeNull()
        ->and($this->vod->fresh()->info)->not->toHaveKey('tmdb_id');
})->with(['signed in' => true, 'signed out' => false]);
