<?php

/**
 * The Groups, Categories and TMDB reclassify panel actions (App\Panel\Groups\...,
 * App\Panel\Categories\..., App\Panel\Tmdb\ReclassifyTmdbGenres), run in-process as the SQLite
 * tests do: the Rust app serves the same contract (rust-worker/src/http/panel/{groups,
 * categories,tmdb}.rs), held to it by the http parity suite.
 */

use App\Filament\Resources\Categories\CategoryResource;
use App\Filament\Resources\Groups\GroupResource;
use App\Jobs\CategoryFindAndReplace;
use App\Jobs\CategoryFindAndReplaceReset;
use App\Jobs\GroupFindAndReplace;
use App\Jobs\GroupFindAndReplaceReset;
use App\Jobs\ProcessM3uImportSeriesEpisodes;
use App\Jobs\SyncSeriesStrmFiles;
use App\Models\Bouquet;
use App\Models\Category;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\StreamProfile;
use App\Models\User;
use App\Panel\Bouquets\AddGroupsToBouquet;
use App\Panel\Categories\FindReplaceCategories;
use App\Panel\Categories\ResetCategoryFindReplace;
use App\Panel\Categories\UpdateCategories;
use App\Panel\CustomPlaylists\AddGroupsToCustomPlaylist;
use App\Panel\Groups\FindReplaceGroups;
use App\Panel\Groups\RecountGroups;
use App\Panel\Groups\ResetGroupFindReplace;
use App\Panel\Groups\SetGroupChannelsEnabled;
use App\Panel\Groups\SortGroups;
use App\Panel\Groups\UpdateGroups;
use App\Panel\Merged\SyncMergedChildren;
use App\Panel\Tmdb\ReclassifyTmdbGenres;
use App\Services\RustWorker;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Auth\Access\AuthorizationException;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Notification;
use Illuminate\Validation\ValidationException;
use Symfony\Component\HttpKernel\Exception\HttpException;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();
    $this->user = User::factory()->create();
    $this->actingAs($this->user);
    $this->playlist = Playlist::factory()->for($this->user)->createQuietly();
    $this->group = Group::factory()->for($this->user)->for($this->playlist)->createQuietly(['name' => 'News', 'type' => 'live', 'enabled' => true]);
    $this->channels = collect(['Charlie', 'alpha', 'Bravo'])->map(fn (string $title, int $index) => Channel::factory()
        ->for($this->user)->for($this->playlist)->for($this->group)
        ->createQuietly(['title' => $title, 'group' => 'News', 'enabled' => true, 'is_vod' => false, 'sort' => 5, 'channel' => 10 + $index]));
    $this->channelIds = $this->channels->pluck('id')->all();
    $this->category = Category::factory()->for($this->user)->for($this->playlist)->createQuietly(['enabled' => true]);
});

it('sets enabled or the stream profile on the selected groups where they differ', function () {
    $other = Group::factory()->for($this->user)->for($this->playlist)->createQuietly(['type' => 'live', 'enabled' => false]);
    $profile = StreamProfile::factory()->for($this->user)->createQuietly();
    $ids = [$this->group->id, $other->id];

    expect(UpdateGroups::run(['ids' => $ids, 'values' => ['enabled' => false]], $this->user))->toBe(['updated' => 1])
        ->and(Group::query()->whereKey($ids)->where('enabled', true)->count())->toBe(0)
        ->and(UpdateGroups::run(['ids' => $ids, 'values' => ['stream_profile_id' => $profile->id]], $this->user))->toBe(['updated' => 2])
        ->and(UpdateGroups::run(['ids' => $ids, 'values' => ['stream_profile_id' => null]], $this->user))->toBe(['updated' => 2])
        ->and(fn () => UpdateGroups::run(['ids' => $ids, 'values' => ['name' => 'x']], $this->user))->toThrow(ValidationException::class)
        ->and(fn () => UpdateGroups::run(['ids' => [Group::factory()->createQuietly()->id], 'values' => ['enabled' => true]], $this->user))
        ->toThrow(HttpException::class, 'This action is unauthorized.');
});

it('enables or disables the channels of the selected groups', function () {
    expect(SetGroupChannelsEnabled::run(['ids' => [$this->group->id], 'enabled' => false], $this->user))->toBe(['groups' => 1])
        ->and(Channel::query()->where('group_id', $this->group->id)->where('enabled', true)->count())->toBe(0)
        ->and(SetGroupChannelsEnabled::run(['ids' => [$this->group->id], 'enabled' => true], $this->user))->toBe(['groups' => 1])
        ->and(Channel::query()->where('group_id', $this->group->id)->where('enabled', false)->count())->toBe(0)
        ->and(fn () => SetGroupChannelsEnabled::run(['ids' => [Group::factory()->createQuietly()->id], 'enabled' => true], $this->user))
        ->toThrow(AuthorizationException::class);
});

it('renumbers the selected groups\' channels in sort order, then by id when the sort ties', function () {
    expect(RecountGroups::run(['ids' => [$this->group->id], 'start' => 100], $this->user))->toBe(['groups' => 1])
        ->and(Channel::query()->whereKey($this->channelIds)->orderBy('id')->pluck('channel')->all())->toBe([100, 101, 102])
        ->and(fn () => RecountGroups::run(['ids' => [$this->group->id]], $this->user))->toThrow(ValidationException::class);
});

it('sorts the selected groups\' channels by a whitelisted column', function () {
    expect(SortGroups::run(['ids' => [$this->group->id], 'column' => 'title', 'sort' => 'DESC'], $this->user))->toBe(['sorted' => [$this->group->id]])
        ->and(Channel::query()->where('group_id', $this->group->id)->orderBy('sort')->pluck('title')->all())->toBe(['Charlie', 'Bravo', 'alpha'])
        ->and(fn () => SortGroups::run(['ids' => [$this->group->id], 'column' => 'url', 'sort' => 'ASC'], $this->user))->toThrow(ValidationException::class);
});

it('queues group find and replace, and its reset, for the selected groups or a playlist\'s groups of one type', function () {
    FindReplaceGroups::run(['type' => 'live', 'ids' => [$this->group->id], 'find_replace' => 'News', 'replace_with' => 'Headlines'], $this->user);
    FindReplaceGroups::run(['type' => 'vod', 'playlist_id' => $this->playlist->id, 'use_regex' => false, 'find_replace' => 'a'], $this->user);
    ResetGroupFindReplace::run(['type' => 'live', 'all_playlists' => true], $this->user);

    Bus::assertDispatched(GroupFindAndReplace::class, fn (GroupFindAndReplace $job): bool => $job->groups?->modelKeys() === [$this->group->id]
        && $job->group_type === null && $job->replace_with === 'Headlines');
    Bus::assertDispatched(GroupFindAndReplace::class, fn (GroupFindAndReplace $job): bool => $job->groups === null
        && $job->playlist_id === $this->playlist->id && $job->group_type === 'vod' && $job->use_regex === false);
    Bus::assertDispatched(GroupFindAndReplaceReset::class, fn (GroupFindAndReplaceReset $job): bool => $job->playlist_id === null && $job->group_type === 'live');

    expect(fn () => FindReplaceGroups::run(['ids' => [$this->group->id], 'find_replace' => 'x'], $this->user))->toThrow(ValidationException::class)
        ->and(fn () => ResetGroupFindReplace::run(['type' => 'live', 'playlist_id' => Playlist::factory()->createQuietly()->id], $this->user))
        ->toThrow(AuthorizationException::class);
});

it('enables or disables the selected categories and queues their find and replace', function () {
    expect(UpdateCategories::run(['ids' => [$this->category->id], 'enabled' => false], $this->user))->toBe(['updated' => 1])
        ->and(UpdateCategories::run(['ids' => [$this->category->id], 'enabled' => false], $this->user))->toBe(['updated' => 0])
        ->and((bool) $this->category->fresh()->enabled)->toBeFalse();

    FindReplaceCategories::run(['ids' => [$this->category->id], 'find_replace' => 'Kids'], $this->user);
    ResetCategoryFindReplace::run(['playlist_id' => $this->playlist->id], $this->user);

    Bus::assertDispatched(CategoryFindAndReplace::class, fn (CategoryFindAndReplace $job): bool => $job->categories?->modelKeys() === [$this->category->id]);
    Bus::assertDispatched(CategoryFindAndReplaceReset::class, fn (CategoryFindAndReplaceReset $job): bool => $job->categories === null && $job->playlist_id === $this->playlist->id);

    expect(fn () => UpdateCategories::run(['ids' => [Category::factory()->createQuietly()->id], 'enabled' => true], $this->user))
        ->toThrow(HttpException::class, 'This action is unauthorized.');
});

it('reclassifies a playlist\'s groups or categories in the background and tells its user', function () {
    Notification::fake();

    ReclassifyTmdbGenres::run(['type' => 'vod', 'playlist_id' => $this->playlist->id], $this->user);
    ReclassifyTmdbGenres::run(['type' => 'series', 'playlist_id' => $this->playlist->id], $this->user);

    expect(Notification::sent($this->user, DatabaseNotification::class)->map(fn (DatabaseNotification $sent): mixed => $sent->data['title'])->all())
        ->toBe(['Groups Reclassified', 'Categories Reclassified'])
        ->and(fn () => ReclassifyTmdbGenres::run(['type' => 'vod', 'playlist_id' => Playlist::factory()->createQuietly()->id], $this->user))
        ->toThrow(AuthorizationException::class)
        ->and(fn () => ReclassifyTmdbGenres::run(['type' => 'live', 'playlist_id' => $this->playlist->id], $this->user))
        ->toThrow(ValidationException::class);
});

it('moves group channels and sets their stream profile through the channel actions, skipping other playlists', function () {
    $target = Group::factory()->for($this->user)->for($this->playlist)->createQuietly(['name' => 'Sports', 'type' => 'live']);
    $elsewhere = Group::factory()->for($this->user)->for(Playlist::factory()->for($this->user))->createQuietly(['type' => 'live']);
    $profile = StreamProfile::factory()->for($this->user)->createQuietly();
    $this->channels[0]->update(['stream_profile_id' => $profile->id]);

    GroupResource::moveChannels(new Collection([$this->group, $elsewhere]), $target->id);

    expect(Channel::query()->whereKey($this->channelIds)->pluck('group_id')->unique()->all())->toBe([$target->id])
        ->and(Channel::query()->whereKey($this->channelIds)->pluck('group')->unique()->all())->toBe(['Sports'])
        ->and(GroupResource::setStreamProfile(new Collection([$target]), ['stream_profile_id' => $profile->id, 'apply_to_new_channels' => true], vod: false))->toBe(2)
        ->and($target->fresh()->stream_profile_id)->toBe($profile->id);
});

it('moves, toggles, processes and syncs a category\'s series through the series actions', function () {
    $target = Category::factory()->for($this->user)->for($this->playlist)->createQuietly();
    $series = Series::factory()->for($this->user)->for($this->playlist)->for($this->category)->count(2)->createQuietly(['enabled' => true]);
    $series[1]->update(['enabled' => false]);

    CategoryResource::processSeries(new Collection([$this->category]));
    CategoryResource::syncSeries(new Collection([$this->category]));
    CategoryResource::moveSeries(new Collection([$this->category]), $target->id);
    CategoryResource::setSeriesEnabled(new Collection([$target]), true);

    Bus::assertDispatched(ProcessM3uImportSeriesEpisodes::class, fn (ProcessM3uImportSeriesEpisodes $job): bool => $job->seriesIds === [$series[0]->id]);
    Bus::assertDispatched(SyncSeriesStrmFiles::class, fn (SyncSeriesStrmFiles $job): bool => $job->series_ids === [$series[0]->id]);

    expect(Series::query()->whereKey($series->modelKeys())->pluck('category_id')->unique()->all())->toBe([$target->id])
        ->and(Series::query()->whereKey($series->modelKeys())->where('enabled', false)->count())->toBe(0);
});

it('merges only the eligible groups or categories into a merged one, releasing the rest when asked', function () {
    $merged = Group::factory()->for($this->user)->for($this->playlist)->createQuietly(['name' => 'All News', 'type' => 'live', 'is_merged' => true]);
    $child = Group::factory()->for($this->user)->for($this->playlist)->createQuietly(['type' => 'live', 'parent_id' => $merged->id]);
    $vod = Group::factory()->for($this->user)->for($this->playlist)->createQuietly(['type' => 'vod']);
    $elsewhere = Group::factory()->for($this->user)->for(Playlist::factory()->for($this->user))->createQuietly(['type' => 'live']);
    $children = [$this->group->id, $vod->id, $elsewhere->id];

    expect(SyncMergedChildren::run(['kind' => 'group', 'merged_id' => $merged->id, 'children' => $children, 'detach_missing' => false], $this->user))
        ->toBe(['count' => 2, 'name' => 'All News'])
        ->and(SyncMergedChildren::run(['kind' => 'group', 'merged_id' => $merged->id, 'children' => $children], $this->user)['count'])->toBe(1)
        ->and($child->fresh()->parent_id)->toBeNull()
        ->and(SyncMergedChildren::run(['kind' => 'group', 'merged_id' => $this->group->id, 'children' => []], $this->user)['count'])->toBe(0)
        ->and(fn () => SyncMergedChildren::run(['kind' => 'group', 'merged_id' => Group::factory()->createQuietly()->id, 'children' => []], $this->user))
        ->toThrow(AuthorizationException::class);

    $mergedCategory = Category::factory()->for($this->user)->for($this->playlist)->createQuietly(['is_merged' => true]);

    expect(SyncMergedChildren::run(['kind' => 'category', 'merged_id' => $mergedCategory->id, 'children' => [$this->category->id]], $this->user)['count'])->toBe(1)
        ->and($this->category->fresh()->parent_id)->toBe($mergedCategory->id);
});

it('adds the groups\' stable names to a bouquet on their playlist, once each', function () {
    $bouquet = Bouquet::factory()->create(['user_id' => $this->user->id, 'playlist_id' => $this->playlist->id, 'group_selections' => ['selected_groups' => ['News']]]);
    $sports = Group::factory()->for($this->user)->for($this->playlist)->createQuietly(['name' => 'Sports', 'name_internal' => null, 'type' => 'live']);
    $this->group->update(['name_internal' => 'News']);
    $elsewhere = Group::factory()->for($this->user)->for(Playlist::factory()->for($this->user))->createQuietly(['type' => 'live']);
    $stranger = User::factory()->create();
    $foreign = Bouquet::factory()->create(['user_id' => $stranger->id, 'playlist_id' => Playlist::factory()->for($stranger)->createQuietly()->id]);

    expect(AddGroupsToBouquet::run(['bouquet' => $bouquet->id, 'type' => 'live', 'ids' => [$sports->id, $this->group->id]], $this->user))
        ->toBe(['status' => 'added', 'added' => 1, 'existing' => 1])
        ->and($bouquet->fresh()->group_selections)->toBe(['selected_groups' => ['News', 'Sports']])
        ->and(AddGroupsToBouquet::run(['bouquet' => $bouquet->id, 'type' => 'live', 'ids' => [$sports->id, $elsewhere->id]], $this->user))->toBe(['status' => 'mismatch'])
        ->and(AddGroupsToBouquet::run(['bouquet' => $foreign->id, 'type' => 'live', 'ids' => [$sports->id]], $this->user))->toBe(['status' => 'not_found'])
        ->and(fn () => AddGroupsToBouquet::run(['bouquet' => $bouquet->id, 'type' => 'category', 'ids' => [$sports->id]], $this->user))
        ->toThrow(HttpException::class);
});

it('queues adding whole groups or categories to the user\'s custom playlist', function () {
    $custom = CustomPlaylist::factory()->for($this->user)->createQuietly();

    AddGroupsToCustomPlaylist::run(['type' => 'channel', 'ids' => [$this->group->id], 'playlist' => $custom->id, 'mode' => 'original'], $this->user);

    expect(app(RustWorker::class)->customPlaylistEdits())->toBe([['operation' => 'add-groups', 'request' => [
        'user_id' => $this->user->id, 'custom_playlist_id' => $custom->id, 'ids' => [$this->group->id], 'data' => ['playlist' => $custom->id, 'mode' => 'original'], 'type' => 'channel',
    ]]]);

    expect(fn () => AddGroupsToCustomPlaylist::run(['type' => 'series', 'ids' => [999999999], 'playlist' => $custom->id], $this->user))
        ->toThrow(HttpException::class)
        ->and(fn () => AddGroupsToCustomPlaylist::run(['type' => 'channel', 'ids' => [$this->group->id], 'playlist' => CustomPlaylist::factory()->createQuietly()->id], $this->user))
        ->toThrow(AuthorizationException::class);
});
