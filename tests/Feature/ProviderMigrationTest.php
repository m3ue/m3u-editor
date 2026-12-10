<?php

use App\Jobs\CopyAttributesToPlaylist;
use App\Jobs\RustWorker\PlaylistAttributesCopied;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\Epg;
use App\Models\EpgChannel;
use App\Models\Playlist;
use App\Models\User;
use App\Services\EpgCacheService;
use App\Services\ProviderMigrationPlanner;
use App\Services\RustWorker;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Notification;
use Illuminate\Support\Facades\Storage;

/**
 * A provider migration: PHP resolves the source->target pairs (the planner's, or the reviewed
 * ones from the migration page) with their EPG proposals and hands them to the Rust worker,
 * which writes them (the copy-attributes parity suite checks the writes); its
 * PlaylistAttributesCopied callback moves the custom group tags, drops the replacement's guide
 * exports and notifies.
 */
uses(RefreshDatabase::class);

beforeEach(function () {
    $this->user = User::factory()->create();
});

/**
 * Build a TV-1 (expired) / TV-2 (working) pair sharing the "Zee TV" channel under different
 * upstream stream ids, plus a distractor channel on each side.
 *
 * @return array{source: Playlist, target: Playlist, sourceZee: Channel, targetZee: Channel}
 */
function migrationFixture(User $user, array $sourceZeeOverrides = [], array $targetZeeOverrides = []): array
{
    $source = Playlist::factory()->create(['user_id' => $user->id]);
    $target = Playlist::factory()->create(['user_id' => $user->id]);

    $sourceZee = Channel::factory()->create(array_merge([
        'playlist_id' => $source->id,
        'user_id' => $user->id,
        'is_vod' => false,
        'name' => 'Zee TV',
        'title' => 'Zee TV',
        'stream_id' => '945',
        'stream_id_custom' => null,
        'name_custom' => null,
        'title_custom' => null,
        'enabled' => true,
        'group' => 'Entertainment',
        'channel' => 42,
        'sort' => 7,
        'epg_channel_id' => null,
    ], $sourceZeeOverrides));

    Channel::factory()->create([
        'playlist_id' => $source->id,
        'user_id' => $user->id,
        'is_vod' => false,
        'name' => 'Old Only Channel',
        'stream_id' => 'old-1',
        'enabled' => true,
    ]);

    $targetZee = Channel::factory()->create(array_merge([
        'playlist_id' => $target->id,
        'user_id' => $user->id,
        'is_vod' => false,
        'name' => 'Zee TV',
        'title' => 'Zee TV',
        'stream_id' => '117225',
        'stream_id_custom' => null,
        'name_custom' => null,
        'title_custom' => null,
        'enabled' => false,
        'group' => 'Uncategorized',
        'channel' => 1,
        'sort' => 999,
        'epg_channel_id' => null,
    ], $targetZeeOverrides));

    Channel::factory()->create([
        'playlist_id' => $target->id,
        'user_id' => $user->id,
        'is_vod' => false,
        'name' => 'New Only Channel',
        'stream_id' => 'new-1',
        'enabled' => true,
    ]);

    return compact('source', 'target', 'sourceZee', 'targetZee');
}

/**
 * The migration options the job handed the worker, or null when it handed nothing.
 *
 * @return array<string, mixed>|null
 */
function handedMigration(): ?array
{
    // Not the fixture playlists' imports
    $pushed = array_values(array_filter(
        app(RustWorker::class)->pushed,
        fn (array $entry): bool => $entry['job'] !== 'playlist.import',
    ));

    return $pushed === [] ? null : $pushed[0]['data']['options']['migration'];
}

/**
 * Run the worker's callback for a finished migration.
 *
 * @param  array<string, mixed>  $result
 */
function finishMigration(Playlist $source, Playlist $target, array $result): void
{
    $queueJob = Mockery::mock(QueueJob::class);
    $queueJob->shouldReceive('delete')->once();

    (new PlaylistAttributesCopied)->handle($queueJob, [
        'result' => [...['results' => 0, 'updated' => 0, 'created' => 0, 'duplicate_match_keys' => 0, 'report' => migrationReport(), 'tag_candidates' => []], ...$result],
        'context' => ['source_id' => $source->id, 'target_id' => $target->id, 'migration_mode' => true],
    ]);
}

/**
 * @param  array<string, int>  $counts
 * @return array<string, int>
 */
function migrationReport(array $counts = []): array
{
    return [...[
        'updated' => 0, 'skipped' => 0, 'epg_copied' => 0, 'epg_skipped' => 0, 'epg_conflicts' => 0, 'disabled' => 0,
        'unmatched_source' => 0, 'matched' => 0, 'custom_playlist_rows_repointed' => 0, 'custom_playlist_rows_dropped' => 0,
    ], ...$counts];
}

function migrationJob(Playlist $source, Playlist $target, array $overrides = []): CopyAttributesToPlaylist
{
    return new CopyAttributesToPlaylist(...array_merge([
        'source' => $source,
        'targetId' => $target->id,
        'channelAttributes' => ['enabled', 'group', 'sort', 'channel'],
        'channelMatchAttributes' => [],
        'migrationMode' => true,
        'overwrite' => true,
    ], $overrides));
}

it('hands the planner pairs and the migration options to the worker', function () {
    ['source' => $source, 'target' => $target, 'sourceZee' => $sourceZee, 'targetZee' => $targetZee] = migrationFixture($this->user);

    migrationJob($source, $target, ['disableTargetOnly' => true])->handle();

    expect(handedMigration())->toBe([
        'pairs' => [['source_id' => $sourceZee->id, 'target_id' => $targetZee->id, 'epg_channel_id' => null, 'epg_confirmed' => false]],
        'preserve_epg' => false,
        'disable_target_only' => true,
        'migrate_custom_playlists' => true,
    ]);
});

it('proposes the source EPG channel when the target has no equivalent EPG channel', function () {
    $epg = Epg::factory()->create(['user_id' => $this->user->id]);
    $sourceEpgChannel = EpgChannel::factory()->create([
        'epg_id' => $epg->id,
        'user_id' => $this->user->id,
        'channel_id' => 'zeetv.in',
        'name' => 'Zee TV',
    ]);

    ['source' => $source, 'target' => $target] = migrationFixture(
        $this->user,
        sourceZeeOverrides: ['epg_channel_id' => $sourceEpgChannel->id],
    );

    migrationJob($source, $target, ['preserveEpg' => true])->handle();

    expect(handedMigration()['pairs'][0])
        ->epg_channel_id->toBe($sourceEpgChannel->id)
        // Auto (non-interactive) migrations never replace an existing mapping
        ->epg_confirmed->toBeFalse();
});

it('re-maps an EPG mapping to the target providers own EPG channel with the same identity', function () {
    $sourceEpg = Epg::factory()->create(['user_id' => $this->user->id]);
    $sourceEpgChannel = EpgChannel::factory()->create([
        'epg_id' => $sourceEpg->id,
        'user_id' => $this->user->id,
        'channel_id' => 'zeetv.in',
        'name' => 'Zee TV',
    ]);

    ['source' => $source, 'target' => $target] = migrationFixture(
        $this->user,
        sourceZeeOverrides: ['epg_channel_id' => $sourceEpgChannel->id],
    );

    // Target playlist has its own working EPG carrying the same channel_id.
    $targetEpg = Epg::factory()->create(['user_id' => $this->user->id, 'playlist_id' => $target->id]);
    $targetEpgChannel = EpgChannel::factory()->create([
        'epg_id' => $targetEpg->id,
        'user_id' => $this->user->id,
        'channel_id' => 'ZEETV.IN',
        'name' => 'Zee Television',
    ]);

    migrationJob($source, $target, ['preserveEpg' => true])->handle();

    expect(handedMigration()['pairs'][0]['epg_channel_id'])->toBe($targetEpgChannel->id);
});

it('hands over the reviewed pairs with their EPG confirmations, skipping incomplete ones', function () {
    ['source' => $source, 'target' => $target, 'sourceZee' => $sourceZee, 'targetZee' => $targetZee] = migrationFixture($this->user);

    migrationJob($source, $target, [
        'preserveEpg' => true,
        'migrateCustomPlaylists' => false,
        'resolvedMap' => [
            ['source_id' => $sourceZee->id, 'target_id' => $targetZee->id, 'epg_channel_id' => '17', 'epg_confirmed' => 1],
            ['source_id' => $sourceZee->id, 'target_id' => null],
            ['source_id' => 0, 'target_id' => $targetZee->id, 'epg_channel_id' => 18],
        ],
    ])->handle();

    expect(handedMigration())
        ->pairs->toBe([['source_id' => $sourceZee->id, 'target_id' => $targetZee->id, 'epg_channel_id' => 17, 'epg_confirmed' => true]])
        ->migrate_custom_playlists->toBeFalse();
});

it('rejects a stale plan fingerprint', function () {
    Notification::fake();
    ['source' => $source, 'target' => $target] = migrationFixture($this->user);

    migrationJob($source, $target, ['planFingerprint' => 'not-the-current-fingerprint'])->handle();

    expect(handedMigration())->toBeNull();
    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => $notification->data['title'] === 'Migration preview is out of date');
});

it('accepts a matching plan fingerprint from the planner', function () {
    ['source' => $source, 'target' => $target] = migrationFixture($this->user);
    $fingerprint = app(ProviderMigrationPlanner::class)->fingerprint($source->fresh(), $target->fresh());

    migrationJob($source, $target, ['planFingerprint' => $fingerprint])->handle();

    expect(handedMigration()['pairs'])->toHaveCount(1);
});

it('drops the replacement playlists warm XMLTV and gzip exports once channels are migrated', function (int $results) {
    Storage::fake('local');
    ['source' => $source, 'target' => $target] = migrationFixture($this->user);

    $guidePaths = [
        EpgCacheService::getPlaylistEpgCachePath($target, false),
        EpgCacheService::getPlaylistEpgCachePath($target, true),
    ];
    foreach ($guidePaths as $path) {
        Storage::disk('local')->put($path, 'warm guide with zero programmes');
    }
    $sourceGuide = EpgCacheService::getPlaylistEpgCachePath($source, false);
    Storage::disk('local')->put($sourceGuide, 'source guide');

    finishMigration($source, $target, ['results' => $results]);

    foreach ($guidePaths as $path) {
        expect(Storage::disk('local')->exists($path))->toBe($results === 0);
    }
    Storage::disk('local')->assertExists($sourceGuide);
})->with(['migrated' => 1, 'nothing migrated' => 0]);

it('moves the custom group tag of a repointed channel onto its replacement', function () {
    ['source' => $source, 'target' => $target, 'sourceZee' => $sourceZee, 'targetZee' => $targetZee] = migrationFixture($this->user);

    $customPlaylist = CustomPlaylist::factory()->create(['user_id' => $this->user->id]);
    $sourceZee->attachTag('Favorites', $customPlaylist->uuid);

    finishMigration($source, $target, [
        'results' => 1,
        'tag_candidates' => [['source_channel_id' => $sourceZee->id, 'target_channel_id' => $targetZee->id, 'custom_playlist_id' => $customPlaylist->id]],
    ]);

    expect($targetZee->fresh()->getCustomGroupName($customPlaylist->uuid))->toBe('Favorites');
});

it('summarizes the migration report in the completion notification', function () {
    Notification::fake();
    ['source' => $source, 'target' => $target] = migrationFixture($this->user);

    finishMigration($source, $target, [
        'results' => 3,
        'report' => migrationReport(['updated' => 3, 'skipped' => 1, 'epg_copied' => 2, 'epg_conflicts' => 1, 'disabled' => 4, 'matched' => 4]),
    ]);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => $notification->data['title'] === 'Provider migration complete'
        && str_contains($notification->data['body'], '3 channels updated, 1 skipped, 2 EPG mappings copied, 1 EPG conflicts left unchanged, 4 target-only channels disabled'));
});

it('falls back to the title for the display name when name is empty', function () {
    $source = Playlist::factory()->create(['user_id' => $this->user->id]);
    $target = Playlist::factory()->create(['user_id' => $this->user->id]);

    $sourceChannel = Channel::factory()->create([
        'playlist_id' => $source->id,
        'user_id' => $this->user->id,
        'is_vod' => false,
        'name' => '',
        'title' => 'Distrito Comedia (1080p)',
        'stream_id' => 'DistritoComedia.mx@SD',
        'enabled' => true,
    ]);
    Channel::factory()->create([
        'playlist_id' => $target->id,
        'user_id' => $this->user->id,
        'is_vod' => false,
        'name' => '',
        'title' => 'Distrito Comedia (1080p)',
        'stream_id' => 'DistritoComedia.mx@SD',
        'enabled' => false,
    ]);

    $plan = app(ProviderMigrationPlanner::class)->plan($source, $target->id);

    expect($plan['matched'])->toHaveCount(1)
        ->and($plan['matched'][0]['source']['name'])->toBe('Distrito Comedia (1080p)')
        ->and($plan['matched'][0]['target']['name'])->toBe('Distrito Comedia (1080p)');
});
