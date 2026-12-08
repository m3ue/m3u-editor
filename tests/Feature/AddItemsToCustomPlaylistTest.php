<?php

/**
 * AddItemsToCustomPlaylist resolves (and pre-creates) the tags the items need, then hands the
 * pivot and tag writes to the Rust worker in chunks. These tests check the chunks it builds;
 * the writes are the custom-playlist parity suite's, and the worker sends the notification once
 * they ran (rust-worker/src/custom_playlist/items.rs).
 */

use App\Jobs\AddItemsToCustomPlaylist;
use App\Models\Category;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\User;
use App\Services\RustWorker;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Database\Eloquent\Factories\Sequence;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Notification;
use Spatie\Tags\Tag;

uses(RefreshDatabase::class);

beforeEach(function () {
    Notification::fake();

    $this->user = User::factory()->create();
    // Fixture only: created quietly so the source playlist does not kick off a real M3U import
    $this->playlist = Playlist::factory()->createQuietly(['user_id' => $this->user->id]);
    $this->customPlaylist = CustomPlaylist::factory()->create(['user_id' => $this->user->id]);
});

/**
 * Runs the job and returns the chunks it handed the Rust worker (none when it pushed nothing).
 *
 * @param  array<int>  $itemIds
 * @param  array<string, mixed>  $data
 * @return list<array{kind: string, custom_playlist_id: int, item_ids: list<int>, tag_id: ?int, type: string}>
 */
function addItemsChunks(array $itemIds, array $data, string $type = 'channel'): array
{
    $chunks = [];
    $worker = Mockery::mock(RustWorker::class);
    $worker->shouldReceive('push')->with('custom-playlist.items', Mockery::any())->andReturnUsing(function (string $job, array $payload) use (&$chunks): string {
        $chunks = $payload['options']['chunks'];

        return 'id';
    });
    app()->instance(RustWorker::class, $worker);

    (new AddItemsToCustomPlaylist(
        userId: test()->user->id,
        itemIds: $itemIds,
        customPlaylistId: test()->customPlaylist->id,
        data: $data,
        type: $type,
    ))->handle();

    return $chunks;
}

function addItemsChannels(int $count = 1, array $attributes = []): array
{
    return Channel::factory()->count($count)->create([
        'user_id' => test()->user->id,
        'playlist_id' => test()->playlist->id,
        'group_id' => null,
        ...$attributes,
    ])->pluck('id')->all();
}

/**
 * The tag named $name, of any type (channels and series get their own tag types).
 */
function addItemsTagId(string $name): int
{
    return Tag::all()->firstOrFail(fn (Tag $tag): bool => $tag->name === $name)->id;
}

it('adds the items with the selected shared tag', function () {
    $ids = addItemsChannels(3);

    $chunks = addItemsChunks($ids, ['mode' => 'select', 'category' => 'My Group Tag']);

    expect($chunks)->toBe([[
        'kind' => 'add',
        'custom_playlist_id' => $this->customPlaylist->id,
        'item_ids' => $ids,
        'tag_id' => addItemsTagId('My Group Tag'),
        'type' => 'channel',
    ]])->and($this->customPlaylist->fresh()->tags->pluck('name')->all())->toContain('My Group Tag');
});

it('creates and attaches a new tag in create mode', function () {
    $chunks = addItemsChunks(addItemsChannels(), ['mode' => 'create', 'new_category' => 'Brand New Tag']);

    expect($chunks[0]['tag_id'])->toBe(addItemsTagId('Brand New Tag'))
        ->and($this->customPlaylist->fresh()->tags->pluck('name')->all())->toContain('Brand New Tag');
});

it('tags each item with its own group name in original mode, not a batch-wide value', function () {
    $sports = addItemsChannels(1, ['group' => 'Sports']);
    $news = addItemsChannels(1, ['group' => 'News']);

    $chunks = addItemsChunks([...$sports, ...$news], ['mode' => 'original']);

    expect(collect($chunks)->mapWithKeys(fn (array $chunk): array => [$chunk['tag_id'] => $chunk['item_ids']])->all())->toBe([
        addItemsTagId('Sports') => $sports,
        addItemsTagId('News') => $news,
    ]);
});

it('does not skip a group literally named "0" in original mode', function () {
    $ids = addItemsChannels(1, ['group' => '0']);

    expect(addItemsChunks($ids, ['mode' => 'original']))->sequence(
        fn ($chunk) => $chunk->tag_id->toBe(addItemsTagId('0'))->item_ids->toBe($ids),
    );
});

it('adds items with no group set untagged in original mode', function () {
    $ids = addItemsChannels(1, ['group' => null]);

    expect(addItemsChunks($ids, ['mode' => 'original']))->sequence(
        fn ($chunk) => $chunk->tag_id->toBeNull()->item_ids->toBe($ids),
    )->and(Tag::count())->toBe(0);
});

it('splits a selection at the chunk size', function () {
    $ids = addItemsChannels(1200);

    $chunks = addItemsChunks($ids, ['mode' => 'select', 'category' => 'Bulk Tag']);

    expect(array_map(fn (array $chunk): int => count($chunk['item_ids']), $chunks))->toBe([1000, 200])
        ->and(array_merge(...array_column($chunks, 'item_ids')))->toBe($ids);
});

it('buckets interleaved group names across the whole selection in original mode', function () {
    // Alternate the two groups item by item so every 1000-item slice contains both
    $ids = Channel::factory()
        ->count(1200)
        ->state(new Sequence(['group' => 'Sports'], ['group' => 'News']))
        ->create(['user_id' => $this->user->id, 'playlist_id' => $this->playlist->id, 'group_id' => null])
        ->pluck('id')->all();

    $chunks = addItemsChunks($ids, ['mode' => 'original']);

    // One chunk per group (600 items each), not one per group per slice
    expect(array_map(fn (array $chunk): int => count($chunk['item_ids']), $chunks))->toBe([600, 600])
        ->and(array_column($chunks, 'tag_id'))->toBe([addItemsTagId('Sports'), addItemsTagId('News')]);
});

it('notifies completion immediately for an empty selection without handing anything over', function () {
    $worker = Mockery::mock(RustWorker::class);
    $worker->shouldNotReceive('push');
    app()->instance(RustWorker::class, $worker);

    (new AddItemsToCustomPlaylist(
        userId: $this->user->id,
        itemIds: [],
        customPlaylistId: $this->customPlaylist->id,
        data: ['mode' => 'select', 'category' => 'Bulk Tag'],
        type: 'channel',
    ))->handle();

    Notification::assertSentTo($this->user, DatabaseNotification::class);
});

it('tags series with their category name in original mode', function () {
    $category = Category::factory()->create(['user_id' => $this->user->id, 'playlist_id' => $this->playlist->id, 'name' => 'Drama']);
    $series = Series::factory()->create(['user_id' => $this->user->id, 'playlist_id' => $this->playlist->id, 'category_id' => $category->id]);

    expect(addItemsChunks([$series->id], ['mode' => 'original'], 'series'))->sequence(
        fn ($chunk) => $chunk->type->toBe('series')->item_ids->toBe([$series->id])->tag_id->toBe(addItemsTagId('Drama')),
    );
});

it('sends a failure notification when the job fails', function () {
    (new AddItemsToCustomPlaylist(
        userId: $this->user->id,
        itemIds: [1],
        customPlaylistId: $this->customPlaylist->id,
        data: ['mode' => 'select', 'category' => 'Some Tag'],
        type: 'channel',
    ))->failed(new Exception('Something went wrong'));

    Notification::assertSentTo(
        $this->user,
        DatabaseNotification::class,
        fn (DatabaseNotification $notification): bool => $notification->data['status'] === 'danger'
            && $notification->data['title'] === 'Failed to add items to custom playlist'
            && $notification->data['body'] === 'Something went wrong',
    );
});
