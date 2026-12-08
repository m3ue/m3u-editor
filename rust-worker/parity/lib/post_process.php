<?php

/**
 * The post-process suite: RunPostProcess for a synced playlist (with its sync log) and an EPG,
 * over webhooks against the parity provider's echo endpoints (`/parity/webhook/{kind}`, whose
 * answers describe the request they got), local scripts and conditions, in PHP or as the jobs
 * the editor hands the Rust worker.
 *
 * Usage: DB_DATABASE=<copy> php post_process.php setup <playlist_id> <provider_url> <script_dir>
 *        DB_DATABASE=<copy> php post_process.php php <playlist_id> <cases>
 *        DB_DATABASE=<copy> php post_process.php options <playlist_id> <cases> <out.json>
 *
 * <cases> is `open` (private webhook URLs allowed, as the provider is local) or `guarded`.
 */

use App\Enums\Status;
use App\Jobs\RunPostProcess;
use App\Models\Epg;
use App\Models\Playlist;
use App\Models\PlaylistSyncStatus;
use App\Models\PostProcess;
use App\Models\User;
use App\Settings\GeneralSettings;
use Illuminate\Support\Facades\DB;

require __DIR__.'/bootstrap.php';

$mode = $argv[1];
$playlist = Playlist::findOrFail((int) $argv[2]);

if ($mode === 'setup') {
    [$provider, $scriptDir] = [$argv[3], $argv[4]];
    $owner = User::findOrFail($playlist->user_id);
    $owner->forceFill(['is_admin' => true])->save();
    $other = User::factory()->create(['name' => 'Not An Admin', 'is_admin' => false]);
    $playlist->forceFill(['status' => Status::Completed, 'sync_time' => 9.75])->saveQuietly();

    // The sync the playlist's post processes follow: its own duration and what it changed
    $sync = PlaylistSyncStatus::forceCreate([
        'name' => $playlist->name,
        'user_id' => $owner->id,
        'playlist_id' => $playlist->id,
        'sync_stats' => ['time' => 12.5, 'added_channels' => 999, 'status' => 'success'],
    ]);
    foreach ([['group', 'added', 'News'], ['group', 'added', 'Sports'], ['group', 'removed', 'Kids'],
        ['category', 'added', 'Drama'], ['channel', 'added', 'BBC One'], ['channel', 'added', 'CNN'],
        ['channel', 'added', 'Café Ünicode'], ['channel', 'removed', 'Old Channel'], ['series', 'added', 'Ignored']] as [$type, $status, $name]) {
        DB::table('playlist_sync_status_logs')->insert([
            'playlist_sync_status_id' => $sync->id, 'name' => $name, 'type' => $type, 'status' => $status,
            'meta' => '{}', 'playlist_id' => $playlist->id, 'user_id' => $owner->id, 'created_at' => now(), 'updated_at' => now(),
        ]);
    }

    $epg = Epg::factory()->for($owner)->createQuietly([
        'name' => 'Parity Guide', 'url' => 'http://guide.test/epg.xml', 'status' => Status::Completed, 'sync_time' => 3.0,
    ]);
    $failedEpg = Epg::factory()->for($owner)->createQuietly([
        'name' => 'Failed Guide', 'url' => 'http://guide.test/failed.xml', 'status' => Status::Failed,
    ]);

    @mkdir($scriptDir, 0755, true);
    $script = function (string $name, string $body) use ($scriptDir): string {
        $path = "{$scriptDir}/{$name}";
        file_put_contents($path, "#!/bin/sh\n{$body}\n");
        chmod($path, 0755);

        return $path;
    };

    $everything = [
        ['variable_name' => 'name', 'value' => 'name'], ['variable_name' => 'id', 'value' => 'id'],
        ['variable_name' => 'uuid', 'value' => 'uuid'], ['variable_name' => 'status', 'value' => 'status'],
        ['variable_name' => 'time', 'value' => 'time'], ['variable_name' => 'url', 'value' => 'url'],
        ['variable_name' => 'added_groups', 'value' => 'added_groups'], ['variable_name' => 'added_channels', 'value' => 'added_channels'],
        ['variable_name' => 'removed_categories', 'value' => 'removed_categories'],
        ['variable_name' => 'added_channel_names', 'value' => 'added_channel_names'],
        ['variable_name' => 'removed_group_names', 'value' => 'removed_group_names'],
        ['variable_name' => 'unknown', 'value' => 'nonsense'],
        ['variable_name' => 'name', 'value' => 'uuid'],
    ];
    $header = [['header_name' => 'X-Parity', 'header_value' => 'yes'], ['header_name' => 'accept', 'header_value' => 'text/plain']];
    $hook = fn (string $kind, string $query = ''): string => "{$provider}/parity/webhook/{$kind}{$query}";

    // [name, target, metadata, conditions, owner]
    $cases = [
        ['get-everything', 'playlist', ['path' => $hook('echo', '?token=abc'), 'post' => false, 'post_vars' => $everything, 'headers' => $header], [], $owner],
        ['get-no-vars', 'playlist', ['path' => $hook('echo', '?token=abc'), 'post' => false], [], $owner],
        ['post-form', 'playlist', ['path' => $hook('echo'), 'post' => true, 'post_vars' => $everything], [], $owner],
        ['post-json', 'playlist', ['path' => $hook('echo'), 'post' => true, 'json_body' => true, 'post_vars' => $everything, 'headers' => $header], [], $owner],
        ['post-json-list', 'playlist', ['path' => $hook('echo'), 'post' => true, 'json_body' => true, 'post_vars' => [
            ['variable_name' => '0', 'value' => 'time'], ['variable_name' => '1', 'value' => 'name'],
        ]], [], $owner],
        ['post-empty-form', 'playlist', ['path' => $hook('echo'), 'post' => true], [], $owner],
        ['post-no-body', 'playlist', ['path' => $hook('echo'), 'post' => true, 'no_body' => true, 'post_vars' => $everything], [], $owner],
        ['long-answer', 'playlist', ['path' => $hook('long'), 'post' => false], [], $owner],
        ['empty-answer', 'playlist', ['path' => $hook('empty'), 'post' => true], [], $owner],
        ['failed-answer', 'playlist', ['path' => $hook('fail'), 'post' => false], [], $owner],
        ['failed-empty-answer', 'playlist', ['path' => $hook('fail-empty'), 'post' => false], [], $owner],
        ['redirects', 'playlist', ['path' => $hook('redirect-3', '?hop=1'), 'post' => false, 'post_vars' => $everything], [], $owner],
        ['see-other', 'playlist', ['path' => $hook('see-other'), 'post' => true, 'json_body' => true, 'post_vars' => $everything], [], $owner],
        ['temporary-redirect', 'playlist', ['path' => $hook('temporary'), 'post' => true, 'post_vars' => $everything], [], $owner],
        ['conditions-met', 'playlist', ['path' => $hook('echo'), 'post' => false], [
            ['field' => 'added_channels', 'operator' => 'greater_than', 'value' => '2'],
            ['field' => 'time', 'operator' => 'greater_than_or_equal', 'value' => '12.5'],
            ['field' => 'name', 'operator' => 'contains', 'value' => substr($playlist->name, 1, 3)],
            ['field' => 'status', 'operator' => 'equals', 'value' => 'completed'],
            ['field' => 'removed_group_names', 'operator' => 'ends_with', 'value' => 'Kids'],
            ['field' => 'uuid', 'operator' => 'is_not_empty'],
            ['field' => 'url', 'operator' => 'is_empty'],
            ['field' => 'id', 'operator' => 'equals', 'value' => (string) $playlist->id.'.0'],
        ], $owner],
        ['conditions-unmet', 'playlist', ['path' => $hook('echo'), 'post' => false], [
            ['field' => 'added_channels', 'operator' => 'greater_than', 'value' => '2'],
            ['field' => 'removed_categories', 'operator' => 'is_not_empty'],
        ], $owner],
        ['condition-unknown-operator', 'playlist', ['path' => $hook('echo'), 'post' => false], [
            ['field' => 'name', 'operator' => 'matches', 'value' => 'x'],
        ], $owner],
        ['epg-get', 'epg', ['path' => $hook('echo'), 'post' => false, 'post_vars' => $everything], [
            ['field' => 'time', 'operator' => 'less_than', 'value' => '4'],
            ['field' => 'added_channels', 'operator' => 'is_empty'],
        ], $owner],
        ['epg-failed-skipped', 'failed-epg', ['path' => $hook('echo'), 'post' => false], [], $owner],
        ['epg-failed-sent', 'failed-epg', ['path' => $hook('echo'), 'post' => false, 'send_failed' => true, 'post_vars' => $everything], [], $owner],
        ['script-exports', 'playlist', ['path' => $script('exports.sh', 'echo "name=$NAME time=$TIME url=$URL added=$ADDED"; printf "%s" "$NAMES"'), 'script_vars' => [
            ['export_name' => 'NAME', 'value' => 'name'], ['export_name' => 'TIME', 'value' => 'time'], ['export_name' => 'URL', 'value' => 'url'],
            ['export_name' => 'ADDED', 'value' => 'added_channels'], ['export_name' => 'NAMES', 'value' => 'added_channel_names'],
        ]], [], $owner],
        ['script-stderr-ok', 'playlist', ['path' => $script('stderr-ok.sh', "echo out\necho 'a warning' >&2")], [], $owner],
        ['script-exit-silent', 'playlist', ['path' => $script('exit-silent.sh', 'exit 3')], [], $owner],
        ['script-exit-stderr', 'playlist', ['path' => $script('exit-stderr.sh', "echo partial\necho 'it broke' >&2\nexit 1")], [], $owner],
        ['script-long', 'playlist', ['path' => $script('long.sh', 'i=0; while [ $i -lt 40 ]; do echo "line $i of a long script output"; i=$((i+1)); done')], [], $owner],
        ['script-missing', 'playlist', ['path' => "{$scriptDir}/missing.sh"], [], $owner],
        ['script-not-admin', 'playlist', ['path' => $script('not-admin.sh', 'echo should not run')], [], $other],
        ['guarded-private-url', 'playlist', ['path' => $hook('echo'), 'post' => false], [], $owner],
        ['guarded-unresolvable-host', 'playlist', ['path' => 'http://93.184.215.14.nip.invalid/hook', 'post' => false], [], $owner],
    ];

    foreach ($cases as [$name, $target, $metadata, $conditions, $postProcessOwner]) {
        $postProcess = PostProcess::forceCreate([
            'name' => $name,
            'enabled' => true,
            'user_id' => $postProcessOwner->id,
            'event' => 'synced',
            'metadata' => ['local' => str_starts_with($metadata['path'], 'http') ? 'url' : 'path', ...$metadata],
            'conditions' => $conditions,
        ]);
        $model = match ($target) {
            'playlist' => $playlist,
            'epg' => $epg,
            'failed-epg' => $failedEpg,
        };
        $model->postProcesses()->attach($postProcess->id);
    }
    echo count($cases)." post processes\n";

    return;
}

/**
 * The cases a run covers, in order, with the playlist or EPG each runs for.
 *
 * @return list<array{0: PostProcess, 1: Playlist|Epg, 2: ?PlaylistSyncStatus}>
 */
$runs = function (Playlist $playlist, string $cases): array {
    $sync = PlaylistSyncStatus::where('playlist_id', $playlist->id)->latest('id')->firstOrFail();
    $runs = [];
    foreach (PostProcess::orderBy('id')->get() as $postProcess) {
        if (str_starts_with($postProcess->name, 'guarded-') !== ($cases === 'guarded')) {
            continue;
        }
        $epgId = DB::table('processables')->where('post_process_id', $postProcess->id)
            ->where('processable_type', Epg::class)->value('processable_id');
        $runs[] = $epgId !== null
            ? [$postProcess, Epg::findOrFail($epgId), null]
            : [$postProcess, $playlist, $sync];
    }

    return $runs;
};

$cases = $argv[3];
config(['proxy.allow_private_webhook_urls' => $cases === 'open']);

if ($mode === 'php') {
    foreach ($runs($playlist, $cases) as [$postProcess, $model, $sync]) {
        (new RunPostProcess($postProcess, $model, $sync))->handle(app(GeneralSettings::class));
    }

    return;
}

if ($mode === 'options') {
    $jobs = [];
    foreach ($runs($playlist, $cases) as [$postProcess, $model, $sync]) {
        $jobs[] = [
            'post_process_id' => $postProcess->id,
            'target' => ['type' => $model instanceof Epg ? 'epg' : 'playlist', 'id' => $model->id, 'attributes' => null],
            'sync_status_id' => $sync?->id,
        ];
    }
    file_put_contents($argv[4], json_encode($jobs, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES));
}
