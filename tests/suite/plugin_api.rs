//! The plugin API's reads, writes and jobs, each called from a plugin's script: only the run's
//! user's records, a change of several channels made whole or not at all, a job reported busy
//! rather than dropped, and the hooks that tell a plugin its job finished.

use app::epg::mapping::{self, MapContext};
use app::jobs::{ProbePluginChannels, ProcessChannelScrubber};
use app::models::User;
use app::playlist::sync_listener::{self, Synced};
use app::plugins::{manager, manifest};
use app::support::{app_time, plugin_hooks};
use laravel::broadcast;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

const ALL: &[&str] = &[
    "db_read",
    "db_write",
    "queue_jobs",
    "network_egress",
    "playlist_jobs",
    "hook_subscriptions",
    "plugin_state",
    "tmdb",
];

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn user(email: &str) -> laravel::Result<User> {
    let id = insert(
        "users",
        Values::new()
            .set("name", email)
            .set("email", email)
            .set("password", "unused")
            .set("is_admin", true),
    )
    .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

/// A row with a name and a uuid of the user's, as the playlists and the guides are.
async fn named(table: &str, user: i64, name: &str) -> laravel::Result<i64> {
    let values = Values::new().set("name", name).set("user_id", user);
    insert(
        table,
        if table == "epgs" {
            values.set("uuid", laravel::str::uuid())
        } else {
            values.set("uuid", laravel::str::uuid().to_string())
        },
    )
    .await
}

async fn channel(user: i64, playlist: i64, title: &str, vod: bool) -> laravel::Result<i64> {
    insert(
        "channels",
        Values::new()
            .set("title", title)
            .set("name", title)
            .set("url", format!("http://127.0.0.1:9/{title}"))
            .set("user_id", user)
            .set("playlist_id", playlist)
            .set("enabled", true)
            .set("is_vod", vod),
    )
    .await
}

async fn group(user: i64, playlist: i64, name: &str, kind: &str) -> laravel::Result<i64> {
    insert(
        "groups",
        Values::new()
            .set("name", name)
            .set("user_id", user)
            .set("playlist_id", playlist)
            .set("type", kind),
    )
    .await
}

async fn guide_channel(user: i64, guide: i64, name: &str) -> laravel::Result<i64> {
    insert(
        "epg_channels",
        Values::new()
            .set("user_id", user)
            .set("epg_id", guide)
            .set("name", name)
            .set("channel_id", name),
    )
    .await
}

/// Runs `body` as a plugin's script for the user, which returns the run's result as JSON.
async fn script(user: &User, body: &str, input: Value, kind: manager::Kind) -> laravel::Result<Value> {
    run_script(user, body, input, kind, false).await
}

async fn run_script(
    user: &User,
    body: &str,
    input: Value,
    kind: manager::Kind,
    dry_run: bool,
) -> laravel::Result<Value> {
    let folder = tempfile::tempdir()?;
    let dir = folder.path().join("test-api");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(
        dir.join("plugin.json"),
        json!({
            "id": "test-api",
            "name": "Test",
            "version": "1.0.0",
            "api_version": "2.1.0",
            "entrypoint": "plugin.js",
            "hooks": ["after.epg.map", "channels.probed"],
            "permissions": ALL,
            "actions": [{"id": "go", "label": "Go"}],
        })
        .to_string(),
    )?;
    let source = format!(
        "const attempt = (work) => {{ try {{ return work(); }} catch (error) {{ return error.message; }} }};
         const main = (input, ctx) => {{ {body} }};
         export const runAction = (action, input, ctx) => ctx.success('ok', main(input, ctx));
         export const runHook = (hook, input, ctx) => ctx.success('ok', main(input, ctx));"
    );
    std::fs::write(dir.join("plugin.js"), source)?;
    let plugin = manager::register(&dir, "local_dev").await?;
    manager::trust(&plugin, user.id, None)
        .await
        .map_err(laravel::Error::msg)?;
    let plugin = manager::set_enabled(&plugin, true).await.map_err(laravel::Error::msg)?;
    let run = manager::queue_run(&plugin, kind, input, "manual", dry_run, Some(user.id)).await?;
    manager::execute(run).await?;
    let (status, summary, result): (String, Option<String>, Value) = db::table("extension_plugin_runs")
        .filter(col("id").eq(run))
        .select(["status", "summary", "result"])
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(status, "completed", "{summary:?}");
    Ok(result["data"].clone())
}

fn go() -> manager::Kind {
    manager::Kind::Action("go".to_owned())
}

#[laravel::test]
async fn plugins_list_only_their_users_records(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (admin, other) = (user("admin@example.com").await?, user("other@example.com").await?);
    let mut playlists = Vec::new();
    for owner in [&admin, &other] {
        let playlist = named("playlists", owner.id, "Source").await?;
        playlists.push(playlist);
        named("custom_playlists", owner.id, "Custom").await?;
        named("merged_playlists", owner.id, "Merged").await?;
        named("epgs", owner.id, "Guide").await?;
        insert(
            "stream_profiles",
            Values::new()
                .set("user_id", owner.id)
                .set("name", "Transcode")
                .set("args", "-secret"),
        )
        .await?;
        group(owner.id, playlist, "News", "live").await?;
        group(owner.id, playlist, "Films", "vod").await?;
        channel(owner.id, playlist, "One", false).await?;
    }
    db::table("epgs")
        .update(Values::new().set("url", "http://provider.test/?password=secret"))
        .await?;
    insert(
        "sync_runs",
        Values::new()
            .set("playlist_id", playlists[0])
            .set("user_id", admin.id)
            .set("trigger", "manual")
            .set("status", "running")
            .set("phases", json!([]))
            .set("phase_statuses", json!({}))
            .set("context", json!({})),
    )
    .await?;

    let answer = script(
        &admin,
        "const channel = ctx.channels.list({ playlist_id: input.mine })[0];
         return {
            custom: ctx.customPlaylists.list(), merged: ctx.mergedPlaylists.list(),
            guides: ctx.epgs.list(), profiles: ctx.streamProfiles.list(),
            live: ctx.groups.list({ playlist_id: input.mine, is_vod: false }).map((group) => group.name),
            vod: ctx.groups.list({ playlist_id: input.mine, is_vod: true }).map((group) => group.name),
            playlist: ctx.playlists.get(input.mine),
            plain: 'health' in channel || 'failover_ids' in channel,
            one: ctx.channels.get(channel.id, { with: ['health'] }),
            foreign: ctx.channels.get(input.foreign),
            denied: [attempt(() => ctx.playlists.get(input.theirs)), attempt(() => ctx.groups.list({ playlist_id: input.theirs }))],
            unknown: attempt(() => ctx.channels.list({ playlist_id: input.mine, with: ['url'] })),
         };",
        json!({
            "mine": playlists[0],
            "theirs": playlists[1],
            "foreign": db::table("channels").filter(col("user_id").eq(other.id)).value::<i64>("id").await?,
        }),
        go(),
    )
    .await?;
    for list in ["custom", "merged", "guides", "profiles"] {
        assert_eq!(answer[list].as_array().map(Vec::len), Some(1), "{list}: {answer}");
    }
    assert!(!answer.to_string().contains("secret"), "{answer}");
    assert_eq!(answer["live"], json!(["News"]));
    assert_eq!(answer["vod"], json!(["Films"]));
    assert_eq!(answer["playlist"]["syncing"], true);
    assert_eq!(answer["playlist"]["scrubbing"], false);
    assert_eq!(answer["plain"], false);
    assert_eq!(answer["one"]["health"]["live"], Value::Null);
    assert_eq!(answer["foreign"], Value::Null);
    let refused = format!("Playlist #{} isn't one of this user's playlists.", playlists[1]);
    assert_eq!(answer["denied"], json!([refused, refused]));
    assert_eq!(answer["unknown"], "Channels can't be read with \"url\".");
    Ok(())
}

#[laravel::test]
async fn guarded_channel_batches_reject_stale_or_incomplete_changes(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let admin = user("admin@example.com").await?;
    let playlist = named("playlists", admin.id, "Source").await?;
    let first = channel(admin.id, playlist, "First", false).await?;
    let second = channel(admin.id, playlist, "Second", false).await?;
    let guide = named("epgs", admin.id, "Guide").await?;
    let input = json!({
        "playlist": playlist,
        "group": group(admin.id, playlist, "News", "live").await?,
        "guide": guide_channel(admin.id, guide, "First").await?,
    });
    let body = r#"
        const options = { with: ['revision'] };
        const [a, b] = ctx.channels.list({ ...options, playlist_id: input.playlist });
        const read = id => ctx.channels.get(id, { with: ['health', 'revision'] });
        const first = { id: a.id, if_revision: a.revision, group_id: input.group, epg_channel_id: input.guide };
        const second = { id: b.id, if_revision: b.revision, name_custom: 'Scheduled' };
        const batch = rows => attempt(() => ctx.channels.updateMany(rows));
        const invalid = [
            batch([first, { id: b.id, name_custom: 'Missing' }]),
            batch([first, first]),
            batch([first, { ...second, if_revision: null }]),
            batch([first, { ...second, if_revision: a.revision }]),
            batch([first, { ...second, if_revision: 'invalid' }]),
            batch([first, { id: b.id, if_revision: b.revision }]),
        ];
        const saved = batch([second, first]);
        return { invalid, saved, plain: 'revision' in ctx.channels.get(a.id),
                 before: a.revision, after: read(a.id).revision, name: read(b.id).name_custom };
    "#;
    for dry_run in [true, false] {
        let result = run_script(&admin, body, input.clone(), go(), dry_run).await?;
        assert_eq!(result["plain"], false);
        assert_eq!(result["before"].as_str().unwrap().len(), 64);
        assert!(
            result["invalid"].as_array().unwrap().iter().all(Value::is_string),
            "{result}"
        );
        assert_eq!(result["saved"]["dry_run"], dry_run);
        assert_eq!(result["saved"]["updated"], if dry_run { 0 } else { 2 });
        assert_eq!(result["before"] == result["after"], dry_run);
        assert_eq!(result["name"], if dry_run { Value::Null } else { json!("Scheduled") });
    }
    let result = script(
        &admin,
        r#"
        const read = id => ctx.channels.get(id, { with: ['revision'] });
        const a = read(input.first), b = read(input.second);
        ctx.channels.update(b.id, { if_revision: b.revision, name_custom: 'Manual' });
        const stale = attempt(() => ctx.channels.updateMany([
            { id: a.id, if_revision: a.revision, epg_channel_id: null },
            { id: b.id, if_revision: b.revision, name_custom: 'Scheduled' }
        ]));
        return { stale, unchanged: read(a.id).revision === a.revision, name: read(b.id).name_custom,
                 sameStream: read(b.id).fingerprint === b.fingerprint };
        "#,
        json!({"first": first, "second": second}),
        go(),
    )
    .await?;
    assert_eq!(result["stale"], "Channel metadata changed. Read the channels again.");
    assert_eq!(result["unchanged"], true);
    assert_eq!(result["sameStream"], true);
    assert_eq!(result["name"], "Manual");
    Ok(())
}

#[laravel::test]
async fn a_stale_channel_on_a_later_page_prevents_all_writes(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let admin = user("admin@example.com").await?;
    let playlist = named("playlists", admin.id, "Source").await?;
    let rows = (0..1001)
        .map(|i| {
            Values::new()
                .set("user_id", admin.id)
                .set("playlist_id", playlist)
                .set("title", format!("Channel {i}"))
                .set("name", format!("Channel {i}"))
                .set("url", format!("http://127.0.0.1:9/{i}"))
        })
        .collect::<Vec<_>>();
    db::table("channels").insert(rows).await?;
    let result = script(
        &admin,
        r#"
        const page = after_id => ctx.channels.list({ playlist_id: input.playlist, after_id, with: ['revision'] });
        const rows = page(0);
        rows.push(...page(rows[rows.length - 1].id));
        ctx.channels.update(rows[1000].id, { title_custom: 'Edited' });
        return { stale: attempt(() => ctx.channels.updateMany(
            rows.map(row => ({ id: row.id, if_revision: row.revision, name_custom: 'Scheduled' }))
        )) };
        "#,
        json!({"playlist": playlist}),
        go(),
    )
    .await?;
    assert_eq!(result["stale"], "Channel metadata changed. Read the channels again.");
    assert_eq!(
        db::table("channels")
            .filter(col("name_custom").is_not_null())
            .count()
            .await?,
        0
    );
    Ok(())
}

#[laravel::test]
async fn plugins_match_guides_and_move_channels_all_or_nothing(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let (admin, other) = (user("admin@example.com").await?, user("other@example.com").await?);
    let playlist = named("playlists", admin.id, "Source").await?;
    let elsewhere = named("playlists", admin.id, "Elsewhere").await?;
    let first = channel(admin.id, playlist, "First", false).await?;
    let second = channel(admin.id, playlist, "Second", false).await?;
    let guide = named("epgs", admin.id, "Guide").await?;
    let foreign_guide = named("epgs", other.id, "Guide").await?;

    let answer = script(
        &admin,
        "const refuse = (fields) => attempt(() => ctx.channels.updateMany([{ id: input.second, station_id: 'x' }, { id: input.first, ...fields }]));
         const refused = [{ epg_channel_id: input.foreign }, { group_id: input.vod }, { group_id: input.elsewhere }, { group_id: null }, { url: 'x' }].map(refuse);
         const untouched = ctx.channels.get(input.second).station_id;
         const saved = ctx.channels.updateMany([
            { id: input.second, sort: 2.5 },
            { id: input.first, epg_channel_id: input.match, group_id: input.live, channel: 7 },
         ]);
         const after = ctx.channels.get(input.first);
         ctx.channels.update(input.first, { epg_channel_id: null, channel: null });
         return { refused, untouched, saved, after, cleared: ctx.channels.get(input.first), sorted: ctx.channels.get(input.second).sort };",
        json!({
            "first": first,
            "second": second,
            "match": guide_channel(admin.id, guide, "match").await?,
            "foreign": guide_channel(other.id, foreign_guide, "foreign").await?,
            "live": group(admin.id, playlist, "News", "live").await?,
            "vod": group(admin.id, playlist, "Films", "vod").await?,
            "elsewhere": group(admin.id, elsewhere, "News", "live").await?,
        }),
        go(),
    )
    .await?;
    for refused in answer["refused"].as_array().unwrap() {
        assert!(refused.is_string(), "{answer}");
    }
    assert_eq!(answer["untouched"], Value::Null, "a refused batch wrote nothing");
    assert_eq!(answer["saved"], json!({"updated": 2, "dry_run": false}));
    assert_eq!(answer["after"]["group"], "News");
    assert!(answer["after"]["epg_channel_id"].is_i64(), "{answer}");
    assert_eq!(answer["after"]["channel"], 7);
    assert_eq!(answer["cleared"]["epg_channel_id"], Value::Null);
    assert_eq!(answer["cleared"]["channel"], Value::Null);
    let sort: f64 = db::table("channels")
        .filter(col("id").eq(second))
        .value(db::raw!("sort::float8"))
        .await?
        .or_abort(404)?;
    assert_eq!(sort, 2.5);
    Ok(())
}

#[laravel::test]
async fn plugins_run_a_saved_scrubber_unless_the_playlist_is_busy(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let (admin, other) = (user("admin@example.com").await?, user("other@example.com").await?);
    let playlist = named("playlists", admin.id, "Source").await?;
    let scrubber = insert(
        "channel_scrubbers",
        Values::new()
            .set("name", "Nightly")
            .set("user_id", admin.id)
            .set("playlist_id", playlist),
    )
    .await?;
    let foreign = insert(
        "channel_scrubbers",
        Values::new().set("name", "Theirs").set("user_id", other.id),
    )
    .await?;
    let answer = script(
        &admin,
        "const live = input.live;
         return {
            names: ctx.jobs.scrubbers(input.playlist).map((scrubber) => scrubber.name),
            first: ctx.jobs.runScrubber(input.scrubber),
            again: ctx.jobs.runScrubber(input.scrubber),
            probe: ctx.jobs.probeLive(input.playlist, [live]),
            foreign: attempt(() => ctx.jobs.runScrubber(input.foreign)),
         };",
        json!({
            "playlist": playlist,
            "scrubber": scrubber,
            "foreign": foreign,
            "live": channel(admin.id, playlist, "One", false).await?,
        }),
        go(),
    )
    .await?;
    assert_eq!(answer["names"], json!(["Nightly"]));
    assert_eq!(
        answer["first"],
        json!({"queued": true, "busy": false, "dry_run": false})
    );
    for job in ["again", "probe"] {
        assert_eq!(
            answer[job],
            json!({"queued": false, "busy": true, "dry_run": false}),
            "{job}"
        );
    }
    assert_eq!(answer["foreign"], "Channel scrubber not found.");
    assert_eq!(queue.pushed::<ProcessChannelScrubber>().len(), 1);
    queue.assert_not_pushed::<ProbePluginChannels>();
    Ok(())
}

#[laravel::test]
async fn a_finished_probe_names_what_failed(_app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com").await?;
    let playlist = named("playlists", admin.id, "Source").await?;
    let live = channel(admin.id, playlist, "One", false).await?;
    let hooks = plugin_hooks::fake().await?;
    let job = || ProbePluginChannels {
        playlist_id: playlist,
        user_id: admin.id,
        ids: vec![live],
    };
    job().dispatch_sync().await?;
    let fired = hooks.take();
    assert_eq!(fired.len(), 1, "{fired:?}");
    assert_eq!(fired[0]["hook"], "channels.probed");
    assert_eq!(fired[0]["options"]["dry_run"], false);
    assert_eq!(fired[0]["payload"]["probed_ids"], json!([]));
    assert_eq!(fired[0]["payload"]["failed_ids"], json!([live]));
    assert_eq!(fired[0]["payload"]["error"], Value::Null);
    Ok(())
}

#[laravel::test]
async fn a_finished_map_and_guide_fire_real_runs(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let _broadcasts = broadcast::fake();
    let admin = user("admin@example.com").await?;
    let playlist = named("playlists", admin.id, "Source").await?;
    let guide = named("epgs", admin.id, "Guide").await?;
    let batch = laravel::str::uuid();
    let map = insert(
        "epg_maps",
        Values::new()
            .set("name", "Map")
            .set("uuid", batch)
            .set("user_id", admin.id)
            .set("playlist_id", playlist)
            .set("epg_id", guide)
            .set("status", "processing")
            .set("processing", true),
    )
    .await?;
    db::table("epgs")
        .filter(col("id").eq(guide))
        .update(Values::new().set("status", "completed"))
        .await?;

    let hooks = plugin_hooks::fake().await?;
    let context = MapContext {
        epg_id: guide,
        map_id: map,
        batch_no: batch.to_string(),
        channel_count: 3,
        start: "2026-12-25T10:00:00.000000+00:00".to_owned(),
        queued_at: 0.0,
    };
    mapping::complete(&context, 2, &app_time::timezone(Some("UTC"))).await?;
    sync_listener::completed(Synced::Epg, guide, None).await?;
    let fired = hooks.take();
    let names: Vec<&Value> = fired.iter().map(|hook| &hook["hook"]).collect();
    assert_eq!(names, ["after.epg.map", "epg.synced"]);
    assert!(
        fired.iter().all(|hook| hook["options"]["dry_run"] == false),
        "{fired:?}"
    );
    assert_eq!(fired[0]["payload"]["map_id"], map);
    assert_eq!(fired[0]["payload"]["playlist_id"], playlist);
    assert_eq!(fired[0]["payload"]["mapped"], 2);

    // The hook a map's end fires can't start the same map again
    let answer = script(
        &admin,
        "return { echo: attempt(() => ctx.jobs.runEpgMap(input.map_id)) };",
        fired[0]["payload"].clone(),
        manager::Kind::Hook("after.epg.map".to_owned()),
    )
    .await?;
    assert_eq!(
        answer["echo"],
        "A map can't be run again from its own after.epg.map hook."
    );
    Ok(())
}

/// A finished programme store for the guide, as `GenerateEpgCache` leaves it.
async fn programme_store(guide: i64, programmes: &[(&str, i64, Value)]) -> laravel::Result<std::path::PathBuf> {
    let uuid: String = db::table("epgs")
        .filter(col("id").eq(guide))
        .value(db::raw!("uuid::text"))
        .await?
        .or_abort(404)?;
    let directory = app::support::storage::local_disk()
        .join("epg-cache")
        .join(uuid)
        .join("v2");
    std::fs::create_dir_all(&directory)?;
    std::fs::write(directory.join("metadata.json"), json!({"cache_created": 1}).to_string())?;
    let path = directory.join("programmes.sqlite");
    let store = rusqlite::Connection::open(&path).unwrap();
    store
        .execute_batch(
            "CREATE TABLE programmes (channel_id TEXT NOT NULL, date TEXT NOT NULL, start_ts INTEGER NOT NULL, stop_ts INTEGER, data TEXT NOT NULL)",
        )
        .unwrap();
    for (channel, start, data) in programmes {
        store
            .execute(
                "INSERT INTO programmes VALUES (?1, '2026-01-01', ?2, ?3, ?4)",
                rusqlite::params![channel, start, start + 3600, data.to_string()],
            )
            .unwrap();
    }
    Ok(path)
}

#[laravel::test]
async fn a_guides_programmes_change_only_while_theyre_what_was_read(_app: Application) -> laravel::Result<()> {
    let (admin, other) = (user("admin@example.com").await?, user("other@example.com").await?);
    let guide = named("epgs", admin.id, "Guide").await?;
    let theirs = named("epgs", other.id, "Theirs").await?;
    let unbuilt = named("epgs", admin.id, "Unbuilt").await?;
    db::table("epgs")
        .update(Values::new().set("status", "completed"))
        .await?;
    let path = programme_store(
        guide,
        &[
            ("one", 1_767_225_600, json!({"title": "Film"})),
            ("one", 1_767_229_200, json!({"title": "News", "new": true})),
            ("two", 1_767_225_600, json!({"title": "Quiz"})),
        ],
    )
    .await?;

    let answer = script(
        &admin,
        "const first = ctx.epgs.programmes(input.guide, { limit: 2 });
         const rest = ctx.epgs.programmes(input.guide, { limit: 2, after_id: first.next });
         const [film, news] = first.programmes;
         const update = (patches) => attempt(() => ctx.epgs.updateProgrammes(input.guide, patches));
         const image = { url: 'https://image.test/a.jpg', type: 'poster' };
         return {
            titles: first.programmes.map((row) => row.programme.title), film: film.programme,
            rest: rest.programmes.map((row) => row.programme.title), next: rest.next,
            two: ctx.epgs.programmes(input.guide, { channel_ids: ['two'] }).programmes.length,
            unbuilt: ctx.epgs.programmes(input.unbuilt).status,
            theirs: attempt(() => ctx.epgs.programmes(input.theirs)),
            invalid: update([{ id: film.id, hash: film.hash, changes: { start: 1 } }]),
            stale: update([
                { id: film.id, hash: film.hash, changes: { desc: 'Lost' } },
                { id: news.id, hash: film.hash, changes: { desc: 'Lost' } },
            ]),
            applied: update([
                { id: film.id, hash: film.hash, changes: { desc: 'A film.', images: [image], production_year: 1995 } },
                { id: news.id, hash: news.hash, changes: { new: true } },
            ]),
            again: update([{ id: film.id, hash: film.hash, changes: { desc: 'Late' } }]),
         };",
        json!({"guide": guide, "theirs": theirs, "unbuilt": unbuilt}),
        go(),
    )
    .await?;
    assert_eq!(answer["titles"], json!(["Film", "News"]));
    assert_eq!(answer["film"]["channel"], "one");
    assert_eq!(answer["film"]["start"], "2026-01-01T00:00:00.000000Z");
    assert_eq!(answer["film"]["desc"], "");
    assert_eq!((&answer["rest"], &answer["next"]), (&json!(["Quiz"]), &Value::Null));
    assert_eq!(answer["two"], 1);
    assert_eq!(answer["unbuilt"], "unavailable");
    assert_eq!(answer["theirs"], "Guide not found.");
    assert_eq!(answer["invalid"], "Programme change 0 has an invalid [start].");
    assert_eq!(answer["stale"]["status"], "stale");
    // News already said it was new, so only the film changed
    assert_eq!(
        answer["applied"],
        json!({"status": "applied", "updated": 1, "dry_run": false})
    );
    assert_eq!(answer["again"]["status"], "stale");

    let store = rusqlite::Connection::open(&path).unwrap();
    let data: String = store
        .query_row("SELECT data FROM programmes WHERE rowid = 1", [], |row| row.get(0))
        .unwrap();
    // Stored as the guide's own builder writes it
    assert!(
        data.starts_with(r#"{"title":"Film","desc":"A film.","images":[{"url":"https:\/\/image.test\/a.jpg""#),
        "{data}"
    );
    assert!(data.ends_with(r#""production_year":1995}"#), "{data}");
    let _ = std::fs::remove_dir_all(path.ancestors().nth(2).unwrap());
    Ok(())
}

#[laravel::test]
async fn entries_expire_and_are_the_users_own(_app: Application) -> laravel::Result<()> {
    let (admin, other) = (user("admin@example.com").await?, user("other@example.com").await?);
    let answer = script(
        &admin,
        "ctx.store.set('kept', { a: 1 });
         ctx.store.setMany({ brief: 1, gone: 2 }, { ttl: 60 });
         ctx.store.set('kept', { a: 2 });
         return {
            kept: ctx.store.get('kept'), missing: ctx.store.get('missing'),
            many: ctx.store.getMany(['kept', 'brief', 'missing']),
            deleted: ctx.store.delete('gone').deleted, gone: ctx.store.get('gone'),
            ttl: attempt(() => ctx.store.set('x', 1, { ttl: 0 })), key: attempt(() => ctx.store.set('', 1)),
            big: attempt(() => ctx.store.set('x', 'x'.repeat(300000))),
         };",
        json!({}),
        go(),
    )
    .await?;
    assert_eq!(answer["kept"], json!({"a": 2}));
    assert_eq!(answer["missing"], Value::Null);
    assert_eq!(answer["many"], json!({"kept": {"a": 2}, "brief": 1}));
    assert_eq!((&answer["deleted"], &answer["gone"]), (&json!(1), &Value::Null));
    assert_eq!(answer["ttl"], "The ttl must be a whole number of seconds above 0.");
    assert_eq!(answer["key"], "A key must be 1 to 255 characters.");
    assert_eq!(answer["big"], "The entry [x] is larger than 256 KB.");

    db::table("extension_plugin_entries")
        .filter(col("key").eq("brief"))
        .update(Values::new().set("expires_at", 1))
        .await?;
    let body = "return ctx.store.getMany(['kept', 'brief']);";
    assert_eq!(script(&admin, body, json!({}), go()).await?, json!({"kept": {"a": 2}}));
    assert_eq!(script(&other, body, json!({}), go()).await?, json!({}));
    app::support::prune::prune_models().await?;
    assert_eq!(db::table("extension_plugin_entries").count().await?, 1);
    Ok(())
}

#[laravel::test]
async fn one_running_run_holds_a_name(_app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com").await?;
    let body = "return { got: ctx.locks.acquire('guide:1'), again: ctx.locks.acquire('guide:1') };";
    let first = script(&admin, body, json!({}), go()).await?;
    assert_eq!(first, json!({"got": true, "again": true}));
    // The run ended, so the next one gets it
    assert_eq!(script(&admin, body, json!({}), go()).await?["got"], true);

    let holder: i64 = db::table("extension_plugin_locks")
        .value("extension_plugin_run_id")
        .await?
        .or_abort(404)?;
    let holder_is = async |status: &str| {
        db::table("extension_plugin_runs")
            .filter(col("id").eq(holder))
            .update(Values::new().set("status", status))
            .await
    };
    holder_is("running").await?;
    let refused = script(&admin, body, json!({}), go()).await?;
    assert_eq!(refused, json!({"got": false, "again": false}));
    let release = "return { released: ctx.locks.release('guide:1'), got: ctx.locks.acquire('guide:1') };";
    let answer = script(&admin, release, json!({}), go()).await?;
    assert_eq!(answer, json!({"released": false, "got": false}));
    // A worker that stopped mid-run lets go once its run is marked stale
    holder_is("stale").await?;
    assert_eq!(script(&admin, body, json!({}), go()).await?["got"], true);
    Ok(())
}

#[laravel::test]
async fn tmdb_answers_without_showing_the_key(_app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com").await?;
    let answer = script(
        &admin,
        "return { info: ctx.tmdb.info(), get: attempt(() => ctx.tmdb.get('/movie/1')) };",
        json!({}),
        go(),
    )
    .await?;
    assert_eq!(answer["info"]["configured"], false);
    assert_eq!(
        answer["get"],
        "TMDB isn't set up. Add an API key in Settings > Integrations."
    );

    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", "tmdb_api_key")
                    .set("payload", db::raw!("'\"s3cret\"'::json")),
            ],
            ["group", "name"],
            ["payload"],
        )
        .await?;
    let http = client::fake().with("*/search/movie*", json!({"results": [{"id": 949}]}));
    let answer = script(
        &admin,
        "return {
            info: ctx.tmdb.info(),
            search: ctx.tmdb.get('/search/movie', { query: 'Heat', year: 1995, language: 'de-DE' }),
            key: attempt(() => ctx.tmdb.get('/search/movie', { api_key: 'mine' })),
            account: attempt(() => ctx.tmdb.get('/account')),
         };",
        json!({}),
        go(),
    )
    .await?;
    assert_eq!(answer["info"]["configured"], true);
    assert_eq!(answer["search"]["data"]["results"][0]["id"], 949);
    assert_eq!(answer["key"], "tmdb.get can't set [api_key].");
    assert_eq!(
        answer["account"],
        "tmdb.get can't request [/account]. Use a path such as /search/movie."
    );
    assert!(!answer.to_string().contains("s3cret"), "{answer}");
    http.assert_sent(|request| {
        let url = request.url().to_string();
        url.contains("api_key=s3cret") && url.contains("language=de-DE") && !url.contains("en-US")
    });
    Ok(())
}

#[test]
fn a_plugin_needs_this_api_or_an_earlier_minor() {
    for version in ["2", "2.0.0", "v2.0", "2.1.0", "2.1.9", "2.2.0"] {
        assert!(manifest::api_compatible(version), "{version}");
    }
    for version in ["1.0.0", "2.3.0", "3.0.0", "", "latest"] {
        assert!(!manifest::api_compatible(version), "{version}");
    }
    // A later minor is still this API: it's listed with what's wrong, not retired as a PHP plugin is
    assert!(manifest::same_api("2.3.0"));
    assert!(!manifest::same_api("1.0.0"));
}
