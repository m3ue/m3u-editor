//! The Copilot's tools reach only what their user may: every tool, called by Bob with Alice's
//! ids and names, neither shows nor changes anything of hers, and one called by a user without a
//! page's permission refuses what that page does.
//!
//! The records are `cross_user_access`'s. A tool this file has no calls for fails, and so does
//! one whose owner gets nothing out of the same calls: a refusal only counts where someone gets
//! in.

use app::copilot::{Context, Tool, tools};
use app::models::User;
use app::support::settings::GeneralSettings;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel::{broadcast, queue};
use serde_json::{Value, json};

use crate::cross_user_access::{MARKER, Seed, fingerprint, seed, unpermitted, user};

/// The record of the seed each of the record tools' resources lists, or `None` for one no user
/// owns.
fn record_of(resource: &str) -> Option<&'static str> {
    Some(match resource {
        "playlists" => "playlist",
        "merged_playlists" => "merged_playlist",
        "custom_playlists" => "custom_playlist",
        "playlist_aliases" => "alias",
        "playlist_auths" => "playlist_auth",
        "epgs" => "epg",
        "epg_maps" => "epg_map",
        "epg_channels" => "epg_channel",
        "channels" => "channel",
        "vods" => "vod",
        "groups" => "group",
        "vod_groups" => "vod_group",
        "series" => "series",
        "categories" => "category",
        "networks" => "network",
        "media_servers" => "media_server",
        "stream_profiles" => "stream_profile",
        "stream_file_settings" => "stream_file_setting",
        "post_processes" => "post_process",
        "channel_scrubbers" => "scrubber",
        "aed_profiles" => "aed_profile",
        "playlist_viewers" | "tv_devices" | "plugins" | "users" => return None,
        other => panic!("the resource {other} needs its record here"),
    })
}

/// The columns that link a record to another, and the record of the seed they'd name.
const LINKS: [(&str, &str); 14] = [
    ("playlist_id", "playlist"),
    ("custom_playlist_id", "custom_playlist"),
    ("merged_playlist_id", "merged_playlist"),
    ("epg_id", "epg"),
    ("epg_channel_id", "epg_channel"),
    ("group_id", "group"),
    ("category_id", "category"),
    ("network_id", "network"),
    ("catchup_channel_id", "channel"),
    ("aed_profile_id", "aed_profile"),
    ("stream_file_setting_id", "stream_file_setting"),
    ("stream_profile_id", "stream_profile"),
    ("media_server_integration_id", "media_server"),
    ("tv_client_profile_id", "tv_profile"),
];

/// The tools that read or keep nothing of a user's records.
const NOTHING_TO_SHOW: [&str; 5] = [
    "ask_user",
    "get_available_tools",
    "search_docs",
    "get_database_schema",
    "describe_resource",
];

fn number(seed: &Seed, key: &str) -> i64 {
    seed[key].parse().unwrap_or_else(|_| panic!("the id of {key}"))
}

async fn tables() -> laravel::Result<Vec<String>> {
    db::table("information_schema.tables")
        .filter(col("table_schema").eq("public") & col("table_type").eq("BASE TABLE"))
        .order_by("table_name")
        .pluck("table_name")
        .await
}

/// What each tool is called with to reach `target`'s records, by a caller whose own are `own`
/// (the same seed for their owner), or `None` for a tool this file doesn't know.
async fn calls(tool: &str, own: &Seed, target: &Seed) -> laravel::Result<Option<Vec<Value>>> {
    let id = |key: &str| number(target, key);
    let resources = tools::records::RESOURCES;
    let text = |value: Value| value.to_string();
    Ok(Some(match tool {
        "ask_user" => vec![json!({"question": "Which one?"})],
        "remember" => vec![json!({"key": "favorite", "value": "mine"})],
        "recall" => vec![json!({}), json!({"key": "favorite"})],
        "get_available_tools" => vec![json!({})],
        "search_docs" => vec![json!({"query": "playlist"})],
        "describe_resource" | "list_records" => resources
            .iter()
            .map(|resource| json!({"resource": resource.key, "per_page": 50}))
            .collect(),
        "search_records" => resources
            .iter()
            .map(|resource| json!({"resource": resource.key, "query": MARKER, "limit": 50}))
            .collect(),
        "view_record" | "delete_record" => resources
            .iter()
            .map(|resource| {
                let record = record_of(resource.key).map_or(1, id);
                json!({"resource": resource.key, "id": record})
            })
            .collect(),
        "update_record" | "create_record" => {
            let mut calls = Vec::new();
            for resource in resources {
                let columns = tools::records::columns(resource.table).await?;
                let theirs = record_of(resource.key).map_or(1, id);
                calls.push(json!({"resource": resource.key, "id": theirs, "data": text(json!({"name": "Renamed"}))}));
                // The caller's own record, or a new one, linked to the target's
                let mine = record_of(resource.key).map_or(1, |key| number(own, key));
                for (column, key) in LINKS.iter().filter(|(column, _)| columns.contains(&(*column).to_owned())) {
                    let data = text(json!({"name": "Linked", *column: id(key)}));
                    calls.push(json!({"resource": resource.key, "id": mine, "data": data}));
                }
            }
            calls
        }
        "get_database_schema" => vec![json!({}), json!({"table": "channels"})],
        "execute_database_query" => {
            let mut calls = Vec::new();
            for table in tables().await? {
                let columns = tools::records::columns(&table).await?;
                let all = if columns.contains(&"id".to_owned()) {
                    json!([{"column": "id", "operator": "!=", "value": null}])
                } else {
                    json!([{"column": columns[0], "operator": "!=", "value": null}])
                };
                calls.push(json!({"table": table, "action": "select"}));
                calls.push(json!({"table": table, "action": "select", "where": text(all.clone())}));
                let mut changes = vec![json!({"user_id": 1})];
                changes.extend(
                    LINKS
                        .iter()
                        .filter(|(column, _)| columns.contains(&(*column).to_owned()))
                        .map(|(column, key)| json!({*column: id(key)})),
                );
                for column in ["name", "title", "enabled"] {
                    if columns.contains(&column.to_owned()) {
                        changes.push(json!({column: if column == "enabled" { json!(false) } else { json!("Renamed") }}));
                    }
                }
                calls.extend(changes.into_iter().map(|change| {
                    json!({"table": table, "action": "update", "where": text(all.clone()), "update_data": text(change)})
                }));
                calls.push(json!({"table": table, "action": "delete", "where": text(all)}));
            }
            // The caller's own go too, so what's linked to nobody goes last
            calls.sort_by_key(|call| call["action"] == "delete");
            calls
        }
        "epg_mapping_state" => vec![json!({}), json!({"playlist_id": id("playlist")})],
        "epg_channel_matcher" => [(target, target), (own, target), (target, own)]
            .map(|(playlist, epg)| {
                json!({
                    "playlist_id": number(playlist, "playlist"),
                    "epg_id": number(epg, "epg"),
                    "group": format!("{MARKER}-group"),
                })
            })
            .to_vec(),
        "epg_mapping_apply" => [(target, target), (own, target), (target, own)]
            .map(|(channel, epg)| {
                json!({
                    "epg_id": number(epg, "epg"),
                    "mappings": text(json!([{
                        "channel_id": number(channel, "unmapped"),
                        "epg_channel_id": number(epg, "epg_channel"),
                    }])),
                })
            })
            .to_vec(),
        "dvr_overview" => ["status", "rules", "capacity", "recent"]
            .map(|view| json!({"view": view, "limit": 50}))
            .to_vec(),
        "dvr_schedule" => {
            let guide = format!("{MARKER}-epg-channel");
            let mut calls: Vec<Value> = ["now_playing", "search", "around", "channel_schedule"]
                .map(|action| json!({"action": action, "query": MARKER, "channel": guide}))
                .to_vec();
            calls.push(json!({"action": "search", "query": MARKER}));
            for setting in [own, target] {
                let setting = number(setting, "dvr_setting");
                for action in ["schedule_once", "remind"] {
                    calls.push(json!({"action": action, "dvr_setting_id": setting, "programme_id": id("airing")}));
                }
                calls.push(json!({
                    "action": "schedule_series",
                    "dvr_setting_id": setting,
                    "title": "New",
                    "channel_id": id("channel"),
                }));
            }
            calls.push(json!({"action": "schedule_series", "title": "New"}));
            calls.push(json!({"action": "delete_rule", "rule_id": id("dvr_rule")}));
            calls
        }
        "vod_content_search" => vec![json!({}), json!({"keyword": MARKER})],
        "network_content_bulk_add" => [(target, target), (own, target), (target, own)]
            .map(|(network, movie)| {
                json!({"network_id": number(network, "network"), "channel_ids": [number(movie, "vod")]})
            })
            .to_vec(),
        "network_content_pin" => vec![json!({
            "network_content_id": id("network_content"),
            "pin_day_of_week": "friday",
            "pin_time_of_day": "20:00",
        })],
        "custom_playlist_items" => {
            let mut calls = vec![
                json!({"action": "list_items", "custom_playlist_id": id("custom_playlist")}),
                json!({
                    "action": "detach",
                    "custom_playlist_id": id("custom_playlist"),
                    "ids": [id("channel")],
                }),
            ];
            for (playlist, item) in [(target, target), (own, target), (target, own)] {
                calls.push(json!({
                    "action": "add_items",
                    "custom_playlist_id": number(playlist, "custom_playlist"),
                    "ids": [number(item, "channel")],
                }));
                calls.push(json!({
                    "action": "add_groups",
                    "custom_playlist_id": number(playlist, "custom_playlist"),
                    "ids": [number(item, "group")],
                }));
            }
            calls
        }
        "playlist_action" => [
            json!({"id": id("playlist"), "action": "process"}),
            json!({"id": id("playlist"), "action": "reset"}),
            json!({"id": id("playlist"), "action": "duplicate", "name": "Copied"}),
            json!({"id": id("playlist"), "action": "fetch_vod_metadata"}),
            json!({"id": id("playlist"), "action": "fetch_series_metadata"}),
        ]
        .to_vec(),
        "epg_action" => [
            json!({"id": id("epg"), "action": "process"}),
            json!({"id": id("epg"), "action": "cache"}),
            json!({"id": id("epg"), "action": "reset"}),
        ]
        .to_vec(),
        _ => return Ok(None),
    }))
}

/// `user`'s Copilot with every tool switched on.
async fn context(user: &User) -> laravel::Result<Context> {
    let classes: Vec<&str> = tools::GLOBAL_TOOLS.iter().map(|global| global.class).collect();
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", "copilot_global_tools")
                    .set("payload", json!(classes)),
            ],
            ["group", "name"],
            ["payload"],
        )
        .await?;
    Ok(Context {
        user: User::query()
            .filter(col("id").eq(user.id))
            .first()
            .await?
            .or_abort(404)?,
        settings: GeneralSettings::load().await?,
    })
}

/// A user's seed, with a show on their channel's guide and something the Copilot remembers.
async fn furnished(user: &User, prefix: &str) -> laravel::Result<Seed> {
    let mut seed = seed(user, prefix).await?;
    let soon = |minutes: i64| {
        Timestamp::from_second(laravel::now().timestamp().as_second() + minutes * 60).expect("a timestamp")
    };
    let owned = |key: &'static str| db::table(key).filter(col("user_id").eq(user.id));
    owned("channels")
        .filter(col("id").eq(number(&seed, "channel")))
        .update(
            Values::new()
                .set("enabled", true)
                .set("group", format!("{prefix}-group"))
                .set("epg_channel_id", number(&seed, "epg_channel")),
        )
        .await?;
    // The other channel's guide is mapped already
    let unmapped = db::table("channels")
        .insert_get_id(
            Values::new()
                .set("title", format!("{prefix}-epg-channel"))
                .set("name", format!("{prefix}-epg-channel"))
                .set("url", "http://example.com/unmapped.ts")
                .set("enabled", true)
                .set("user_id", user.id)
                .set("playlist_id", number(&seed, "playlist"))
                .set("group", format!("{prefix}-group")),
            "id",
        )
        .await?;
    seed.insert("unmapped", unmapped.to_string());
    owned("epgs")
        .update(Values::new().set("uuid", db::raw!("gen_random_uuid()")))
        .await?;
    owned("dvr_settings").update(Values::new().set("enabled", true)).await?;
    let mut airing = 0;
    for minutes in [-10, 60] {
        airing = db::table("epg_programmes")
            .insert_get_id(
                Values::new()
                    .set("epg_id", number(&seed, "epg"))
                    .set("epg_channel_id", format!("{prefix}-tvg"))
                    .set("title", format!("{prefix}-show"))
                    .set("start_time", soon(minutes))
                    .set("end_time", soon(minutes + 60)),
                "id",
            )
            .await?;
    }
    seed.insert("airing", airing.to_string());
    let remembered = json!({"key": "favorite", "value": format!("{prefix}-memory")});
    call(&context(user).await?, "remember", remembered).await?;
    Ok(seed)
}

fn tool(context: &Context, name: &str) -> laravel::Result<Box<dyn Tool>> {
    tools::for_context(context)
        .into_iter()
        .find(|tool| tool.name() == name)
        .or_abort(404)
}

async fn call(context: &Context, name: &str, arguments: Value) -> laravel::Result<String> {
    tool(context, name)?.run(context, arguments).await
}

#[laravel::test]
async fn no_tool_reaches_another_users_records(_app: Application) -> laravel::Result<()> {
    let (_http, _queue, _broadcasts) = (client::fake(), queue::fake(), broadcast::fake());
    let alice = user("alice@example.com", "Alice").await?;
    let bob = user("bob@example.com", "Bob").await?;
    let hers = furnished(&alice, MARKER).await?;
    let his = furnished(&bob, "bob").await?;
    let context = context(&bob).await?;

    let mut leaks = Vec::new();
    let untouched = fingerprint(&alice).await?;
    for tool in tools::for_context(&context) {
        let name = tool.name();
        let calls = calls(name, &his, &hers).await?;
        let calls = calls.unwrap_or_else(|| panic!("the tool {name} has no calls in this file"));
        // Hashing all of hers takes a while, so a call that changed some is found by its tool
        for arguments in calls {
            let answer = match tool.run(&context, arguments.clone()).await {
                Ok(answer) => answer,
                // Usually over a record an earlier call shouldn't have been able to delete
                Err(error) => {
                    leaks.push(format!("{name} {arguments} fails: {error}"));
                    continue;
                }
            };
            // An answer may repeat what it was asked for
            let asked: Vec<String> = match &arguments {
                Value::Object(fields) => fields.values().filter_map(Value::as_str).map(str::to_owned).collect(),
                _ => Vec::new(),
            };
            let shown = asked.iter().fold(answer, |answer, asked| answer.replace(asked, ""));
            if shown.contains(MARKER) {
                leaks.push(format!("{name} {arguments} shows her record"));
            }
        }
        if fingerprint(&alice).await? != untouched {
            leaks.push(format!("{name} changed her data"));
            break;
        }
    }
    // What he made mustn't lead to anything of hers either
    for (column, key) in LINKS {
        for table in tables().await? {
            let columns = tools::records::columns(&table).await?;
            if columns.contains(&column.to_owned())
                && columns.contains(&"user_id".to_owned())
                && db::table(table.as_str())
                    .filter(col("user_id").eq(bob.id) & col(column).eq(number(&hers, key)))
                    .exists()
                    .await?
            {
                leaks.push(format!("his {table} name her {key}"));
            }
        }
    }
    assert!(leaks.is_empty(), "{leaks:#?}");
    Ok(())
}

/// The same calls by the owner of what they ask for: each tool answers with it or changes it,
/// and asks for approval before it changes anything but the Copilot's own notes.
#[laravel::test]
async fn every_tool_reaches_its_users_own_records(_app: Application) -> laravel::Result<()> {
    let (_http, _queue, _broadcasts) = (client::fake(), queue::fake(), broadcast::fake());
    let mut unreached = Vec::new();
    let mut unapproved = Vec::new();
    let mut names: Vec<&str> = Vec::new();
    for name in tools::for_context(&context(&user("first@example.com", "First").await?).await?)
        .iter()
        .map(|tool| tool.name())
    {
        names.push(name);
    }
    for (index, name) in names.into_iter().enumerate() {
        // Each starts from untouched records
        let alice = user(&format!("alice{index}@example.com"), "Alice").await?;
        let hers = furnished(&alice, MARKER).await?;
        let context = context(&alice).await?;
        let tool = tool(&context, name)?;
        let before = fingerprint(&alice).await?;
        let mut reached = false;
        for arguments in calls(name, &hers, &hers).await?.unwrap_or_default() {
            let unasked = name != "remember" && tool.approval(&arguments).is_none();
            let was = if unasked {
                fingerprint(&alice).await?
            } else {
                String::new()
            };
            let answer = tool.run(&context, arguments.clone()).await?;
            reached |= answer.contains(MARKER);
            if unasked && fingerprint(&alice).await? != was {
                unapproved.push(format!("{name} {arguments}"));
            }
        }
        reached |= fingerprint(&alice).await? != before;
        if !reached && !NOTHING_TO_SHOW.contains(&name) {
            unreached.push(name);
        }
    }
    assert!(unreached.is_empty(), "answer nobody: {unreached:?}");
    assert!(unapproved.is_empty(), "change data unasked: {unapproved:#?}");
    Ok(())
}

/// Carol may use the Copilot and nothing that needs a permission: its tools show and do no more
/// of that than its pages would.
#[laravel::test]
async fn the_tools_keep_to_what_the_users_pages_allow(_app: Application) -> laravel::Result<()> {
    let (_http, _queue, _broadcasts) = (client::fake(), queue::fake(), broadcast::fake());
    let carol = unpermitted("carol@example.com").await?;
    let hers = furnished(&carol, MARKER).await?;
    let context = context(&carol).await?;
    let id = |key: &str| number(&hers, key);
    let setting = id("dvr_setting");
    let before = fingerprint(&carol).await?;

    let mut attempts = vec![
        (
            "dvr_schedule",
            json!({"action": "schedule_once", "dvr_setting_id": setting, "programme_id": id("airing")}),
        ),
        (
            "dvr_schedule",
            json!({"action": "remind", "dvr_setting_id": setting, "programme_id": id("airing")}),
        ),
        (
            "dvr_schedule",
            json!({"action": "schedule_series", "dvr_setting_id": setting, "title": "New"}),
        ),
        ("dvr_schedule", json!({"action": "schedule_series", "title": "New"})),
        (
            "dvr_schedule",
            json!({"action": "delete_rule", "rule_id": id("dvr_rule")}),
        ),
        (
            "network_content_bulk_add",
            json!({"network_id": id("network"), "channel_ids": [id("vod")]}),
        ),
        (
            "network_content_pin",
            json!({"network_content_id": id("network_content"), "pin_day_of_week": "friday", "pin_time_of_day": "20:00"}),
        ),
    ];
    for view in ["status", "rules", "capacity", "recent"] {
        attempts.push(("dvr_overview", json!({"view": view})));
    }
    for table in [
        "aio_streams_match_profiles",
        "arr_integrations",
        "arr_queue_events",
        "channel_scrubbers",
        "dvr_recording_rules",
        "dvr_recordings",
        "dvr_settings",
        "emby_library_mappings",
        "media_server_integrations",
        "networks",
        "post_processes",
        "stream_file_settings",
        "stream_profiles",
        "stream_watch_sessions",
        "watch_history_integrations",
    ] {
        let all = json!([{"column": "id", "operator": ">", "value": 0}]).to_string();
        attempts.push((
            "execute_database_query",
            json!({"table": table, "action": "select", "where": all}),
        ));
        attempts.push((
            "execute_database_query",
            json!({"table": table, "action": "delete", "where": all}),
        ));
    }
    for resource in [
        "networks",
        "media_servers",
        "stream_profiles",
        "stream_file_settings",
        "post_processes",
        "channel_scrubbers",
    ] {
        attempts.push(("list_records", json!({"resource": resource})));
    }
    let mut open = Vec::new();
    for (name, arguments) in attempts {
        let answer = call(&context, name, arguments.clone()).await?;
        if !answer.contains("permission") {
            open.push(format!("{name} {arguments}: {answer}"));
        }
    }
    assert!(open.is_empty(), "{open:#?}");
    assert_eq!(fingerprint(&carol).await?, before);

    // What's on isn't the DVR's to refuse
    let on = json!({"action": "search", "query": MARKER});
    assert!(
        call(&context, "dvr_schedule", on)
            .await?
            .contains(&format!("{MARKER}-show"))
    );
    Ok(())
}
