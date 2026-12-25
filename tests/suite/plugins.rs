//! Plugins: a plugin found on disk, trusted, enabled and configured from its page, its action
//! queued and run in the JavaScript runtime (writing channels, a dry run writing nothing, its own
//! files), a permission it didn't ask for refused, a file change taking its trust away, and a hook
//! queuing a run.

use std::path::Path;

use app::jobs::ExecutePluginInvocation;
use app::models::{ExtensionPlugin, User};
use app::plugins::manager;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn user(email: &str, admin: bool) -> laravel::Result<User> {
    let id = insert(
        "users",
        Values::new()
            .set("name", email)
            .set("email", email)
            .set("password", "unused")
            .set("is_admin", admin)
            .set("created_at", laravel::now())
            .set("updated_at", laravel::now()),
    )
    .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn channel(user: &User, playlist: i64, title: &str, station: Option<&str>, vod: bool) -> laravel::Result<i64> {
    insert(
        "channels",
        Values::new()
            .set("title", title)
            .set("name", title)
            .set("url", format!("http://provider.test/{title}"))
            .set("user_id", user.id)
            .set("playlist_id", playlist)
            .set("enabled", true)
            .set("is_vod", vod)
            .set("station_id", station),
    )
    .await
}

async fn station(id: i64) -> laravel::Result<Option<String>> {
    db::table("channels")
        .filter(col("id").eq(id))
        .value::<Option<String>>("station_id")
        .await
        .map(Option::flatten)
}

/// A small station mapper: the guide's call signs matched to channel titles.
const SCRIPT: &str = r#"
export function runAction(action, payload, ctx) {
    if (action === 'files') {
        ctx.files.write('cache/matches.json', { hits: 3 });
        const back = ctx.files.readJson('cache/matches.json');
        let escaped = 'refused';
        try {
            ctx.files.write('../escape.json', 'x');
            escaped = 'written';
        } catch (error) {
            escaped = String(error.message);
        }
        const missing = ctx.files.read('missing.json');
        const deleted = ctx.files.delete('cache/matches.json');
        return ctx.success(`${back.hits} ${missing === null} ${deleted} ${ctx.files.read('cache/matches.json') === null}`, { escaped });
    }
    if (action === 'write_anyway') {
        ctx.channels.updateMany([{ id: Number(payload.channel_id), station_id: 'x' }]);
        return ctx.success('wrote');
    }
    const response = ctx.http.get(`http://${ctx.settings.dvr_host}:${ctx.settings.dvr_port}/dvr/guide/stations`);
    if (!response.ok) {
        return ctx.failure(`HTTP ${response.status}`);
    }
    const lookup = new Map();
    for (const stations of Object.values(response.json())) {
        for (const [key, station] of Object.entries(stations)) {
            lookup.set(String(station.callSign).toLowerCase(), String(station.stationId ?? key));
        }
    }
    const channels = ctx.channels.list({ playlist_id: Number(payload.playlist_id), enabled: true, is_vod: false, missing: 'station_id' });
    const changes = [];
    for (const channel of channels) {
        const id = lookup.get(channel.title.replace(/\s+HD$/i, '').toLowerCase());
        if (id) {
            changes.push({ id: channel.id, station_id: id });
        }
    }
    ctx.heartbeat({ progress: 50, message: 'Matched' });
    if (!ctx.dryRun) {
        ctx.channels.updateMany(changes);
    }
    console.log(`matched ${changes.length}`);
    return ctx.success(`${changes.length} of ${channels.length} channel(s) matched`, { matched: changes.length });
}

export function runHook(hook, payload, ctx) {
    return ctx.success(`hook ${hook} for #${payload.playlist_id}`);
}
"#;

fn manifest(id: &str, permissions: &[&str]) -> Value {
    json!({
        "id": id,
        "name": "Station Mapper",
        "version": "1.0.0",
        "api_version": "2.0.0",
        "description": "Maps station IDs.",
        "entrypoint": "plugin.js",
        "capabilities": ["channel_processor"],
        "hooks": ["playlist.synced"],
        "permissions": permissions,
        "settings": [
            {"id": "dvr_host", "label": "DVR Host", "type": "text", "required": true},
            {"id": "dvr_port", "label": "DVR Port", "type": "number", "default": 8089},
            {
                "id": "default_playlist_id",
                "label": "Default Playlist(s)",
                "type": "model_select",
                "model": "App\\Models\\Playlist",
                "label_attribute": "name",
                "multiple": true,
            },
        ],
        "actions": [
            {
                "id": "sync",
                "label": "Sync Station IDs",
                "fields": [{
                    "id": "playlist_id",
                    "label": "Playlist",
                    "type": "model_select",
                    "model": "App\\Models\\Playlist",
                    "required": true,
                }],
            },
            {"id": "preview", "label": "Preview", "dry_run": true, "fields": [
                {"id": "playlist_id", "label": "Playlist", "type": "model_select", "model": "App\\Models\\Playlist", "required": true},
            ]},
            {"id": "files", "label": "Files", "fields": []},
            {"id": "write_anyway", "label": "Write anyway", "fields": [
                {"id": "channel_id", "label": "Channel", "type": "number"},
            ]},
        ],
    })
}

fn write_plugin(dir: &Path, manifest: &Value) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("plugin.json"), serde_json::to_string_pretty(manifest).unwrap()).unwrap();
    std::fs::write(dir.join("plugin.js"), SCRIPT).unwrap();
}

async fn run(id: i64) -> laravel::Result<(String, Option<String>, i16)> {
    db::table("extension_plugin_runs")
        .filter(col("id").eq(id))
        .select(["status", "summary", "progress"])
        .first::<(String, Option<String>, i16)>()
        .await?
        .or_abort(404)
}

async fn latest_run() -> laravel::Result<i64> {
    db::table("extension_plugin_runs")
        .order_by(col("id").desc())
        .value::<i64>("id")
        .await?
        .or_abort(404)
}

#[laravel::test]
async fn a_plugin_is_trusted_configured_and_run(app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let _http = client::fake()
        .with(
            "http://dvr.test:8089/dvr/guide/stations",
            json!({"USA-OTA": {
                "10179": {"callSign": "ESPN", "stationId": "10179"},
                "10142": {"callSign": "CNN", "stationId": "10142"},
            }}),
        )
        .with("*", client::response().status(404));
    let admin = user("admin@example.com", true).await?;
    let bob = user("bob@example.com", false).await?;
    let playlist = insert(
        "playlists",
        Values::new()
            .set("name", "Provider")
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", admin.id),
    )
    .await?;
    let others = insert(
        "playlists",
        Values::new()
            .set("name", "Bob's")
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", bob.id),
    )
    .await?;
    let espn = channel(&admin, playlist, "ESPN HD", None, false).await?;
    let cnn = channel(&admin, playlist, "CNN", Some("kept"), false).await?;
    let movie = channel(&admin, playlist, "ESPN", None, true).await?;

    let folder = tempfile::tempdir().unwrap();
    let dir = folder.path().join("station-mapper");
    write_plugin(
        &dir,
        &manifest(
            "station-mapper",
            &[
                "db_read",
                "db_write",
                "network_egress",
                "hook_subscriptions",
                "queue_jobs",
            ],
        ),
    );
    let plugin = manager::register(&dir, "local_dev").await?;
    assert_eq!(plugin.validation_status, "valid", "{:?}", plugin.validation_errors);
    assert_eq!(plugin.trust_state, "pending_review");
    assert_eq!(plugin.installation_status, "uninstalled");

    // Admins only
    app.get("/plugins").acting_as(&bob).await.assert_forbidden();
    app.get("/plugins")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("plugins/Index")
        .equals("table.rows.0.cells.name", "Station Mapper")
        .equals("table.rows.0.cells.trust_state", "Pending review")
        .equals("table.rows.0.disabled.0", "enabled");

    // Not until it's trusted
    let base = format!("/plugins/{}", plugin.id);
    app.put(format!("{base}/enabled"))
        .acting_as(&admin)
        .json(json!({"enabled": true}))
        .await
        .assert_redirect();
    assert!(!manager::reload(plugin.id).await?.enabled);

    app.post(format!("{base}/trust"))
        .acting_as(&admin)
        .await
        .assert_redirect();
    app.put(format!("{base}/enabled"))
        .acting_as(&admin)
        .json(json!({"enabled": true}))
        .await
        .assert_redirect();
    let plugin = manager::reload(plugin.id).await?;
    assert!(plugin.can_run());

    // The settings: another user's playlist isn't offered or accepted
    app.get(&base)
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("plugins/Show")
        .equals("settings.values.dvr_port", 8089)
        .equals("actions.0.name", "sync");
    app.put(format!("{base}/settings"))
        .acting_as(&admin)
        .json(json!({"dvr_host": "dvr.test", "dvr_port": 8089, "default_playlist_id": [others.to_string()]}))
        .await
        .assert_invalid(&["default_playlist_id"]);
    app.put(format!("{base}/settings"))
        .acting_as(&admin)
        .json(json!({"dvr_host": "", "dvr_port": 8089}))
        .await
        .assert_invalid(&["dvr_host"]);
    app.put(format!("{base}/settings"))
        .acting_as(&admin)
        .json(json!({"dvr_host": "dvr.test", "dvr_port": "8089", "default_playlist_id": [playlist.to_string()]}))
        .await
        .assert_redirect();
    let settings = manager::settings_for(&manager::reload(plugin.id).await?);
    assert_eq!(settings["dvr_port"], json!(8089));
    assert_eq!(settings["default_playlist_id"], json!([playlist]));

    // A dry run writes nothing
    app.post(format!("{base}/actions/preview"))
        .acting_as(&admin)
        .json(json!({"playlist_id": playlist.to_string()}))
        .await
        .assert_redirect();
    let preview = latest_run().await?;
    queue.assert_pushed_where::<ExecutePluginInvocation>(|job| job.run_id == preview);
    manager::execute(preview).await?;
    let (status, summary, _) = run(preview).await?;
    assert_eq!(status, "completed", "{summary:?}");
    assert_eq!(summary.as_deref(), Some("1 of 1 channel(s) matched"));
    assert_eq!(station(espn).await?, None);

    // The action itself: only the live channel missing its station ID changes
    app.post(format!("{base}/actions/sync"))
        .acting_as(&admin)
        .json(json!({"playlist_id": others.to_string()}))
        .await
        .assert_invalid(&["playlist_id"]);
    app.post(format!("{base}/actions/sync"))
        .acting_as(&admin)
        .json(json!({"playlist_id": playlist.to_string()}))
        .await
        .assert_redirect();
    let sync = latest_run().await?;
    manager::execute(sync).await?;
    let (status, summary, progress) = run(sync).await?;
    assert_eq!(status, "completed", "{summary:?}");
    assert_eq!(progress, 100);
    assert_eq!(station(espn).await?.as_deref(), Some("10179"));
    assert_eq!(station(cnn).await?.as_deref(), Some("kept"));
    assert_eq!(station(movie).await?, None);
    let logs: Vec<String> = db::table("extension_plugin_run_logs")
        .filter(col("extension_plugin_run_id").eq(sync))
        .pluck("message")
        .await?;
    assert!(logs.contains(&"matched 1".to_owned()), "{logs:?}");

    app.get(format!("{base}/runs/{sync}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("plugins/Run")
        .equals("active", false);

    // A channel of another user's can't be written
    let bobs = channel(&bob, others, "Theirs", None, false).await?;
    app.post(format!("{base}/actions/write_anyway"))
        .acting_as(&admin)
        .json(json!({"channel_id": bobs}))
        .await
        .assert_redirect();
    let denied = latest_run().await?;
    manager::execute(denied).await?;
    let (status, summary, _) = run(denied).await?;
    assert_eq!(status, "failed");
    assert!(summary.unwrap_or_default().contains("aren't in this user's playlists"));
    assert_eq!(station(bobs).await?, None);

    // A hook queues a run of each enabled plugin that subscribes to it
    manager::dispatch_hook(
        "playlist.synced",
        admin.id,
        json!({"playlist_id": playlist}),
        &json!({}),
    )
    .await?;
    let hooked = latest_run().await?;
    let (hook, dry_run): (Option<String>, bool) = db::table("extension_plugin_runs")
        .filter(col("id").eq(hooked))
        .select(["hook", "dry_run"])
        .first::<(Option<String>, bool)>()
        .await?
        .or_abort(404)?;
    assert_eq!(hook.as_deref(), Some("playlist.synced"));
    assert!(dry_run);
    manager::execute(hooked).await?;
    assert_eq!(
        run(hooked).await?.1.as_deref(),
        Some(format!("hook playlist.synced for #{playlist}").as_str())
    );

    // A changed file takes the trust away until it's trusted again
    std::fs::write(dir.join("plugin.js"), format!("{SCRIPT}\n// changed")).unwrap();
    app.post(format!("{base}/verify"))
        .acting_as(&admin)
        .await
        .assert_redirect();
    let plugin = manager::reload(plugin.id).await?;
    assert_eq!(plugin.integrity_status, "changed");
    assert!(!plugin.can_run());
    Ok(())
}

#[laravel::test]
async fn plugins_read_saved_health_and_ordered_live_failovers(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let admin = user("admin@example.com", true).await?;
    let playlist = insert(
        "playlists",
        Values::new()
            .set("name", "Provider")
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", admin.id),
    )
    .await?;
    let bob = user("bob@example.com", false).await?;
    let other = insert(
        "playlists",
        Values::new()
            .set("name", "Private")
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", bob.id),
    )
    .await?;
    let master = channel(&admin, playlist, "Main", None, false).await?;
    let a = channel(&admin, playlist, "A", None, false).await?;
    let b = channel(&admin, playlist, "B", None, false).await?;
    channel(&admin, playlist, "Film", None, true).await?;
    db::table("channels")
        .filter(col("id").eq(a))
        .update(Values::new().set("enabled", false).set("last_scrubber_live", false))
        .await?;
    for (sort, backup) in [(2, a), (1, b)] {
        insert(
            "channel_failovers",
            Values::new()
                .set("user_id", admin.id)
                .set("channel_id", master)
                .set("channel_failover_id", backup)
                .set("sort", sort),
        )
        .await?;
    }
    let folder = tempfile::tempdir().unwrap();
    let dir = folder.path().join("test-inventory");
    write_plugin(
        &dir,
        &manifest("test-inventory", &["db_read", "hook_subscriptions", "queue_jobs"]),
    );
    std::fs::write(dir.join("plugin.js"), r#"
export function runAction(action, payload, ctx) {
    const page = { playlist_id: payload.playlist, is_vod: false, with: ['health', 'failovers'] };
    const first = ctx.channels.list({ ...page, limit: 1 });
    if (first.length !== 1 || first[0].failover_ids.join() !== [payload.b, payload.a].join())
        throw new Error('Wrong failover order');
    const rest = ctx.channels.list({ ...page, after_id: first[0].id });
    if (rest.length !== 2 || rest[0].enabled || rest[0].health.live !== false || rest[1].health.live !== null)
        throw new Error('Missing or unexpected health');
    if (first[0].fingerprint.length !== 64 || 'url' in first[0] || 'source_id' in first[0]) throw new Error('Unexpected identity fields');
    let denied = false;
    try { ctx.channels.get(payload.a, { with: ['holds'] }); } catch (e) { denied = e.message.includes('live_policy'); }
    if (!denied) throw new Error('Hold reads need live_policy');
    try { ctx.channels.list({ ...page, playlist_id: payload.other }); } catch (e) { return ctx.success('denied'); }
    throw new Error('Foreign playlist');
}
"#).unwrap();
    let plugin = manager::register(&dir, "local_dev").await?;
    manager::trust(&plugin, admin.id, None)
        .await
        .map_err(laravel::Error::msg)?;
    let plugin = manager::set_enabled(&plugin, true).await.map_err(laravel::Error::msg)?;
    let id = manager::queue_run(
        &plugin,
        manager::Kind::Action("files".to_owned()),
        json!({"playlist":playlist,"a":a,"b":b,"other":other}),
        "manual",
        false,
        Some(admin.id),
    )
    .await?;
    manager::execute(id).await?;
    let (status, summary, _) = run(id).await?;
    assert_eq!(status, "completed", "{summary:?}");
    assert_eq!(summary.as_deref(), Some("denied"));
    Ok(())
}

#[laravel::test]
async fn a_plugin_can_only_use_what_it_declares(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let admin = user("admin@example.com", true).await?;
    let playlist = insert(
        "playlists",
        Values::new()
            .set("name", "Provider")
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", admin.id),
    )
    .await?;
    let espn = channel(&admin, playlist, "ESPN", None, false).await?;

    let folder = tempfile::tempdir().unwrap();
    let dir = folder.path().join("reader");
    write_plugin(
        &dir,
        &manifest("reader", &["db_read", "hook_subscriptions", "queue_jobs"]),
    );
    let plugin = manager::register(&dir, "local_dev").await?;
    manager::trust(&plugin, admin.id, None)
        .await
        .map_err(laravel::Error::msg)?;
    let plugin = manager::set_enabled(&plugin, true).await.map_err(laravel::Error::msg)?;

    let id = manager::queue_run(
        &plugin,
        manager::Kind::Action("write_anyway".to_owned()),
        json!({"channel_id": espn}),
        "manual",
        false,
        Some(admin.id),
    )
    .await?;
    manager::execute(id).await?;
    let (status, summary, _) = run(id).await?;
    assert_eq!(status, "failed");
    assert!(summary.unwrap_or_default().contains("db_write"));
    assert_eq!(station(espn).await?, None);

    // Nor reach the network
    let id = manager::queue_run(
        &plugin,
        manager::Kind::Action("sync".to_owned()),
        json!({"playlist_id": playlist}),
        "manual",
        false,
        Some(admin.id),
    )
    .await?;
    manager::execute(id).await?;
    let (status, summary, _) = run(id).await?;
    assert_eq!(status, "failed");
    assert!(summary.unwrap_or_default().contains("network_egress"));
    Ok(())
}

#[laravel::test]
async fn a_manifest_for_the_old_php_host_is_refused(_app: Application) -> laravel::Result<()> {
    let folder = tempfile::tempdir().unwrap();
    let dir = folder.path().join("old");
    let mut old = manifest("old", &["db_read", "hook_subscriptions", "queue_jobs"]);
    old["api_version"] = json!("1.0.0");
    old["entrypoint"] = json!("Plugin.php");
    write_plugin(&dir, &old);
    let plugin = manager::register(&dir, "local_dev").await?;
    assert_eq!(plugin.validation_status, "invalid");
    let errors = plugin.validation_errors.clone().unwrap_or_default().to_string();
    assert!(errors.contains("api_version"), "{errors}");
    assert!(manager::trust(&plugin, 1, None).await.is_err());
    Ok(())
}

#[laravel::test]
async fn plugin_state_is_versioned_scoped_and_respects_dry_runs(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let admin = user("admin@example.com", true).await?;
    let other = user("other@example.com", false).await?;
    let folder = tempfile::tempdir().unwrap();
    let dir = folder.path().join("test-state");
    write_plugin(
        &dir,
        &manifest("test-state", &["plugin_state", "hook_subscriptions", "queue_jobs"]),
    );
    std::fs::write(dir.join("plugin.js"), r#"
export function runAction(action, payload, ctx) {
    const before = ctx.state.read();
    if (before.revision !== payload.revision) throw new Error('State leaked or a dry run wrote data');
    if (ctx.dryRun) {
        // The JSON quotes put this string two bytes over the size limit.
        let rejected = false;
        try { ctx.state.replace(before.revision, 'x'.repeat(4 * 1024 * 1024)); }
        catch (e) { rejected = e.message.includes('4 MiB'); }
        if (!rejected) throw new Error('Oversized state was accepted');
    }
    const saved = ctx.state.replace(before.revision, { cursor: payload.cursor });
    if (saved.dry_run !== ctx.dryRun || saved.revision !== before.revision + (ctx.dryRun ? 0 : 1))
        throw new Error('Wrong revision');
    if (!ctx.dryRun) {
        try { ctx.state.replace(before.revision, {}); } catch (e) {
            if (ctx.state.read().value.cursor === payload.cursor && e.message.includes('changed')) return ctx.success('ok');
        }
        throw new Error('Stale write');
    }
    return ctx.success('ok');
}
"#).unwrap();
    let plugin = manager::register(&dir, "local_dev").await?;
    manager::trust(&plugin, admin.id, None)
        .await
        .map_err(laravel::Error::msg)?;
    let plugin = manager::set_enabled(&plugin, true).await.map_err(laravel::Error::msg)?;
    for (owner, revision, cursor, preview) in [
        (admin.id, 0, 1, false),
        (admin.id, 1, 3, true),
        (other.id, 0, 7, false),
        (admin.id, 1, 9, false),
    ] {
        let id = manager::queue_run(
            &plugin,
            manager::Kind::Action("files".to_owned()),
            json!({"cursor":cursor,"revision":revision}),
            "manual",
            preview,
            Some(owner),
        )
        .await?;
        manager::execute(id).await?;
        let (status, summary, _) = run(id).await?;
        assert_eq!(status, "completed", "{summary:?}");
        assert_eq!(summary.as_deref(), Some("ok"));
    }

    // Another plugin of the same user has a state of its own, and one that didn't ask can't keep any
    let reader = folder.path().join("test-state-reader");
    write_plugin(
        &reader,
        &manifest(
            "test-state-reader",
            &["plugin_state", "hook_subscriptions", "queue_jobs"],
        ),
    );
    std::fs::write(
        reader.join("plugin.js"),
        r#"
export function runAction(action, payload, ctx) {
    const state = ctx.state.read();
    if (state.revision !== 0 || state.value !== null) throw new Error('State leaked between plugins');
    try { ctx.channels.list({ playlist_id: 1 }); } catch (e) {
        if (e.message.includes('db_read')) return ctx.success('denied');
    }
    throw new Error('State gave access to channels');
}
"#,
    )
    .unwrap();
    let reader = manager::register(&reader, "local_dev").await?;
    manager::trust(&reader, admin.id, None)
        .await
        .map_err(laravel::Error::msg)?;
    let reader = manager::set_enabled(&reader, true).await.map_err(laravel::Error::msg)?;
    let id = run_files(&reader, admin.id).await?;
    let (status, summary, _) = run(id).await?;
    assert_eq!(status, "completed", "{summary:?}");
    assert_eq!(summary.as_deref(), Some("denied"));

    Ok(())
}

/// Runs the test plugin's `files` action, which writes, reads and deletes its own files.
async fn run_files(plugin: &ExtensionPlugin, user_id: i64) -> laravel::Result<i64> {
    let id = manager::queue_run(
        plugin,
        manager::Kind::Action("files".to_owned()),
        json!({}),
        "manual",
        false,
        Some(user_id),
    )
    .await?;
    manager::execute(id).await?;
    Ok(id)
}

#[laravel::test]
async fn a_plugin_keeps_files_in_its_own_folder(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let admin = user("admin@example.com", true).await?;
    let folder = tempfile::tempdir().unwrap();

    let dir = folder.path().join("cacher");
    write_plugin(
        &dir,
        &manifest(
            "cacher",
            &[
                "filesystem_read",
                "filesystem_write",
                "hook_subscriptions",
                "queue_jobs",
            ],
        ),
    );
    let plugin = manager::register(&dir, "local_dev").await?;
    manager::trust(&plugin, admin.id, None)
        .await
        .map_err(laravel::Error::msg)?;
    let plugin = manager::set_enabled(&plugin, true).await.map_err(laravel::Error::msg)?;
    let id = run_files(&plugin, admin.id).await?;
    let (status, summary, _) = run(id).await?;
    assert_eq!(status, "completed", "{summary:?}");
    // Written, read back, a missing file is null, and deleted
    assert_eq!(summary.as_deref(), Some("3 true true true"));
    let result = app::models::ExtensionPluginRun::query()
        .filter(app::models::ExtensionPluginRun::id.eq(id))
        .first()
        .await?
        .and_then(|run| run.result)
        .unwrap_or_default();
    assert!(result.to_string().contains("valid plugin file name"), "{result}");

    // Without the permissions, it can't
    let dir = folder.path().join("nofiles");
    write_plugin(&dir, &manifest("nofiles", &["hook_subscriptions", "queue_jobs"]));
    let plugin = manager::register(&dir, "local_dev").await?;
    manager::trust(&plugin, admin.id, None)
        .await
        .map_err(laravel::Error::msg)?;
    let plugin = manager::set_enabled(&plugin, true).await.map_err(laravel::Error::msg)?;
    let id = run_files(&plugin, admin.id).await?;
    let (status, summary, _) = run(id).await?;
    assert_eq!(status, "failed");
    assert!(summary.unwrap_or_default().contains("filesystem_write"));
    Ok(())
}

#[laravel::test]
async fn plugins_page_through_only_their_users_imported_guide(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let admin = user("admin@example.com", true).await?;
    let other = user("other@example.com", false).await?;
    let uuid = laravel::str::uuid();
    let guide = insert(
        "epgs",
        Values::new()
            .set("name", "Guide")
            .set("uuid", uuid)
            .set("url", "https://provider.test/secret")
            .set("user_id", admin.id),
    )
    .await?;
    let foreign = insert(
        "epgs",
        Values::new()
            .set("name", "Private")
            .set("uuid", laravel::str::uuid())
            .set("user_id", other.id),
    )
    .await?;
    for name in ["First", "Second"] {
        insert(
            "epg_channels",
            Values::new()
                .set("user_id", admin.id)
                .set("epg_id", guide)
                .set("name", name)
                .set("channel_id", name)
                .set("additional_display_names", json!(["Alias"])),
        )
        .await?;
    }
    let disk = laravel::storage::disk("local")?;
    disk.put(
        &format!("epg/{uuid}/epg.xml"),
        b"<tv date=\"20261224000000 +0000\"></tv>".to_vec(),
    )
    .await?;
    let folder = tempfile::tempdir().unwrap();
    let dir = folder.path().join("test-guides");
    write_plugin(
        &dir,
        &manifest("test-guides", &["db_read", "hook_subscriptions", "queue_jobs"]),
    );
    std::fs::write(dir.join("plugin.js"), r#"
export function runAction(action, payload, ctx) {
    const first = ctx.epgs.channels(payload.guide, { limit: 1 });
    if (first.xmltv_date !== '20261224000000 +0000' || first.channels.length !== 1 || first.url !== undefined)
        throw new Error('Unexpected guide metadata');
    const second = ctx.epgs.channels(payload.guide, { after_id: first.channels[0].id });
    if (second.channels.length !== 1 || second.channels[0].name !== 'Second' || second.channels[0].additional_display_names[0] !== 'Alias')
        throw new Error('Page or alias missing');
    try { ctx.epgs.channels(payload.foreign); } catch (e) { return ctx.success(e.message); }
    throw new Error('Another user\'s guide was accessible');
}
"#).unwrap();
    let plugin = manager::register(&dir, "local_dev").await?;
    manager::trust(&plugin, admin.id, None)
        .await
        .map_err(laravel::Error::msg)?;
    let plugin = manager::set_enabled(&plugin, true).await.map_err(laravel::Error::msg)?;
    let id = manager::queue_run(
        &plugin,
        manager::Kind::Action("files".to_owned()),
        json!({"guide":guide, "foreign":foreign}),
        "manual",
        false,
        Some(admin.id),
    )
    .await?;
    manager::execute(id).await?;
    let (status, summary, _) = run(id).await?;
    assert_eq!(status, "completed", "{summary:?}");
    assert_eq!(summary.as_deref(), Some("Guide not found."));
    Ok(())
}

/// A YouTubearr-like plugin: a guide of its own, the channels it made, and a scheduled refresh.
const MANAGED_SCRIPT: &str = r#"
export function runAction(action, payload, ctx) {
    if (action === 'refresh') {
        return ctx.success(`scheduled ${payload.source}`);
    }
    if (action === 'cleanup') {
        const ids = ctx.channels.listOwned().map((channel) => channel.id);
        ctx.channels.deleteOwned(ids);
        ctx.epg.delete();
        return ctx.success(`removed ${ids.length}`);
    }
    const epg = ctx.epg.ensure('YouTubearr');
    const again = ctx.epg.ensure('YouTubearr');
    const guide = ctx.epg.upsertChannel({ channel_id: 'yt.nasa', display_name: 'NASA Live' });
    const channel = ctx.channels.create({
        title: 'NASA Live',
        url: 'https://www.youtube.com/watch?v=abcdefghijk',
        playlist_id: Number(payload.playlist_id),
        group: 'YouTube Live',
        channel: 5,
        epg_channel_id: guide.id,
    });
    ctx.channels.updateOwned(channel.id, { title: 'NASA TV', sort: 7 });
    let foreign = 'refused';
    try {
        ctx.channels.updateOwned(Number(payload.other_id), { title: 'Taken' });
        foreign = 'updated';
    } catch (error) {
        foreign = 'refused';
    }
    let lookup = 'refused';
    try {
        ctx.youtube.metadata('https://example.com/watch?v=abcdefghijk');
        lookup = 'looked up';
    } catch (error) {
        lookup = String(error.message);
    }
    ctx.epg.writeXmltv('<?xml version="1.0"?><tv><channel id="yt.nasa"/></tv>', { channels: 1, programmes: 0 });
    const owned = ctx.channels.listOwned();
    return ctx.success(`${epg.created} ${again.created} ${owned.length} ${owned[0].title} ${foreign}`, { lookup });
}

export function runHook(hook, payload, ctx) {
    return ctx.success('none');
}
"#;

fn managed_manifest(id: &str) -> Value {
    json!({
        "id": id,
        "name": "YouTubearr",
        "version": "2.0.0",
        "api_version": "2.0.0",
        "description": "YouTube live channels.",
        "entrypoint": "plugin.js",
        "capabilities": ["scheduled"],
        "permissions": ["db_read", "db_write", "yt_dlp", "scheduled_runs", "queue_jobs"],
        "settings": [
            {"id": "auto_refresh", "label": "Auto refresh", "type": "boolean", "default": false},
            {"id": "refresh_cron", "label": "Refresh schedule", "type": "cron", "default": "* * * * *"},
        ],
        "schedules": [
            {"action": "refresh", "enabled_setting": "auto_refresh", "cron_setting": "refresh_cron"},
        ],
        "actions": [
            {"id": "build", "label": "Build", "fields": [
                {"id": "playlist_id", "label": "Playlist", "type": "number"},
                {"id": "other_id", "label": "Other", "type": "number"},
            ]},
            {"id": "refresh", "label": "Refresh", "fields": []},
            {"id": "cleanup", "label": "Clean up", "fields": []},
        ],
    })
}

#[laravel::test]
async fn a_plugin_manages_its_own_channels_guide_and_schedule(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let admin = user("admin@example.com", true).await?;
    let playlist = insert(
        "playlists",
        Values::new()
            .set("name", "Provider")
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", admin.id),
    )
    .await?;
    let other = channel(&admin, playlist, "ESPN", None, false).await?;

    let folder = tempfile::tempdir().unwrap();
    let dir = folder.path().join("youtubearr");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("plugin.json"),
        serde_json::to_string_pretty(&managed_manifest("youtubearr")).unwrap(),
    )
    .unwrap();
    std::fs::write(dir.join("plugin.js"), MANAGED_SCRIPT).unwrap();
    let plugin = manager::register(&dir, "local_dev").await?;
    assert_eq!(plugin.validation_status, "valid", "{:?}", plugin.validation_errors);
    manager::trust(&plugin, admin.id, None)
        .await
        .map_err(laravel::Error::msg)?;
    let plugin = manager::set_enabled(&plugin, true).await.map_err(laravel::Error::msg)?;

    let id = manager::queue_run(
        &plugin,
        manager::Kind::Action("build".to_owned()),
        json!({"playlist_id": playlist, "other_id": other}),
        "manual",
        false,
        Some(admin.id),
    )
    .await?;
    manager::execute(id).await?;
    let (status, summary, _) = run(id).await?;
    assert_eq!(status, "completed", "{summary:?}");
    // The guide made once, its channel renamed, and a channel it didn't make left alone
    assert_eq!(summary.as_deref(), Some("true false 1 NASA TV refused"));
    let result = app::models::ExtensionPluginRun::query()
        .filter(app::models::ExtensionPluginRun::id.eq(id))
        .first()
        .await?
        .and_then(|run| run.result)
        .unwrap_or_default();
    assert!(result.to_string().contains("https YouTube URLs"), "{result}");
    let epg_status = db::table("epgs")
        .filter(col("url").eq("https://youtubearr.local/epg"))
        .value::<String>("status")
        .await?;
    assert_eq!(epg_status.as_deref(), Some("completed"));
    let group = db::table("groups")
        .filter(col("playlist_id").eq(playlist))
        .value::<String>("name")
        .await?;
    assert_eq!(group.as_deref(), Some("YouTube Live"));

    // A cron setting must be a cron expression
    let fields = plugin.settings_fields();
    let mut submitted = serde_json::Map::new();
    submitted.insert("refresh_cron".to_owned(), json!("every minute"));
    let errors = manager::validate_fields(&fields, &submitted, admin.id)
        .await?
        .unwrap_err();
    assert_eq!(errors[0].0, "refresh_cron");
    submitted.insert("refresh_cron".to_owned(), json!(" */5 * * * * "));
    let saved = manager::validate_fields(&fields, &submitted, admin.id).await?.unwrap();
    assert_eq!(saved["refresh_cron"], json!("*/5 * * * *"));

    // The schedule waits for its setting
    assert_eq!(manager::run_due_schedules().await?, 0);
    let mut settings = serde_json::Map::new();
    settings.insert("auto_refresh".to_owned(), json!(true));
    settings.insert("refresh_cron".to_owned(), json!("* * * * *"));
    manager::save_settings(&plugin, settings).await?;
    assert_eq!(manager::run_due_schedules().await?, 1);
    // A run still pending isn't queued twice
    assert_eq!(manager::run_due_schedules().await?, 0);
    let scheduled = latest_run().await?;
    manager::execute(scheduled).await?;
    let (status, summary, _) = run(scheduled).await?;
    assert_eq!(status, "completed", "{summary:?}");
    assert_eq!(summary.as_deref(), Some("scheduled schedule"));

    let id = manager::queue_run(
        &plugin,
        manager::Kind::Action("cleanup".to_owned()),
        json!({}),
        "manual",
        false,
        Some(admin.id),
    )
    .await?;
    manager::execute(id).await?;
    let (status, summary, _) = run(id).await?;
    assert_eq!(status, "completed", "{summary:?}");
    assert_eq!(summary.as_deref(), Some("removed 1"));
    assert!(
        !db::table("epgs")
            .filter(col("url").eq("https://youtubearr.local/epg"))
            .exists()
            .await?
    );
    assert!(db::table("channels").filter(col("id").eq(other)).exists().await?);
    Ok(())
}

#[laravel::test]
async fn plugins_request_only_selected_live_probes_and_saved_maps(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let admin = user("admin@example.com", true).await?;
    let playlist = insert(
        "playlists",
        Values::new()
            .set("name", "Provider")
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", admin.id),
    )
    .await?;
    let live = channel(&admin, playlist, "Live", None, false).await?;
    let vod = channel(&admin, playlist, "Movie", None, true).await?;
    let guide = insert(
        "epgs",
        Values::new()
            .set("uuid", laravel::str::uuid())
            .set("user_id", admin.id)
            .set("name", "Guide"),
    )
    .await?;
    let map = insert(
        "epg_maps",
        Values::new()
            .set("uuid", laravel::str::uuid())
            .set("user_id", admin.id)
            .set("playlist_id", playlist)
            .set("epg_id", guide)
            .set("status", "completed")
            .set("name", "Map"),
    )
    .await?;
    let folder = tempfile::tempdir().unwrap();
    let dir = folder.path().join("test-jobs");
    write_plugin(
        &dir,
        &manifest(
            "test-jobs",
            &[
                "db_read",
                "db_write",
                "network_egress",
                "playlist_jobs",
                "hook_subscriptions",
                "queue_jobs",
            ],
        ),
    );
    std::fs::write(
        dir.join("plugin.js"),
        r#"
export function runAction(action, payload, ctx) {
    const maps = ctx.jobs.epgMaps(payload.playlist);
    if (maps.length !== 1 || maps[0].id !== payload.map) throw new Error('Unexpected maps');
    for (const ids of [[], [payload.live, payload.live], [payload.vod], [payload.live, payload.vod]]) {
        try { ctx.jobs.probeLive(payload.playlist, ids); } catch (e) { continue; }
        throw new Error('Invalid channel selection');
    }
    const probe = ctx.jobs.probeLive(payload.playlist, [payload.live]);
    const run = ctx.jobs.runEpgMap(payload.map);
    if (run.queued === ctx.dryRun || probe.queued === ctx.dryRun) throw new Error('Incorrect mode');
    if (!ctx.dryRun && !ctx.jobs.runEpgMap(payload.map).busy) throw new Error('Duplicate map run');
    if (!ctx.dryRun && !ctx.jobs.probeLive(payload.playlist, [payload.live]).busy) throw new Error('Dropped probe reported as queued');
}
"#,
    )
    .unwrap();
    let plugin = manager::register(&dir, "local_dev").await?;
    manager::trust(&plugin, admin.id, None)
        .await
        .map_err(laravel::Error::msg)?;
    let plugin = manager::set_enabled(&plugin, true).await.map_err(laravel::Error::msg)?;
    for preview in [true, false] {
        let id = manager::queue_run(
            &plugin,
            manager::Kind::Action("files".to_owned()),
            json!({"playlist":playlist, "live":live,"vod":vod,"map":map}),
            "manual",
            preview,
            Some(admin.id),
        )
        .await?;
        manager::execute(id).await?;
        let (status, summary, _) = run(id).await?;
        assert_eq!(status, "completed", "{summary:?}");
        if preview {
            queue.assert_not_pushed::<app::jobs::ProbePluginChannels>();
            queue.assert_not_pushed::<app::jobs::StartEpgMap>();
        }
    }
    queue.assert_pushed_where::<app::jobs::ProbePluginChannels>(|job| job.ids == vec![live] && job.user_id == admin.id);
    queue.assert_pushed_where::<app::jobs::StartEpgMap>(|job| job.epg_map_id == map);
    Ok(())
}

#[laravel::test]
async fn a_schedule_must_name_a_declared_action(_app: Application) -> laravel::Result<()> {
    let folder = tempfile::tempdir().unwrap();
    let dir = folder.path().join("badschedule");
    std::fs::create_dir_all(&dir).unwrap();
    let mut bad = managed_manifest("badschedule");
    bad["schedules"] = json!([{"action": "missing", "cron": "not a cron"}]);
    std::fs::write(dir.join("plugin.json"), serde_json::to_string_pretty(&bad).unwrap()).unwrap();
    std::fs::write(dir.join("plugin.js"), MANAGED_SCRIPT).unwrap();
    let plugin = manager::register(&dir, "local_dev").await?;
    assert_eq!(plugin.validation_status, "invalid");
    let errors = plugin.validation_errors.clone().unwrap_or_default().to_string();
    assert!(errors.contains("missing"), "{errors}");
    Ok(())
}

#[laravel::test]
async fn live_selection_checks_scope_staleness_and_native_ranking(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let admin = user("admin@example.com", true).await?;
    let playlist = insert(
        "playlists",
        Values::new()
            .set("name", "Provider")
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", admin.id),
    )
    .await?;
    db::table("playlists")
        .filter(col("id").eq(playlist))
        .update(
            Values::new()
                .set(
                    "auto_merge_config",
                    json!({"prefer_catchup_as_primary":true,"merge_key":"tmdb_id","check_resolution":true}),
                )
                .set("auto_merge_deactivate_failover", true),
        )
        .await?;
    let a = channel(&admin, playlist, "Main", None, false).await?;
    let b = channel(&admin, playlist, "Catchup", None, false).await?;
    let c = channel(&admin, playlist, "Regional", None, false).await?;
    let vod = channel(&admin, playlist, "Movie", None, true).await?;
    db::table("channels")
        .filter(col("id").eq(b))
        .update(Values::new().set("catchup", "7"))
        .await?;
    let manual = channel(&admin, playlist, "Manual", None, false).await?;
    db::table("channels")
        .filter(col("id").eq(manual))
        .update(Values::new().set("can_merge", false))
        .await?;
    let folder = tempfile::tempdir().unwrap();
    let dir = folder.path().join("test-policy");
    write_plugin(
        &dir,
        &manifest(
            "test-policy",
            &["db_read", "db_write", "live_policy", "hook_subscriptions", "queue_jobs"],
        ),
    );
    std::fs::write(dir.join("plugin.js"), r#"
export function runAction(action, payload, ctx) {
    const service = { playlist_id: payload.playlist, channel: 101, stream_id: '101.test', candidates: [payload.a, payload.b], hold: [payload.c] };
    if (payload.tie) {
        const plan = ctx.channels.planLive({ ...service, candidates: [payload.a, payload.b, payload.c], hold: [] });
        if (plan.primary !== payload.b || plan.failovers.join() !== [payload.a, payload.c].join())
            throw new Error('A disabled backup displaced the active chain');
        return ctx.success('stable');
    }
    if (payload.recover) {
        const recovery = { ...service, candidates: [payload.a, payload.b, payload.c], hold: [] };
        const plan = ctx.channels.planLive(recovery);
        if (plan.primary !== payload.a) throw new Error('Unsorted recovery displaced the healthy backup');
        if (!plan.failovers.includes(payload.c)) throw new Error('Recovery failed');
        ctx.channels.applyLive(recovery, plan.revision);
        return ctx.success('recovered');
    }
    for (const ids of [[payload.a, payload.a], [payload.vod], [payload.manual], []]) {
        try { ctx.channels.planLive({ ...service, candidates: ids }); } catch (e) { continue; }
        throw new Error('Invalid selection accepted');
    }
    const plan = ctx.channels.planLive(service);
    if (plan.applied || plan.primary !== payload.b || plan.failovers.join() !== String(payload.a))
        throw new Error('Native selection failed');
    const result = ctx.channels.applyLive(service, plan.revision);
    if (result.applied === ctx.dryRun) throw new Error('Incorrect apply mode');
    if (ctx.dryRun) return ctx.success('preview');
    const same = ctx.channels.planLive(service);
    if (same.changed.length || same.links_changed) throw new Error('A second plan should be empty');
    try { ctx.channels.applyLive(service, plan.revision); } catch (e) {
        if (e.message.includes('changed')) return ctx.success('stale');
    }
    throw new Error('Old revision accepted');
}
"#).unwrap();
    let plugin = manager::register(&dir, "local_dev").await?;
    manager::trust(&plugin, admin.id, None)
        .await
        .map_err(laravel::Error::msg)?;
    let plugin = manager::set_enabled(&plugin, true).await.map_err(laravel::Error::msg)?;
    for preview in [true, false] {
        let id = manager::queue_run(
            &plugin,
            manager::Kind::Action("files".to_owned()),
            json!({"playlist":playlist,"a":a,"b":b,"c":c,"vod":vod,"manual":manual}),
            "manual",
            preview,
            Some(admin.id),
        )
        .await?;
        manager::execute(id).await?;
        let (status, summary, _) = run(id).await?;
        assert_eq!(status, "completed", "{summary:?}");
        assert_eq!(summary.as_deref(), Some(if preview { "preview" } else { "stale" }));
        if preview {
            assert_eq!(
                db::table("channel_failovers")
                    .filter(col("channel_id").eq(b))
                    .count()
                    .await?,
                0
            );
            assert_eq!(
                db::table("channels")
                    .filter(col("id").eq(c))
                    .value::<bool>("can_merge")
                    .await?,
                Some(true)
            );
        }
    }
    let selection = db::table("channels")
        .filter(col("id").eq(c))
        .select(["enabled", "can_merge"])
        .first::<(bool, bool)>()
        .await?;
    assert_eq!(selection, Some((false, false)));
    assert_eq!(
        db::table("channel_failovers")
            .filter(col("channel_id").eq(b))
            .value::<i64>("channel_failover_id")
            .await?,
        Some(a)
    );
    // A former primary still has a saved link. Its chain must not outrank
    // the currently enabled primary when catch-up and resolution are tied.
    db::table("channels")
        .filter(col("id").eq(a))
        .update(Values::new().set("catchup", "7"))
        .await?;
    let stale = insert(
        "channel_failovers",
        Values::new()
            .set("user_id", admin.id)
            .set("channel_id", a)
            .set("channel_failover_id", c)
            .set("sort", 1),
    )
    .await?;
    let preview = manager::queue_run(
        &plugin,
        manager::Kind::Action("files".to_owned()),
        json!({"playlist":playlist,"a":a,"b":b,"c":c,"tie":true}),
        "manual",
        true,
        Some(admin.id),
    )
    .await?;
    manager::execute(preview).await?;
    assert_eq!(run(preview).await?.1.as_deref(), Some("stable"));
    db::table("channel_failovers")
        .filter(col("id").eq(stale))
        .delete()
        .await?;
    db::table("channels")
        .filter(col("id").eq(a))
        .update(Values::new().set("catchup", "0"))
        .await?;
    db::table("channels")
        .filter(col("id").eq(b))
        .update(Values::new().set("last_scrubber_live", false))
        .await?;
    let payload = json!({"playlist":playlist,"a":a,"b":b,"c":c,"recover":true});
    // A pre-upgrade chain must allow a healthy backup to take over. An
    // explicit manual link, API metadata or a regex match prevents reversal.
    let incoming = || db::table("channel_failovers").filter(col("channel_id").eq(b) & col("channel_failover_id").eq(a));
    assert_eq!(incoming().value::<i64>("auto_merge_playlist_id").await?, Some(playlist));
    for (state, legacy, metadata, regex, result) in [
        ("processing", true, None, false, "failed"),
        ("completed", false, None, false, "failed"),
        ("completed", true, Some(json!({"source":"api"})), false, "failed"),
        ("completed", true, None, true, "failed"),
        ("completed", true, None, false, "completed"),
    ] {
        incoming()
            .update(
                Values::new()
                    .set("auto_merge_playlist_id", None::<i64>)
                    .set("origin_unknown", legacy)
                    .set("metadata", metadata)
                    .set("regex_matched", regex),
            )
            .await?;
        db::table("playlists")
            .filter(col("id").eq(playlist))
            .update(Values::new().set("status", state))
            .await?;
        let id = manager::queue_run(
            &plugin,
            manager::Kind::Action("files".to_owned()),
            payload.clone(),
            "manual",
            false,
            Some(admin.id),
        )
        .await?;
        manager::execute(id).await?;
        let (status, summary, _) = run(id).await?;
        assert_eq!(status, result, "{summary:?}");
        assert_eq!(incoming().exists().await?, result == "failed");
        assert_eq!(
            db::table("channels")
                .filter(col("id").eq(b))
                .value::<bool>("enabled")
                .await?,
            Some(result == "failed")
        );
        assert_eq!(
            db::table("channels")
                .filter(col("id").eq(c))
                .value::<bool>("can_merge")
                .await?,
            Some(result == "completed")
        );
    }
    Ok(())
}

#[laravel::test]
async fn live_apply_respects_legacy_links_manual_order_and_foreign_owners(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let admin = user("owner@example.com", true).await?;
    let source = |name: &str| {
        Values::new()
            .set("name", name.to_owned())
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", admin.id)
            .set("auto_merge_deactivate_failover", true)
            .set("auto_merge_config", json!({"prefer_catchup_as_primary":true}))
    };
    let playlist = insert("playlists", source("Live")).await?;
    let other = insert("playlists", source("Other")).await?;
    let primary = channel(&admin, playlist, "Primary", None, false).await?;
    let a = channel(&admin, playlist, "A", None, false).await?;
    let b = channel(&admin, playlist, "B", None, false).await?;
    let c = channel(&admin, playlist, "C", None, false).await?;
    db::table("channels")
        .filter(col("id").eq(primary))
        .update(Values::new().set("catchup", "7"))
        .await?;
    db::table("channels")
        .filter(col("id").is_in([a, b, c]))
        .update(Values::new().set("enabled", false))
        .await?;
    for (from, to, sort, owner) in [
        (primary, b, 1, None),
        (primary, a, 2, None),
        (a, b, 4, None),
        (b, c, 6, Some(other)),
        (a, c, 3, Some(playlist)),
    ] {
        insert(
            "channel_failovers",
            Values::new()
                .set("user_id", admin.id)
                .set("channel_id", from)
                .set("channel_failover_id", to)
                .set("sort", sort)
                .set("origin_unknown", from == a && to == b)
                .set("auto_merge_playlist_id", owner),
        )
        .await?;
    }
    // Only the unknown link the selected primary would make is adopted.
    let legacy = insert(
        "channel_failovers",
        Values::new()
            .set("user_id", admin.id)
            .set("channel_id", primary)
            .set("channel_failover_id", c)
            .set("sort", 3)
            .set("origin_unknown", true),
    )
    .await?;
    let protected = || async {
        let rows = app::models::ChannelFailover::query()
            .filter(col("id").ne(legacy))
            .filter(col("auto_merge_playlist_id").is_null() | col("auto_merge_playlist_id").eq(other))
            .order_by("id")
            .get()
            .await?;
        Ok::<_, laravel::Error>(serde_json::to_value(rows).unwrap())
    };
    let initial = protected().await?;
    let folder = tempfile::tempdir().unwrap();
    let dir = folder.path().join("test-ownership");
    write_plugin(
        &dir,
        &manifest(
            "test-ownership",
            &["db_read", "db_write", "live_policy", "hook_subscriptions", "queue_jobs"],
        ),
    );
    std::fs::write(
        dir.join("plugin.js"),
        r#"
export function runAction(action, p, ctx) {
    const service = { playlist_id: p.playlist, channel: 101, stream_id: '101.test', candidates: [p.primary, p.a, p.b, p.c] };
    let refused = false;
    try {
        ctx.channels.planLive({ ...service, candidates: [p.primary, p.a, p.c], hold: [p.b] });
    } catch (e) {
        refused = e.message.includes('protected');
    }
    if (!refused) throw new Error('A hold would leave a protected link active');
    const plan = ctx.channels.planLive(service);
    if (!plan.links_changed || plan.primary !== p.primary || plan.failovers.join() !== [p.b, p.a, p.c].join())
        throw new Error('Wrong planned order');
    ctx.channels.applyLive(service, plan.revision);
    if (!ctx.dryRun && ctx.channels.planLive(service).links_changed) throw new Error('Plan was not stable');
    return ctx.success('ok');
}
"#,
    )
    .unwrap();
    let plugin = manager::register(&dir, "local_dev").await?;
    manager::trust(&plugin, admin.id, None)
        .await
        .map_err(laravel::Error::msg)?;
    let plugin = manager::set_enabled(&plugin, true).await.map_err(laravel::Error::msg)?;
    for dry in [true, false] {
        let id = manager::queue_run(
            &plugin,
            manager::Kind::Action("files".to_owned()),
            json!({"playlist":playlist,"primary":primary,"a":a,"b":b,"c":c}),
            "manual",
            dry,
            Some(admin.id),
        )
        .await?;
        manager::execute(id).await?;
        let (status, summary, _) = run(id).await?;
        assert_eq!(status, "completed", "{summary:?}");
        assert_eq!(protected().await?, initial);
        assert_eq!(
            db::table("channel_failovers")
                .filter(col("id").eq(legacy))
                .value::<bool>("origin_unknown")
                .await?,
            Some(dry)
        );
        let owned = db::table("channel_failovers")
            .filter(col("auto_merge_playlist_id").eq(playlist))
            .select(["channel_id", "channel_failover_id"])
            .get::<(i64, i64)>()
            .await?;
        assert_eq!(owned, vec![(if dry { a } else { primary }, c)]);
    }
    Ok(())
}

#[laravel::test]
async fn explicit_merge_choices_take_back_plugin_holds(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let admin = user("admin@example.com", true).await?;
    let other = user("other@example.com", false).await?;
    let playlist = insert(
        "playlists",
        Values::new()
            .set("name", "Provider")
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", admin.id),
    )
    .await?;
    let main = channel(&admin, playlist, "Main", None, false).await?;
    let backup = channel(&admin, playlist, "Backup", None, false).await?;
    let dir = tempfile::tempdir().unwrap();
    let install = async |name: &str| -> laravel::Result<ExtensionPlugin> {
        let folder = dir.path().join(name);
        write_plugin(
            &folder,
            &manifest(
                name,
                &["db_read", "db_write", "live_policy", "hook_subscriptions", "queue_jobs"],
            ),
        );
        std::fs::write(
            folder.join("plugin.js"),
            r#"
export function runAction(action, p, ctx) {
    const service = { playlist_id: p.playlist, channel: 101, stream_id: '101.test', candidates: [p.main] };
    const release = { ...service, candidates: [p.main, p.backup] };
    if (p.hold) {
        const selection = { ...service, hold: [p.backup] };
        ctx.channels.applyLive(selection, ctx.channels.planLive(selection).revision);
    }
    const options = { with: ['holds'] };
    const page = ctx.channels.list({ ...options, playlist_id: p.playlist, after_id: p.main });
    if ('held_by_this_plugin' in ctx.channels.get(p.backup) ||
        ctx.channels.get(p.main, options).held_by_this_plugin !== false ||
        ctx.channels.get(p.backup, options).held_by_this_plugin !== p.hold ||
        page.length !== 1 || page[0].held_by_this_plugin !== p.hold)
        throw new Error('Incorrect hold visibility');
    if (p.hold) return ctx.success(ctx.channels.planLive(release).revision);
    for (const attempt of [() => ctx.channels.planLive(release), () => ctx.channels.applyLive(release, p.revision)]) {
        try { attempt(); } catch (e) { if (e.message.includes('Merge eligibility')) continue; throw e; }
        throw new Error('Recovered a protected channel');
    }
    return ctx.success('protected');
}
"#,
        )
        .unwrap();
        let plugin = manager::register(&folder, "local_dev").await?;
        manager::trust(&plugin, admin.id, None)
            .await
            .map_err(laravel::Error::msg)?;
        manager::set_enabled(&plugin, true).await.map_err(laravel::Error::msg)
    };
    let owner = install("hold-owner").await?;
    let observer = install("hold-observer").await?;
    let check = async |plugin: &ExtensionPlugin, hold: bool, revision: &str| -> laravel::Result<String> {
        let id = manager::queue_run(
            plugin,
            manager::Kind::Action("files".to_owned()),
            json!({"main":main,"backup":backup,"playlist":playlist,"hold":hold,"revision":revision}),
            "manual",
            false,
            Some(admin.id),
        )
        .await?;
        manager::execute(id).await?;
        let (status, summary, _) = run(id).await?;
        assert_eq!(status, "completed", "{summary:?}");
        Ok(summary.unwrap())
    };
    let held = || db::table("extension_plugin_channel_holds").filter(col("channel_id").eq(backup));
    let row = || db::table("channels").filter(col("id").eq(backup));
    let revision = check(&owner, true, "").await?;
    assert_eq!(check(&observer, false, &revision).await?, "protected");
    app.put(format!("/channels/{backup}/flags"))
        .acting_as(&other)
        .json(json!({"can_merge":false}))
        .await
        .assert_not_found();
    // The edit form posts all of its switches even when only the title changed.
    app.put(format!("/channels/{backup}"))
        .acting_as(&admin)
        .json(json!({"title_custom":"Local name","can_merge":false}))
        .await
        .assert_redirect();
    assert!(held().exists().await?);
    app.post("/channels/disable-merge")
        .acting_as(&admin)
        .json(json!({"keys":[backup.to_string()]}))
        .await
        .assert_redirect();
    assert!(!held().exists().await?);
    assert_eq!(check(&owner, false, &revision).await?, "protected");
    assert_eq!(row().value::<bool>("can_merge").await?, Some(false));

    for (path, choice) in [("/flags", false), ("", true), ("/flags", true)] {
        app.post("/channels/enable-merge")
            .acting_as(&admin)
            .json(json!({"keys":[backup.to_string()]}))
            .await
            .assert_redirect();
        let revision = check(&owner, true, "").await?;
        app.put(format!("/channels/{backup}{path}"))
            .acting_as(&admin)
            .json(json!({"can_merge":choice}))
            .await
            .assert_redirect();
        assert!(!held().exists().await?);
        assert_eq!(row().value::<bool>("can_merge").await?, Some(choice));
        if choice {
            app.put(format!("/channels/{backup}/flags"))
                .acting_as(&admin)
                .json(json!({"can_merge":false}))
                .await
                .assert_redirect();
        }
        assert_eq!(check(&owner, false, &revision).await?, "protected");
    }
    app.post("/channels/enable-merge")
        .acting_as(&admin)
        .json(json!({"keys":[backup.to_string()]}))
        .await
        .assert_redirect();
    check(&owner, true, "").await?;
    drop(dir);
    let error = app::plugins::installs::uninstall(&owner, true).await.unwrap_err();
    assert!(error.to_string().contains("still holds live channels"), "{error}");
    assert!(held().exists().await?);
    Ok(())
}
