<?php

declare(strict_types=1);

use App\Enums\DvrSeriesMode;
use App\Models\DvrSetting;
use App\Models\Playlist;
use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Queue;

uses(RefreshDatabase::class);

beforeEach(function () {
    Queue::fake();
    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->create();
    $this->dvrSetting = DvrSetting::factory()->enabled()->for($this->playlist)->for($this->user)->create();
});

// --- DvrSetting model casts ---

it('casts default_series_mode to DvrSeriesMode::UniqueSe by default from factory', function () {
    $setting = DvrSetting::factory()->for($this->playlist)->for($this->user)->make();

    expect($setting->default_series_mode)->toBeInstanceOf(DvrSeriesMode::class)
        ->and($setting->default_series_mode)->toBe(DvrSeriesMode::UniqueSe);
});

it('default_series_keep_last is null by default', function () {
    $setting = DvrSetting::factory()->for($this->playlist)->for($this->user)->make();

    expect($setting->default_series_keep_last)->toBeNull();
});

it('casts non-null default_series_keep_last to integer', function () {
    $setting = DvrSetting::factory()
        ->for($this->playlist)
        ->for($this->user)
        ->create(['default_series_keep_last' => 5]);

    expect($setting->default_series_keep_last)->toBeInt()
        ->and($setting->default_series_keep_last)->toBe(5);
});
