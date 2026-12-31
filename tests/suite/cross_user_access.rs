//! No user reaches another's records: every signed-in route, called by Bob with Alice's keys.
//!
//! Each user gets one record of every kind. Bob then calls each route the UI registers, with
//! Alice's record in its parameters (and, where a route nests one record under another, his own
//! parent with her child), and with her keys in a bulk action's body. A route leaks when its
//! answer shows one of her records (they're all named with `MARKER`), when one of her rows
//! changed. Alice then calls each route that refused Bob, so one that refuses its owner too (a
//! feature that's off, a placeholder that doesn't fit it) is listed as unchecked rather than
//! counted as a refusal.
//!
//! The routes come from the router, so a new one is checked without touching this file, and a
//! parameter this file can't fill fails the sweep until it's added to `value`.

use std::collections::BTreeMap;

use app::models::User;
use laravel::db::{self, AssertSqlSafe, Values, col};
use laravel::http::{Method, client};
use laravel::queue;
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

/// In the name of everything Alice owns.
pub(crate) const MARKER: &str = "alice-secret";

/// The sections whose records no user owns: admins manage them for everyone (and the sweep's
/// users aren't admins, so these refuse both). `keyed_routes.rs` covers them.
pub(crate) const GLOBAL: [&str; 8] = [
    "/users",
    "/plugins",
    "/plugin-install-reviews",
    "/create-plugin",
    "/backups",
    "/devices/registered",
    "/queue-monitor",
    "/laravel-horizon",
];

/// Routes Bob can't call without ending the sweep (signing out, deleting his account).
const SKIPPED: [&str; 3] = ["/logout", "/profile", "/user/"];

pub(crate) type Seed = BTreeMap<&'static str, String>;

pub(crate) async fn user(email: &str, name: &str) -> laravel::Result<User> {
    let permissions: Vec<&str> = User::PERMISSIONS.iter().map(|(name, _)| *name).collect();
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", name)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", false)
                .set("permissions", json!(permissions))
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn insert(table: &str, values: Values) -> laravel::Result<String> {
    let id: i64 = db::table(table).insert_get_id(values, "id").await?;
    Ok(id.to_string())
}

/// One record of every kind for `user`, named with `prefix`, by the names `value` fills
/// parameters from.
pub(crate) async fn seed(user: &User, prefix: &str) -> laravel::Result<Seed> {
    let uid = user.id;
    let name = |thing: &str| format!("{prefix}-{thing}");
    let now = laravel::now();
    let mut seed = Seed::new();
    let id = |s: &Seed, key: &str| s[key].parse::<i64>().unwrap_or_default();

    let owned = |thing: &str| Values::new().set("user_id", uid).set("name", name(thing));
    seed.insert(
        "playlist",
        insert("playlists", owned("playlist").set("uuid", laravel::str::uuid())).await?,
    );
    let playlist = id(&seed, "playlist");
    let batch = |values: Values| values.set("playlist_id", playlist).set("import_batch_no", "batch");
    seed.insert(
        "group",
        insert("groups", batch(owned("group")).set("type", "live")).await?,
    );
    seed.insert(
        "vod_group",
        insert("groups", batch(owned("vod-group")).set("type", "vod")).await?,
    );
    seed.insert(
        "category",
        insert(
            "categories",
            batch(owned("category")).set("name_internal", name("category")),
        )
        .await?,
    );
    let channel = |thing: &str, vod: bool, group: i64| {
        batch(Values::new())
            .set("user_id", uid)
            .set("title", name(thing))
            .set("name", name(thing))
            .set("url", "http://example.com/stream.ts")
            .set("is_vod", vod)
            .set("group_id", group)
    };
    let group = id(&seed, "group");
    let vod_group = id(&seed, "vod_group");
    seed.insert("channel", insert("channels", channel("channel", false, group)).await?);
    seed.insert("vod", insert("channels", channel("vod", true, vod_group)).await?);
    // Unlike stream ids, so the failover review lists the link
    db::table("channels")
        .filter(col("id").eq(id(&seed, "vod")))
        .update(Values::new().set("stream_id", "reused"))
        .await?;
    seed.insert(
        "failover_link",
        insert(
            "channel_failovers",
            Values::new()
                .set("user_id", uid)
                .set("channel_id", id(&seed, "channel"))
                .set("channel_failover_id", id(&seed, "vod"))
                .set("origin_unknown", true),
        )
        .await?,
    );
    seed.insert(
        "series",
        insert(
            "series",
            batch(owned("series")).set("category_id", id(&seed, "category")),
        )
        .await?,
    );
    let series = id(&seed, "series");
    seed.insert(
        "season",
        insert(
            "seasons",
            batch(owned("season")).set("series_id", series).set("season_number", 1),
        )
        .await?,
    );
    seed.insert(
        "episode",
        insert(
            "episodes",
            batch(Values::new())
                .set("user_id", uid)
                .set("title", name("episode"))
                .set("series_id", series)
                .set("season_id", id(&seed, "season"))
                .set("url", "http://example.com/episode.mkv"),
        )
        .await?,
    );

    seed.insert("epg", insert("epgs", owned("epg")).await?);
    seed.insert(
        "merged_epg",
        insert("epgs", owned("merged-epg").set("is_merged", true)).await?,
    );
    let epg = id(&seed, "epg");
    seed.insert(
        "epg_channel",
        insert(
            "epg_channels",
            owned("epg-channel").set("epg_id", epg).set("channel_id", name("tvg")),
        )
        .await?,
    );
    seed.insert(
        "epg_map",
        insert(
            "epg_maps",
            owned("epg-map")
                .set("epg_id", epg)
                .set("playlist_id", playlist)
                .set("uuid", laravel::str::uuid()),
        )
        .await?,
    );

    seed.insert(
        "custom_playlist",
        insert("custom_playlists", owned("custom").set("uuid", laravel::str::uuid())).await?,
    );
    db::table("channel_custom_playlist")
        .insert(
            Values::new()
                .set("channel_id", id(&seed, "channel"))
                .set("custom_playlist_id", id(&seed, "custom_playlist")),
        )
        .await?;
    seed.insert(
        "merged_playlist",
        insert("merged_playlists", owned("merged").set("uuid", laravel::str::uuid())).await?,
    );
    db::table("merged_playlist_playlist")
        .insert(
            Values::new()
                .set("merged_playlist_id", id(&seed, "merged_playlist"))
                .set("playlist_id", playlist),
        )
        .await?;
    seed.insert(
        "alias",
        insert(
            "playlist_aliases",
            owned("alias")
                .set("uuid", laravel::str::uuid())
                .set("playlist_id", playlist),
        )
        .await?,
    );
    seed.insert(
        "bouquet",
        insert(
            "bouquets",
            owned("bouquet").set("playlist_id", playlist).set("kind", "live"),
        )
        .await?,
    );
    seed.insert(
        "playlist_auth",
        insert(
            "playlist_auths",
            owned("auth").set("username", name("login")).set("password", "secret"),
        )
        .await?,
    );
    seed.insert(
        "viewer",
        insert(
            "playlist_viewers",
            Values::new()
                .set("name", name("viewer"))
                .set("ulid", app::models::copilot::new_key())
                .set("viewerable_type", "App\\Models\\Playlist")
                .set("viewerable_id", playlist),
        )
        .await?,
    );
    seed.insert(
        "watch_progress",
        insert(
            "viewer_watch_progress",
            Values::new()
                .set("playlist_viewer_id", id(&seed, "viewer"))
                .set("content_type", "live")
                .set("stream_id", id(&seed, "channel")),
        )
        .await?,
    );
    seed.insert(
        "sync_status",
        insert(
            "playlist_sync_statuses",
            owned("sync-status").set("playlist_id", playlist),
        )
        .await?,
    );
    seed.insert(
        "sync_run",
        insert(
            "sync_runs",
            Values::new()
                .set("playlist_id", playlist)
                .set("user_id", uid)
                .set("trigger", "manual")
                .set("status", "completed")
                .set("phases", json!([]))
                .set("phase_statuses", json!({}))
                .set("context", json!({ "name": name("sync-run") })),
        )
        .await?,
    );
    seed.insert(
        "dynamic_group",
        insert(
            "dynamic_groups",
            owned("dynamic-group")
                .set("playlist_id", playlist)
                .set("type", "vod")
                .set("source", "tmdb"),
        )
        .await?,
    );

    seed.insert("aed_profile", insert("aed_profiles", owned("aed")).await?);
    seed.insert("scrubber", insert("channel_scrubbers", owned("scrubber")).await?);
    seed.insert(
        "scrubber_log",
        insert(
            "channel_scrubber_logs",
            Values::new()
                .set("channel_scrubber_id", id(&seed, "scrubber"))
                .set("user_id", uid)
                .set("status", "completed"),
        )
        .await?,
    );
    seed.insert(
        "post_process",
        insert(
            "post_processes",
            owned("post-process").set("event", "synced").set("metadata", json!({})),
        )
        .await?,
    );
    seed.insert(
        "processable",
        insert(
            "processables",
            Values::new()
                .set("post_process_id", id(&seed, "post_process"))
                .set("processable_type", "App\\Models\\Playlist")
                .set("processable_id", playlist),
        )
        .await?,
    );
    seed.insert(
        "post_process_log",
        insert(
            "post_process_logs",
            Values::new()
                .set("post_process_id", id(&seed, "post_process"))
                .set("name", name("post-log"))
                .set("type", "synced")
                .set("status", "success"),
        )
        .await?,
    );
    seed.insert(
        "stream_file_setting",
        insert("stream_file_settings", owned("sfs").set("type", "series")).await?,
    );
    seed.insert(
        "stream_profile",
        insert("stream_profiles", owned("stream-profile")).await?,
    );

    seed.insert("network", insert("networks", owned("network")).await?);
    let network = id(&seed, "network");
    seed.insert(
        "network_content",
        insert(
            "network_content",
            Values::new()
                .set("network_id", network)
                .set("contentable_type", "App\\Models\\Episode")
                .set("contentable_id", id(&seed, "episode")),
        )
        .await?,
    );
    seed.insert(
        "network_programme",
        insert(
            "network_programmes",
            Values::new()
                .set("network_id", network)
                .set("title", name("programme"))
                .set("start_time", now.clone())
                .set("end_time", now.clone())
                .set("duration_seconds", 60)
                .set("contentable_type", "App\\Models\\Episode")
                .set("contentable_id", id(&seed, "episode")),
        )
        .await?,
    );

    seed.insert(
        "dvr_setting",
        insert(
            "dvr_settings",
            Values::new().set("user_id", uid).set("playlist_id", playlist),
        )
        .await?,
    );
    let dvr_setting = id(&seed, "dvr_setting");
    seed.insert(
        "dvr_rule",
        insert(
            "dvr_recording_rules",
            Values::new()
                .set("user_id", uid)
                .set("dvr_setting_id", dvr_setting)
                .set("type", "series")
                .set("series_title", name("rule")),
        )
        .await?,
    );
    seed.insert(
        "dvr_recording",
        insert(
            "dvr_recordings",
            Values::new()
                .set("uuid", laravel::str::uuid())
                .set("user_id", uid)
                .set("dvr_setting_id", dvr_setting)
                .set("title", name("recording"))
                .set("scheduled_start", now.clone())
                .set("scheduled_end", now.clone()),
        )
        .await?,
    );

    seed.insert(
        "media_server",
        insert("media_server_integrations", owned("server").set("type", "emby")).await?,
    );
    seed.insert(
        "emby_mapping",
        insert(
            "emby_library_mappings",
            Values::new()
                .set("uuid", laravel::str::uuid())
                .set("media_server_integration_id", id(&seed, "media_server"))
                .set("user_id", uid)
                .set("source_kind", "playlist")
                .set("source_identifier", playlist.to_string())
                .set("source_label", name("mapping"))
                .set("target_library_name", name("library"))
                .set("collection_type", "movies")
                .set("output_path", "/tmp/library")
                .set("options", json!({})),
        )
        .await?,
    );
    seed.insert(
        "aio_profile",
        insert("aio_streams_match_profiles", owned("aio-profile")).await?,
    );
    seed.insert(
        "arr",
        insert(
            "arr_integrations",
            owned("arr")
                .set("type", "sonarr")
                .set("url", "http://arr.test")
                .set("api_key", "key"),
        )
        .await?,
    );
    let arr = id(&seed, "arr");
    seed.insert(
        "arr_event",
        insert(
            "arr_queue_events",
            Values::new()
                .set("arr_integration_id", arr)
                .set("user_id", uid)
                .set("title", name("queue-event"))
                .set("event_type", "Grab")
                .set("status", "grabbed")
                .set("last_event_at", now.clone()),
        )
        .await?,
    );
    seed.insert(
        "media_request",
        insert(
            "media_requests",
            Values::new()
                .set("arr_integration_id", arr)
                .set("playlist_auth_id", id(&seed, "playlist_auth"))
                .set("title", name("request"))
                .set("request_type", "series")
                .set("payload", json!({}))
                .set("requested_at", now.clone()),
        )
        .await?,
    );
    seed.insert(
        "watch_integration",
        insert("watch_history_integrations", owned("trakt").set("provider", "trakt")).await?,
    );
    seed.insert(
        "watch_session",
        insert(
            "stream_watch_sessions",
            Values::new()
                .set("user_id", uid)
                .set("content_type", "live")
                .set("title", name("session"))
                .set("proxy_stream_id", name("stream"))
                .set("proxy_client_id", name("client"))
                .set("channel_id", id(&seed, "channel"))
                .set("started_at", now.clone()),
        )
        .await?,
    );
    seed.insert(
        "cached_file",
        insert(
            "cached_content_files",
            Values::new()
                .set("uuid", laravel::str::uuid())
                .set("user_id", uid)
                .set("playlist_id", playlist)
                .set("cacheable_type", "App\\Models\\Channel")
                .set("cacheable_id", id(&seed, "vod"))
                .set("content_type", "movie")
                .set("content_fingerprint", name("fingerprint"))
                .set("title", name("cached")),
        )
        .await?,
    );
    seed.insert("tv_profile", insert("tv_client_profiles", owned("tv-profile")).await?);
    seed.insert(
        "home_screen",
        insert("tv_home_screens", owned("home-screen").set("playlist_id", playlist)).await?,
    );

    let conversation = app::models::copilot::new_key();
    db::table("copilot_conversations")
        .insert(
            Values::new()
                .set("id", conversation.as_str())
                .set("participant_type", app::models::copilot::PARTICIPANT_TYPE)
                .set("participant_id", uid)
                .set("panel_id", app::models::copilot::PANEL_ID)
                .set("title", name("conversation")),
        )
        .await?;
    let message = app::models::copilot::new_key();
    db::table("copilot_messages")
        .insert(
            Values::new()
                .set("id", message.as_str())
                .set("conversation_id", conversation.as_str())
                .set("role", "assistant")
                .set("content", name("message")),
        )
        .await?;
    seed.insert("conversation", conversation);
    seed.insert("message", message);
    let notification = laravel::str::uuid().to_string();
    db::table("notifications")
        .insert(
            Values::new()
                .set("id", db::raw!("gen_random_uuid()"))
                .set("type", "Filament\\Notifications\\DatabaseNotification")
                .set("notifiable_type", "App\\Models\\User")
                .set("notifiable_id", uid)
                .set("data", json!({ "title": name("notification") })),
        )
        .await?;
    let _ = notification;
    let notification: String = db::table("notifications")
        .filter(col("notifiable_id").eq(uid))
        .value(db::raw!("id::text"))
        .await?
        .unwrap_or_default();
    seed.insert("notification", notification);
    seed.insert(
        "token",
        insert(
            "personal_access_tokens",
            Values::new()
                .set("tokenable_type", "App\\Models\\User")
                .set("tokenable_id", uid)
                .set("name", name("token"))
                .set("token", format!("{:0>64}", uid)),
        )
        .await?,
    );
    Ok(seed)
}

/// The record a route's `{record}` names, by the section it's under (the longest match).
const SECTIONS: [(&str, &str); 50] = [
    ("/aed-profiles/", "aed_profile"),
    ("/aliases/bouquets/", "bouquet"),
    ("/aliases/", "alias"),
    ("/assets/", "asset"),
    ("/cached-downloads/", "cached_file"),
    ("/categories/", "category"),
    ("/channel-scrubbers/", "scrubber"),
    ("/channels/", "channel"),
    ("/copilot/conversations/", "conversation"),
    ("/copilot/messages/", "message"),
    ("/custom-playlists/", "custom_playlist"),
    ("/devices/home-screens/", "home_screen"),
    ("/devices/profiles/", "tv_profile"),
    ("/download-queue/events/", "arr_event"),
    ("/download-queue/requests/", "media_request"),
    ("/dvr-recording-rules/", "dvr_rule"),
    ("/dvr-recordings/", "dvr_recording"),
    ("/dynamic-groups/", "dynamic_group"),
    ("/vod-dynamic-groups/", "dynamic_group"),
    ("/series-dynamic-groups/", "dynamic_group"),
    ("/easy-editor/groups/", "group"),
    ("/epg-channels/", "epg_channel"),
    ("/epg-maps/", "epg_map"),
    ("/epgs/", "epg"),
    ("/episodes/", "episode"),
    ("/groups/", "group"),
    ("/media-server-integrations/aio-movies/", "vod"),
    ("/media-server-integrations/aio-series/", "series"),
    ("/media-server-integrations/aiostreams-profiles/", "aio_profile"),
    ("/media-server-integrations/arr/", "arr"),
    ("/media-server-integrations/", "media_server"),
    ("/merged-epgs/", "merged_epg"),
    ("/merged-playlists/", "merged_playlist"),
    ("/networks/", "network"),
    ("/notifications/", "notification"),
    ("/personal-access-tokens/", "token"),
    ("/player/items/", "channel"),
    ("/playlist-auths/", "playlist_auth"),
    ("/playlist-viewers/", "viewer"),
    ("/playlists/", "playlist"),
    ("/post-processes/", "post_process"),
    ("/series/", "series"),
    ("/stream-file-settings/", "stream_file_setting"),
    ("/stream-profiles/", "stream_profile"),
    ("/vod-groups/", "vod_group"),
    ("/vods/", "vod"),
    ("/watch-history-integrations/", "watch_integration"),
    ("/watch-history/", "watch_session"),
    ("/watch-progress/", "watch_progress"),
    ("/live-channels/", "channel"),
];

fn section(uri: &str) -> Option<&'static str> {
    SECTIONS
        .iter()
        .filter(|(prefix, _)| uri.starts_with(prefix))
        .max_by_key(|(prefix, _)| prefix.len())
        .map(|(_, key)| *key)
}

/// What fills a parameter: a record of the seed (`Ok`), or a fixed value such as a kind
/// (`Err`). `None` for a parameter this file doesn't know.
fn value(uri: &str, param: &str) -> Option<Result<&'static str, &'static str>> {
    let before = &uri[..uri.find(&format!("{{{param}}}"))?];
    Some(match param {
        "record" => Ok(section(uri)?),
        "run" if before.ends_with("/sync-runs/") => Ok("sync_run"),
        "link" if before.ends_with("/failover-review/") => Ok("failover_link"),
        "status" => Ok("sync_status"),
        "log" if before.ends_with("/channel-scrubber-logs/") => Ok("scrubber_log"),
        "item" if before.ends_with("/processes/") => Ok("processable"),
        "item" if before.ends_with("/logs/") => Ok("post_process_log"),
        "item" if before.ends_with("/content/") => Ok("network_content"),
        "programme" => Ok("network_programme"),
        "mapping" => Ok("emby_mapping"),
        "playlist" => Ok("playlist"),
        "candidate" | "channel" => Ok("epg_channel"),
        "key" => Ok("channel"),
        "tag" => Err("tag"),
        "items" => Err("channels"),
        "kind" if before.ends_with("/links/") => Err("m3u"),
        "kind" if before.ends_with("/source-groups/") => Err("live"),
        "kind" if before.ends_with("/tags/") => Err("group"),
        "kind" if before.ends_with("/tracks/") => Err("audio"),
        "kind" if before == "/player/items/" => Err("channel"),
        "kind" => Err("live"),
        "row" => Ok("provider_row"),
        _ => return None,
    })
}

/// `uri` with its parameters filled: the first (the parent) from `parent`, the rest from
/// `child`. `Err` names a parameter nothing fills.
fn fill(uri: &str, parent: &Seed, child: &Seed) -> Result<Option<String>, String> {
    let mut filled = uri.to_owned();
    let mut first = true;
    for param in params(uri) {
        let Some(fills) = value(uri, &param) else {
            return Err(format!("{uri}: {{{param}}}"));
        };
        let text = match fills {
            Ok(key) => match (if first { parent } else { child }).get(key) {
                Some(text) => text.clone(),
                // A record the sweep doesn't seed yet
                None => return Ok(None),
            },
            Err(fixed) => fixed.to_owned(),
        };
        if fills.is_ok() {
            first = false;
        }
        filled = filled.replace(&format!("{{{param}}}"), &text);
    }
    Ok(Some(filled))
}

fn params(uri: &str) -> Vec<String> {
    uri.split('{')
        .skip(1)
        .filter_map(|part| part.split_once('}').map(|(param, _)| param.to_owned()))
        .collect()
}

/// A fingerprint of every row Alice owns (by `user_id`, or holding `MARKER`), to tell whether
/// a request changed one.
pub(crate) async fn fingerprint(alice: &User) -> laravel::Result<String> {
    let tables: Vec<String> = db::table("information_schema.tables")
        .filter(col("table_schema").eq("public") & col("table_type").eq("BASE TABLE"))
        .order_by("table_name")
        .pluck("table_name")
        .await?;
    let parts: Vec<String> = tables
        .iter()
        .map(|table| {
            format!(
                "SELECT '{table}' || ':' || coalesce(md5(string_agg(t::text, ',' ORDER BY t::text)), '') AS part \
                 FROM \"{table}\" t WHERE t::text LIKE '%{MARKER}%' OR to_jsonb(t)->>'user_id' = '{}'",
                alice.id
            )
        })
        .collect();
    let rows = db::default_connection()?
        .query(AssertSqlSafe(format!(
            "SELECT string_agg(part, ';') AS fingerprint FROM ({}) parts",
            parts.join(" UNION ALL ")
        )))
        .select()
        .await?;
    Ok(rows
        .first()
        .and_then(|row| row.try_get::<Option<String>>("fingerprint").ok().flatten())
        .unwrap_or_default())
}

struct Route {
    method: Method,
    uri: String,
}

fn routes(app: &Application) -> Vec<Route> {
    app.routes()
        .iter()
        .filter(|route| {
            route
                .middleware
                .iter()
                .any(|middleware| middleware == "laravel::auth::middleware::Authenticate")
        })
        .filter(|route| !GLOBAL.iter().any(|prefix| route.uri.starts_with(prefix)))
        .filter(|route| !SKIPPED.iter().any(|prefix| route.uri.starts_with(prefix)))
        .filter_map(|route| {
            let method = route.methods.iter().find(|method| *method != "HEAD")?;
            Some(Route {
                method: method.parse().ok()?,
                uri: route.uri.clone(),
            })
        })
        .collect()
}

/// The body a write sends: the record's key as a bulk action's selection, under the names the
/// bulk actions read.
fn body(uri: &str, seed: &Seed) -> Value {
    let keys: Vec<String> = section(uri)
        .and_then(|key| seed.get(key))
        .cloned()
        .into_iter()
        .collect();
    json!({ "keys": keys, "ids": keys, "records": keys })
}

async fn call(app: &Application, user: &User, route: &Route, uri: &str, seed: &Seed) -> TestResponse {
    let request = app.request(route.method.clone(), uri).acting_as(user);
    if route.method == Method::GET {
        request.await
    } else {
        request.json(body(&route.uri, seed)).await
    }
}

#[laravel::test]
async fn no_route_reaches_another_users_records(app: Application) -> laravel::Result<()> {
    let _http = client::fake();
    let _queue = queue::fake();
    let mut alice = user("alice@example.com", "Alice").await?;
    let mut bob = user("bob@example.com", "Bob").await?;
    let mut hers = seed(&alice, MARKER).await?;
    let mut his = seed(&bob, "bob").await?;

    let mut unknown = Vec::new();
    let mut leaks = Vec::new();
    let mut refused = Vec::new();
    for route in routes(&app) {
        // Her record throughout, then his parent with her child where there's a child
        let mut attempts = vec![fill(&route.uri, &hers, &hers)];
        if params(&route.uri)
            .iter()
            .filter(|param| matches!(value(&route.uri, param), Some(Ok(_))))
            .count()
            > 1
        {
            attempts.push(fill(&route.uri, &his, &hers));
        }
        let is_record_route = !params(&route.uri).is_empty();
        for attempt in attempts {
            let uri = match attempt {
                Err(param) => {
                    unknown.push(param);
                    continue;
                }
                Ok(None) => continue,
                Ok(Some(uri)) => uri,
            };
            let before = fingerprint(&alice).await?;
            let response = call(&app, &bob, &route, &uri, &hers).await;
            let status = response.status().as_u16();
            let changed = fingerprint(&alice).await? != before;
            let shown = response.text().contains(MARKER);
            if changed || shown {
                leaks.push(format!(
                    "{} {uri} -> {status}{}{}",
                    route.method,
                    if changed { " CHANGED HER DATA" } else { "" },
                    if shown { " SHOWED HER RECORD" } else { "" },
                ));
            } else if is_record_route && [403, 404].contains(&status) {
                refused.push((route.method.clone(), route.uri.clone(), uri));
            }
            if changed {
                // Start the next route from untouched records
                alice = user(&format!("alice{}@example.com", leaks.len()), "Alice").await?;
                bob = user(&format!("bob{}@example.com", leaks.len()), "Bob").await?;
                hers = seed(&alice, MARKER).await?;
                his = seed(&bob, "bob").await?;
            }
        }
    }

    // A refusal only counts where the owner gets in: else the placeholder didn't fit the route
    let mut unchecked = Vec::new();
    let mut owners = 0;
    for (method, template, _) in refused {
        owners += 1;
        let owner = user(&format!("owner{owners}@example.com"), "Owner").await?;
        let theirs = seed(&owner, "owner").await?;
        let Ok(Some(uri)) = fill(&template, &theirs, &theirs) else {
            continue;
        };
        let route = Route {
            method: method.clone(),
            uri: template.clone(),
        };
        let status = call(&app, &owner, &route, &uri, &theirs).await.status().as_u16();
        if [403, 404].contains(&status) {
            unchecked.push(format!("{method} {template} -> owner {status}"));
        }
    }

    unknown.sort();
    unknown.dedup();
    println!("UNKNOWN PARAMETERS ({}):\n{}", unknown.len(), unknown.join("\n"));
    println!("LEAKS ({}):\n{}", leaks.len(), leaks.join("\n"));
    println!("UNCHECKED ({}):\n{}", unchecked.len(), unchecked.join("\n"));
    // Unchecked routes are listed for review: a feature that's off, or a record the seed lacks
    assert!(unknown.is_empty() && leaks.is_empty());
    Ok(())
}

pub(crate) async fn unpermitted(email: &str) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "Carol")
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", false)
                .set("permissions", json!([]))
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

/// Pages the old panel only left out of the sidebar (`shouldRegisterNavigation()`) while any
/// user could still open them (`canAccess()` is true): the Dynamic Groups, hidden until TMDB is
/// set up.
const HIDDEN_ONLY: [&str; 2] = ["/vod-dynamic-groups", "/series-dynamic-groups"];

/// Every page the sidebar hides from a user (`unavailable_pages`) refuses them, with every
/// route under it, so a hidden page can't be opened by its URL either.
#[laravel::test]
async fn the_pages_a_user_may_not_open_refuse_every_route(app: Application) -> laravel::Result<()> {
    let _http = client::fake();
    let _queue = queue::fake();
    let carol = unpermitted("carol@example.com").await?;
    let theirs = seed(&carol, "carol").await?;
    let mut hidden = Vec::new();
    app.get("/")
        .acting_as(&carol)
        .await
        .assert_ok()
        .assert_inertia()
        .satisfies("unavailable_pages", |pages: Value| {
            hidden = pages
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|page| page.as_str().map(str::to_owned))
                .collect();
            true
        });
    assert!(!hidden.is_empty());
    hidden.retain(|page| !HIDDEN_ONLY.contains(&page.as_str()));

    let mut open = Vec::new();
    for route in routes(&app) {
        let under = |page: &String| route.uri == *page || route.uri.starts_with(&format!("{page}/"));
        if !hidden.iter().any(under) {
            continue;
        }
        let Ok(Some(uri)) = fill(&route.uri, &theirs, &theirs) else {
            continue;
        };
        let status = call(&app, &carol, &route, &uri, &theirs).await.status().as_u16();
        if ![403, 404].contains(&status) {
            open.push(format!("{} {uri} -> {status}", route.method));
        }
    }
    println!("HIDDEN: {hidden:?}");
    println!("OPEN ({}):\n{}", open.len(), open.join("\n"));
    assert!(open.is_empty());
    Ok(())
}
