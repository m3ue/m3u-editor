<?php

use App\Jobs\CategoryFindAndReplace;
use App\Jobs\GroupFindAndReplace;
use App\Jobs\SeriesFindAndReplace;
use App\Models\Category;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\User;
use Illuminate\Support\Facades\Bus;

beforeEach(function () {
    Bus::fake();
    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->create();
    $this->category = Category::factory()->for($this->user)->for($this->playlist)->create();
});

function makeSeriesForFindReplace(object $testCase, string $plot): Series
{
    return Series::factory()
        ->for($testCase->user)
        ->for($testCase->playlist)
        ->for($testCase->category)
        ->create(['plot' => $plot]);
}

it('clears the column when the regex replacement is empty (issue #1861)', function () {
    $series = makeSeriesForFindReplace($this, 'An English synopsis.');
    $control = makeSeriesForFindReplace($this, 'Untouched plot');

    (new SeriesFindAndReplace(
        user_id: $this->user->id,
        use_regex: true,
        column: 'plot',
        find_replace: '^An English.*$',
        replace_with: '',
        playlist_id: $this->playlist->id,
        silent: true,
    ))->handle();

    expect($series->fresh()->plot)->toBe('')
        ->and($control->fresh()->plot)->toBe('Untouched plot');
});

it('persists a series replacement that is the literal string "0" (issue #1861)', function () {
    $series = makeSeriesForFindReplace($this, 'MATCH');

    (new SeriesFindAndReplace(
        user_id: $this->user->id,
        use_regex: false,
        column: 'plot',
        find_replace: 'MATCH',
        replace_with: '0',
        series_ids: [$series->id],
        silent: true,
    ))->handle();

    expect($series->fresh()->plot)->toBe('0');
});

it('still persists a nonempty series replacement (positive control)', function () {
    $series = makeSeriesForFindReplace($this, 'MATCH here');

    (new SeriesFindAndReplace(
        user_id: $this->user->id,
        use_regex: false,
        column: 'plot',
        find_replace: 'MATCH',
        replace_with: 'REPLACED',
        series_ids: [$series->id],
        silent: true,
    ))->handle();

    expect($series->fresh()->plot)->toBe('REPLACED here');
});

it('persists a literal "0" group name but never blanks it out', function () {
    $zeroGroup = Group::factory()->for($this->user)->for($this->playlist)->create(['name' => 'ZERO']);
    $blankGroup = Group::factory()->for($this->user)->for($this->playlist)->create(['name' => 'BLANK']);

    (new GroupFindAndReplace(
        user_id: $this->user->id,
        use_regex: false,
        find_replace: 'ZERO',
        replace_with: '0',
        playlist_id: $this->playlist->id,
        silent: true,
    ))->handle();

    (new GroupFindAndReplace(
        user_id: $this->user->id,
        use_regex: false,
        find_replace: 'BLANK',
        replace_with: '',
        playlist_id: $this->playlist->id,
        silent: true,
    ))->handle();

    expect($zeroGroup->fresh()->name)->toBe('0')
        ->and($blankGroup->fresh()->name)->toBe('BLANK');
});

it('persists a literal "0" category name but never blanks it out', function () {
    $zeroCategory = Category::factory()->for($this->user)->for($this->playlist)->create(['name' => 'ZERO']);
    $blankCategory = Category::factory()->for($this->user)->for($this->playlist)->create(['name' => 'BLANK']);

    (new CategoryFindAndReplace(
        user_id: $this->user->id,
        use_regex: false,
        find_replace: 'ZERO',
        replace_with: '0',
        playlist_id: $this->playlist->id,
        silent: true,
    ))->handle();

    (new CategoryFindAndReplace(
        user_id: $this->user->id,
        use_regex: false,
        find_replace: 'BLANK',
        replace_with: '',
        playlist_id: $this->playlist->id,
        silent: true,
    ))->handle();

    expect($zeroCategory->fresh()->name)->toBe('0')
        ->and($blankCategory->fresh()->name)->toBe('BLANK');
});
