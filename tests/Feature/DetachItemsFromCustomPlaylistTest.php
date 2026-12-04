<?php

use App\Jobs\DetachItemsFromCustomPlaylist;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\User;
use App\Services\RustWorker;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Notification;

uses(RefreshDatabase::class);

beforeEach(function () {
    Notification::fake();

    $this->user = User::factory()->create();
    // Fixture only: created quietly so the source playlist does not kick off a real M3U import
    $this->playlist = Playlist::factory()->createQuietly(['user_id' => $this->user->id]);
    $this->customPlaylist = CustomPlaylist::factory()->create(['user_id' => $this->user->id]);
});

/**
 * The detach chunks the job handed the Rust worker (which deletes the pivot rows and the
 * playlist's tags on those items; the custom-playlist parity suite covers that).
 *
 * @return list<array{kind: string, custom_playlist_id: int, item_ids: list<int>, tag_id: ?int, type: string}>
 */
function detachItemsChunks(array $itemIds): array
{
    (new DetachItemsFromCustomPlaylist(
        userId: test()->user->id,
        itemIds: $itemIds,
        customPlaylistId: test()->customPlaylist->id,
        type: 'channel',
    ))->handle();

    return app(RustWorker::class)->pushed[0]['data']['options']['chunks'] ?? [];
}

it('hands the selected channels to the Rust worker to detach', function () {
    $ids = Channel::factory()->count(2)->create(['user_id' => $this->user->id, 'playlist_id' => $this->playlist->id, 'group_id' => null])->pluck('id')->all();

    expect(detachItemsChunks($ids))->toBe([[
        'kind' => 'detach',
        'custom_playlist_id' => $this->customPlaylist->id,
        'item_ids' => $ids,
        'tag_id' => null,
        'type' => 'channel',
    ]]);
});

it('splits a selection at the chunk size', function () {
    $ids = Channel::factory()->count(2500)->create(['user_id' => $this->user->id, 'playlist_id' => $this->playlist->id, 'group_id' => null])->pluck('id')->all();

    expect(array_map(fn (array $chunk): int => count($chunk['item_ids']), detachItemsChunks($ids)))->toBe([1000, 1000, 500]);
});

it('sends a failure notification when the job fails', function () {
    (new DetachItemsFromCustomPlaylist(
        userId: $this->user->id,
        itemIds: [1],
        customPlaylistId: $this->customPlaylist->id,
        type: 'channel',
    ))->failed(new Exception('Something went wrong'));

    Notification::assertSentTo(
        $this->user,
        DatabaseNotification::class,
        fn (DatabaseNotification $notification): bool => $notification->data['status'] === 'danger'
            && $notification->data['title'] === 'Failed to detach items from custom playlist'
            && $notification->data['body'] === 'Something went wrong',
    );
});

it('detaches series as series chunks', function () {
    $series = Series::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'category_id' => null,
    ]);

    (new DetachItemsFromCustomPlaylist(
        userId: $this->user->id,
        itemIds: [$series->id],
        customPlaylistId: $this->customPlaylist->id,
        type: 'series',
    ))->handle();

    expect(app(RustWorker::class)->pushed[0]['data']['options']['chunks'])->sequence(
        fn ($chunk) => $chunk->kind->toBe('detach')->type->toBe('series')->item_ids->toBe([$series->id]),
    );
});
