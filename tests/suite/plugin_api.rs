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
    let run = manager::queue_run(&plugin, kind, input, "manual", false, Some(user.id)).await?;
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

#[test]
fn a_plugin_needs_this_api_or_an_earlier_minor() {
    for version in ["2", "2.0.0", "v2.0", "2.1.0", "2.1.9"] {
        assert!(manifest::api_compatible(version), "{version}");
    }
    for version in ["1.0.0", "2.2.0", "3.0.0", "", "latest"] {
        assert!(!manifest::api_compatible(version), "{version}");
    }
    // A later minor is still this API: it's listed with what's wrong, not retired as a PHP plugin is
    assert!(manifest::same_api("2.2.0"));
    assert!(!manifest::same_api("1.0.0"));
}
