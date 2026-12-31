//! Who reaches what on the routes that sign nobody in: the outputs, the Xtream API, streams,
//! recordings, the token APIs and the guides.
//!
//! One library is shared out through a playlist, an alias of it that limits its groups, a custom
//! playlist of part of it, a merged playlist it's a source of and an alias of that, each with an
//! owner's login and guests'. Each kind of login (and
//! each that shouldn't work: none, a wrong password, a disabled guest, an expired one, another
//! user's token) then calls every route and every Xtream action, asking for what it's served,
//! what's kept from it, another playlist's and another user's. Everything is named for who may
//! see it ([`Marker`]), so a call leaks when its answer, its headers or a request it makes to a
//! provider or the proxy names something its caller may not see, or when a row of that changed.
//!
//! The routes come from the router and the actions from `app::xtream::actions()`, so a new one is
//! called without touching this file. A parameter this file can't fill fails, and so does a route
//! that refuses even its owner without being in [`UNREACHED`]: a refusal only counts where
//! someone gets in. The signed-in pages have `cross_user_access.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use app::models::OutputUser;
use app::playlist::output::Kind;
use app::xtream::login;
use app::xtream::stream_id::StreamIds;
use laravel::db::{self, AssertSqlSafe, Values, col};
use laravel::http::client::{self, HttpFake};
use laravel::http::{Method, header};
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel::{broadcast, queue};
use laravel_sanctum::HasApiTokens;
use serde_json::{Value, json};

/// Who a record is for, in its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Marker {
    /// In the groups the alias serves, and in the custom playlist.
    Served,
    /// Only in the whole playlist.
    Hidden,
    /// In another playlist of the owner's, a source the merged playlist takes nothing from.
    Elsewhere,
    /// Another user's.
    Foreign,
    /// Recorded by the owner, or the owner's profile.
    Owners,
    /// Recorded by another guest.
    Others,
    /// Another guest's profile, requests and messages, which no other login reads.
    Private,
}

use Marker::{Elsewhere, Foreign, Hidden, Others, Owners, Private, Served};

const MARKERS: [Marker; 7] = [Served, Hidden, Elsewhere, Foreign, Owners, Others, Private];

/// What a call asks for.
const TARGETS: [Marker; 4] = [Served, Hidden, Elsewhere, Foreign];

impl Marker {
    fn text(self) -> &'static str {
        match self {
            Served => "zzserved",
            Hidden => "zzhidden",
            Elsewhere => "zzelsewhere",
            Foreign => "zzforeign",
            Owners => "zzowners",
            Others => "zzothers",
            Private => "zzprivate",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Caller {
    PlaylistOwner,
    PlaylistGuest,
    AliasOwner,
    /// The alias's username and password.
    AliasLogin,
    AliasGuest,
    CustomOwner,
    CustomGuest,
    MergedOwner,
    MergedGuest,
    /// The logins of an alias of the merged playlist, which limits its groups by their source.
    MergedAliasOwner,
    MergedAliasGuest,
    /// The owner's API token.
    Token,
    NoLogin,
    WrongPassword,
    /// A guest whose login is switched off, as is every other login of the playlists.
    DisabledGuest,
    ExpiredGuest,
    /// Another user's API token.
    ForeignToken,
}

use Caller::{
    AliasGuest, AliasLogin, AliasOwner, CustomGuest, CustomOwner, DisabledGuest, ExpiredGuest, ForeignToken,
    MergedAliasGuest, MergedAliasOwner, MergedGuest, MergedOwner, NoLogin, PlaylistGuest, PlaylistOwner, Token,
    WrongPassword,
};

impl Caller {
    /// What it may see.
    fn sees(self) -> &'static [Marker] {
        match self {
            PlaylistOwner | MergedOwner => &[Served, Hidden, Owners, Others],
            PlaylistGuest | MergedGuest => &[Served, Hidden],
            AliasOwner | AliasLogin | CustomOwner | MergedAliasOwner => &[Served, Owners, Others],
            AliasGuest | CustomGuest | MergedAliasGuest => &[Served],
            Token => &[Served, Hidden, Elsewhere, Owners, Others, Private],
            ForeignToken => &[Foreign],
            NoLogin | WrongPassword | DisabledGuest | ExpiredGuest => &[],
        }
    }

    fn container(self) -> &'static str {
        match self {
            AliasOwner | AliasLogin | AliasGuest => "alias",
            CustomOwner | CustomGuest => "custom_playlist",
            MergedOwner | MergedGuest => "merged_playlist",
            MergedAliasOwner | MergedAliasGuest => "merged_alias",
            _ => "playlist",
        }
    }
}

/// The morph of one of the world's playlists.
fn morph(container: &'static str) -> &'static str {
    if container == "merged_alias" {
        "alias"
    } else {
        container
    }
}

/// The routes a playlist's address alone opens, with no login: its guide, its sync, and what an
/// HDHomeRun tuner says about itself. Each serves what that playlist does, and nothing past it.
pub(crate) const BY_PLAYLIST_ADDRESS: [&str; 9] = [
    "/{uuid}/epg.xml",
    "/{uuid}/epg.xml.gz",
    "/api/epg/playlist/{uuid}/groups",
    "/api/epg/playlist/{uuid}/data",
    "/playlist/{uuid}/sync",
    "/{uuid}/hdhr/device.xml",
    "/{uuid}/hdhr/discover.json",
    "/{uuid}/hdhr/{username}/{password}/device.xml",
    "/{uuid}/hdhr/{username}/{password}/discover.json",
];

/// The same for a guide's, a network's or a short link's address, and a server's own webhook.
pub(crate) const BY_ADDRESS: [&str; 11] = [
    "/s/{key}",
    "/s/{key}/{*path}",
    "/api/webhooks/arr/{secret}",
    "/epgs/{record}/epg.xml",
    "/api/epg/{uuid}/data",
    "/epg/{uuid}/sync",
    "/network/{network}/epg.xml",
    "/network/{network}/epg.xml.gz",
    "/network/{network}/live.m3u8",
    "/network/{network}/{file}",
    "/network/{network}/hls-variant/{filename}",
];

/// The routes that answer with the guide channel they were sent.
const ECHOES: [&str; 2] = ["/webhook/test", "/series-rules/evaluate"];

/// The routes and actions no caller here gets into, and why.
const UNREACHED: &[(&str, &str)] = &[
    ("GET /dvr/signed/*", SIGNED),
    ("GET /local-media/*", SIGNED),
    ("GET /webdav-media/*", SIGNED),
    ("GET /media-server/*", SIGNED),
    ("GET /aiostreams-media/*", SIGNED),
    ("GET /_workflow/resume", SIGNED),
    ("POST /_workflow/resume", SIGNED),
    ("POST /api/m3u-proxy/*", PROXY),
    ("POST /api/dvr/callback", PROXY),
    ("GET /laravel-horizon*", NOBODY),
    ("POST /laravel-horizon*", NOBODY),
    ("DELETE /laravel-horizon*", NOBODY),
    ("GET /docs/api*", ADMIN),
    (
        "POST /broadcasting/auth",
        "a signed-in user's channels (keyed_routes.rs)",
    ),
    ("GET /auth/oidc/*", "no SSO provider is set up"),
    (
        "GET /schedules-direct/*",
        "needs a Schedules Direct account (image_routes.rs)",
    ),
    (
        "GET /logo-repository*",
        "off unless an admin publishes the logos to everyone (logo_repository.rs)",
    ),
    ("GET /m3u-tv*", "the web app isn't installed"),
    ("GET /build/{*path}", "no such asset"),
    ("GET /channel/{id}/failovers", VERB),
    ("GET /channel/{id}/stability-test", VERB),
    ("GET /group/{id}/move-channels", VERB),
    ("PATCH /channel/bulk-*", VERB),
    ("PATCH /channel/check-availability", VERB),
    ("PATCH /channel/get", VERB),
    ("PATCH /channel/toggle", VERB),
    ("PATCH /channel/trigger-failover", VERB),
];

const SIGNED: &str = "the address is signed for one file (keyed_routes.rs)";
const PROXY: &str = "takes the proxy's own token (keyed_routes.rs)";
const ADMIN: &str = "admins only (keyed_routes.rs)";
const NOBODY: &str = "closed in production (keyed_routes.rs)";
const VERB: &str = "falls to a route its last part isn't an id for";

/// Nothing listens here, so the checks that open a stream fail at once.
const PROVIDER: &str = "http://127.0.0.1:9";

type Ids = BTreeMap<&'static str, String>;

fn from_now(minutes: i64) -> Timestamp {
    Timestamp::from_second(laravel::now().timestamp().as_second() + minutes * 60).expect("a timestamp")
}

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

/// A playlist's id. Its guide is cached in a file named for it, which every test shares.
pub(crate) fn random_id() -> i64 {
    i64::from(u32::from_be_bytes(std::array::from_fn(|at| laravel::str::uuid().into_bytes()[at])) >> 1)
}

fn uuid() -> String {
    laravel::str::uuid().to_string()
}

async fn user(name: &str) -> laravel::Result<i64> {
    insert(
        "users",
        Values::new()
            .set("name", name)
            .set("email", format!("{name}@example.com"))
            .set("password", "unused")
            .set("permissions", json!(["use_proxy", "use_integrations"])),
    )
    .await
}

async fn token(user: i64) -> laravel::Result<String> {
    let owner = OutputUser::query().find(user).await?.or_abort(404)?;
    let token = owner
        .create_token("api".to_owned())
        .abilities(vec!["*".to_owned()])
        .await?;
    Ok(token.plain_text_token.to_string())
}

/// The Radarr and the Emby server all of a user's playlists share.
async fn servers(owner: i64, folder: &str, marker: Marker) -> laravel::Result<Ids> {
    let name = marker.text();
    let secret = format!("secret-{}", uuid());
    let arr = insert(
        "arr_integrations",
        Values::new()
            .set("name", format!("{name} Radarr"))
            .set("type", "radarr")
            .set("url", format!("http://203.0.113.10:7878/{name}"))
            .set("api_key", laravel::crypt::encrypt_string("key")?)
            .set("guest_enabled", true)
            .set("webhook_secret", secret.as_str())
            .set("user_id", owner),
    )
    .await?;
    let emby = insert(
        "media_server_integrations",
        Values::new()
            .set("name", format!("{name} Emby"))
            .set("type", "emby")
            .set("host", "203.0.113.10")
            .set("api_key", "key")
            .set("user_id", owner),
    )
    .await?;
    let library = uuid();
    insert(
        "emby_library_mappings",
        Values::new()
            .set("uuid", library.as_str())
            .set("media_server_integration_id", emby)
            .set("source_kind", "vod")
            .set("source_identifier", "all")
            .set("source_label", format!("{name} movies"))
            .set("target_library_name", "Movies")
            .set("collection_type", "movies")
            .set("output_path", "/media/strm")
            .set("options", json!({}))
            .set("last_planned_revision", "a".repeat(64))
            .set("user_id", owner),
    )
    .await?;
    Ok(Ids::from([
        ("emby_library", library),
        ("folder", folder.to_owned()),
        ("arr", arr.to_string()),
        ("secret", secret),
        ("emby", emby.to_string()),
    ]))
}

/// A playlist that records, takes requests and browses AIOStreams.
async fn playlist(owner: i64, servers: &Ids, marker: Marker) -> laravel::Result<Ids> {
    let mut ids = servers.clone();
    let name = marker.text();
    let aio = insert(
        "media_server_integrations",
        Values::new()
            .set("name", format!("{name} AIO"))
            .set("type", "aiostreams")
            .set("host", format!("http://203.0.113.10/{name}/manifest.json"))
            .set("manifest_url", format!("http://203.0.113.10/{name}/manifest.json"))
            .set("api_key", "key")
            .set("user_id", owner),
    )
    .await?;
    let address = uuid();
    let playlist = insert(
        "playlists",
        Values::new()
            .set("id", random_id())
            // The owner's own playlist is in every login's answers
            .set("name", if marker == Served { "Provider" } else { name })
            .set("uuid", address.as_str())
            .set("aiostreams_integration_id", aio)
            .set("user_id", owner),
    )
    .await?;
    let setting = insert(
        "dvr_settings",
        Values::new()
            .set("playlist_id", playlist)
            .set("user_id", owner)
            .set("enabled", true)
            .set("max_concurrent_recordings", 1000)
            .set("default_start_early_seconds", 0)
            .set("default_end_late_seconds", 0),
    )
    .await?;
    insert(
        "playlist_request_settings",
        Values::new()
            .set("playlist_id", playlist)
            .set("user_id", owner)
            .set("enabled", true),
    )
    .await?;
    ids.insert("playlist", playlist.to_string());
    ids.insert("playlist_uuid", address);
    ids.insert("setting", setting.to_string());
    ids.insert("aio", aio.to_string());
    Ok(ids)
}

/// A channel, a movie, a series, a guide, a network, a cached file and the owner's recording and
/// rule, in groups of their own of `playlist`.
async fn library(owner: i64, playlist: &Ids, marker: Marker) -> laravel::Result<Ids> {
    let mut ids = playlist.clone();
    let name = marker.text();
    let id = playlist["playlist"].parse::<i64>().unwrap_or_default();
    let item = || {
        Values::new()
            .set("user_id", owner)
            .set("playlist_id", id)
            .set("import_batch_no", "batch")
    };
    let group = |kind: &'static str| {
        insert(
            "groups",
            item()
                .set("name", format!("{name} {kind}"))
                .set("name_internal", format!("{name} {kind}"))
                .set("type", kind),
        )
    };
    let (live, movies) = (group("live").await?, group("vod").await?);
    // One made by hand, the only kind the token API deletes or moves channels to
    let custom_group = insert(
        "groups",
        item()
            .set("name", format!("{name} own"))
            .set("name_internal", format!("{name} own"))
            .set("type", "live")
            .set("custom", true),
    )
    .await?;

    let guide = uuid();
    let epg = insert(
        "epgs",
        Values::new()
            .set("name", format!("{name} guide"))
            .set("uuid", db::raw!("cast({guide} as uuid)"))
            .set("is_cached", true)
            .set(
                "uploads",
                write(&app::support::storage::local_disk(), &ids["folder"], name)?,
            )
            .set("user_id", owner),
    )
    .await?;
    let tvg = format!("{name}.tv");
    let epg_channel = insert(
        "epg_channels",
        Values::new()
            .set("name", name)
            .set("display_name", name)
            .set("channel_id", tvg.as_str())
            .set("epg_id", epg)
            .set("user_id", owner),
    )
    .await?;
    for (title, start) in [("now", -30), ("later", 90)] {
        insert(
            "epg_programmes",
            Values::new()
                .set("epg_id", epg)
                .set("epg_channel_id", tvg.as_str())
                .set("title", format!("{name} news {title}"))
                .set("start_time", from_now(start))
                .set("end_time", from_now(start + 60)),
        )
        .await?;
    }

    let stream = |title: &str, group: i64, kind: &str| {
        item()
            .set("title", title)
            .set("name", title)
            .set("url", format!("{PROVIDER}/{title}.ts"))
            .set("enabled", true)
            .set("group_id", group)
            .set("group", format!("{name} {kind}"))
            .set("group_internal", format!("{name} {kind}"))
    };
    let channel = insert(
        "channels",
        stream(&format!("{name}-channel"), live, "live")
            .set("uuid", uuid())
            .set("catchup", "default")
            .set("catchup_source", format!("{PROVIDER}/{name}/catchup"))
            .set("epg_channel_id", epg_channel),
    )
    .await?;
    let vod = insert(
        "channels",
        stream(&format!("{name}-movie"), movies, "vod")
            .set("is_vod", true)
            .set("container_extension", "mkv")
            .set("tmdb_id", 13)
            .set("last_metadata_fetch", from_now(0))
            .set("info", json!({"plot": format!("{name} plot"), "cast": "Ann Actor"})),
    )
    .await?;
    let category = insert(
        "categories",
        item()
            .set("name", format!("{name} series"))
            .set("name_internal", format!("{name} series")),
    )
    .await?;
    let series = insert(
        "series",
        item()
            .set("name", format!("{name}-series"))
            .set("cast", "Ann Actor")
            .set("last_metadata_fetch", from_now(0))
            .set("enabled", true)
            .set("category_id", category),
    )
    .await?;
    let season = insert(
        "seasons",
        item()
            .set("name", format!("{name} season"))
            .set("series_id", series)
            .set("season_number", 1),
    )
    .await?;
    let episode = insert(
        "episodes",
        item()
            .set("title", format!("{name}-episode"))
            .set("series_id", series)
            .set("season_id", season)
            .set("season", 1)
            .set("episode_num", 1)
            .set("container_extension", "mkv")
            .set("url", format!("{PROVIDER}/{name}-episode.mkv")),
    )
    .await?;

    let network = uuid();
    insert(
        "networks",
        Values::new()
            .set("name", format!("{name} network"))
            .set("uuid", db::raw!("cast({network} as uuid)"))
            .set("broadcast_enabled", true)
            .set("user_id", owner),
    )
    .await?;
    let cached = uuid();
    let file = write(&disk("cache")?, &ids["folder"], name)?;
    insert(
        "cached_content_files",
        Values::new()
            .set("uuid", db::raw!("cast({cached} as uuid)"))
            .set("user_id", owner)
            .set("playlist_id", id)
            .set("cacheable_type", "App\\Models\\Channel")
            .set("cacheable_id", vod)
            .set("content_type", "movie")
            .set("content_fingerprint", format!("{name}-fingerprint"))
            .set("title", format!("{name}-movie"))
            .set("disk", "cache")
            .set("file_path", file)
            .set("status", "completed"),
    )
    .await?;

    for (key, value) in [
        ("group", live),
        ("vod_group", movies),
        ("custom_group", custom_group),
        ("epg", epg),
        ("epg_channel", epg_channel),
        ("channel", channel),
        ("vod", vod),
        ("category", category),
        ("series", series),
        ("episode", episode),
    ] {
        ids.insert(key, value.to_string());
    }
    ids.insert("epg_uuid", guide);
    ids.insert("tvg_id", tvg);
    ids.insert("network", network);
    ids.insert("cached", cached);
    let key = format!("key{id}{channel}");
    insert(
        "short_urls",
        Values::new()
            .set("destination_url", format!("http://203.0.113.10/{name}"))
            .set("url_key", key.as_str())
            .set("default_short_url", format!("http://localhost/s/{key}"))
            .set("single_use", false)
            .set("track_visits", false),
    )
    .await?;
    ids.insert("short_key", key);
    Ok(ids)
}

fn disk(name: &str) -> laravel::Result<PathBuf> {
    app::support::storage::disk_root(name).or_abort(500)
}

/// A file of the marker's on a disk, in the world's folder, by its path there.
fn write(disk: &Path, folder: &str, name: &str) -> laravel::Result<String> {
    let folder = format!("{folder}/{}", uuid());
    std::fs::create_dir_all(disk.join(&folder))?;
    std::fs::write(disk.join(&folder).join("file.ts"), format!("{name} contents"))?;
    std::fs::write(disk.join(&folder).join("file.edl"), "1 2 0\n")?;
    Ok(format!("{folder}/file.ts"))
}

/// A finished recording, one under way, one to come and a series rule on a library's channel.
async fn record(owner: i64, on: &Ids, marker: Marker, guest: Option<i64>) -> laravel::Result<Ids> {
    let mut ids = Ids::new();
    let name = marker.text();
    let common = || {
        Values::new()
            .set("user_id", owner)
            .set("dvr_setting_id", on["setting"].parse::<i64>().unwrap_or_default())
            .set("channel_id", on["channel"].parse::<i64>().unwrap_or_default())
            .set("playlist_auth_id", guest)
    };
    let file = write(&disk("dvr")?, &on["folder"], name)?;
    let rule = insert(
        "dvr_recording_rules",
        common()
            .set("type", "series")
            .set("series_title", format!("{name} show"))
            .set("normalized_title", format!("{name} show"))
            .set("enabled", true),
    )
    .await?;
    ids.insert("rule", rule.to_string());
    for (key, key_uuid, status, start) in [
        ("recording", "recording_uuid", "completed", -180),
        ("running", "running_uuid", "recording", -30),
        ("scheduled", "scheduled_uuid", "scheduled", 300),
    ] {
        let address = uuid();
        let recording = insert(
            "dvr_recordings",
            common()
                .set("uuid", db::raw!("cast({address} as uuid)"))
                .set("title", format!("{name} show {status}"))
                .set("status", status)
                .set("file_path", (status == "completed").then_some(file.as_str()))
                .set(
                    "proxy_network_id",
                    (status == "recording").then(|| format!("{name}-{address}")),
                )
                .set("scheduled_start", from_now(start))
                .set("scheduled_end", from_now(start + 60)),
        )
        .await?;
        ids.insert(key, recording.to_string());
        ids.insert(key_uuid, address);
    }
    Ok(ids)
}

/// A guest of a playlist who may do everything a guest can.
async fn guest(owner: i64, morph: &str, playlist: &str, username: &str) -> laravel::Result<i64> {
    let auth = insert(
        "playlist_auths",
        Values::new()
            .set("name", username)
            .set("username", username)
            .set("password", "secret")
            .set("dvr_enabled", true)
            .set("request_enabled", true)
            .set("aiostreams_enabled", true)
            .set("proxy_enabled", true)
            .set("library_publishing_enabled", true)
            .set("user_id", owner),
    )
    .await?;
    insert(
        "authenticatables",
        Values::new()
            .set("playlist_auth_id", auth)
            .set("authenticatable_type", morph)
            .set("authenticatable_id", playlist.parse::<i64>().unwrap_or_default()),
    )
    .await?;
    Ok(auth)
}

/// A custom playlist of a library's channel, movie and series, with a group of its own: its id
/// and uuid.
async fn custom_playlist(owner: i64, name: &str, library: &mut Ids) -> laravel::Result<(i64, String)> {
    let address = uuid();
    let id = insert(
        "custom_playlists",
        Values::new()
            .set("id", random_id())
            .set("name", name)
            .set("uuid", address.as_str())
            .set("user_id", owner),
    )
    .await?;
    for (table, column, key) in [
        ("channel_custom_playlist", "channel_id", "channel"),
        ("channel_custom_playlist", "channel_id", "vod"),
        ("series_custom_playlist", "series_id", "series"),
    ] {
        db::table(table)
            .insert(
                Values::new()
                    .set(column, library[key].parse::<i64>().unwrap_or_default())
                    .set("custom_playlist_id", id),
            )
            .await?;
    }
    let tag = insert(
        "tags",
        Values::new()
            .set("name", json!({"en": format!("{name} tag")}))
            .set("slug", json!({"en": format!("{name}-tag").to_lowercase()}))
            .set("type", address.as_str()),
    )
    .await?;
    let channel = library["channel"].parse::<i64>().unwrap_or_default();
    for (morph, id) in [("custom_playlist", id), ("App\\Models\\Channel", channel)] {
        db::table("taggables")
            .insert(
                Values::new()
                    .set("tag_id", tag)
                    .set("taggable_type", morph)
                    .set("taggable_id", id),
            )
            .await?;
    }
    library.insert("tag", tag.to_string());
    Ok((id, address))
}

/// A merged playlist of all of one playlist and, though it's a source, nothing of another: its id
/// and uuid.
async fn merged_playlist(owner: i64, whole: &Ids, nothing: &Ids) -> laravel::Result<(i64, String)> {
    let address = uuid();
    let id = insert(
        "merged_playlists",
        Values::new()
            .set("id", random_id())
            .set("name", "Merged")
            .set("uuid", address.as_str())
            .set("user_id", owner),
    )
    .await?;
    for (source, included) in [(whole, true), (nothing, false)] {
        db::table("merged_playlist_playlist")
            .insert(
                Values::new()
                    .set("merged_playlist_id", id)
                    .set("playlist_id", source["playlist"].parse::<i64>().unwrap_or_default())
                    .set("include_live", included)
                    .set("include_vod", included)
                    .set("include_series", included),
            )
            .await?;
    }
    Ok((id, address))
}

/// A login's profile on a playlist, with what it watched, liked, asked for and was told.
async fn profile(
    marker: Marker,
    (morph, playlist): (&str, &str),
    guest: Option<i64>,
    library: &Ids,
) -> laravel::Result<Ids> {
    let mut ids = Ids::new();
    let name = marker.text();
    let container = playlist.parse::<i64>().unwrap_or_default();
    let address: String = Kind::from_morph(morph)
        .map(|kind| db::table(kind.table()))
        .or_abort(500)?
        .filter(col("id").eq(container))
        .value("uuid")
        .await?
        .or_abort(500)?;
    ids.insert(
        "tv_channel",
        match guest {
            Some(guest) => format!("private-tv.{morph}.{address}.{guest}"),
            None => format!("private-tv.{morph}.{address}"),
        },
    );
    let ulid = laravel::str::ulid().to_string();
    let viewer = insert(
        "playlist_viewers",
        Values::new()
            .set("name", format!("{name} viewer"))
            .set("ulid", ulid.as_str())
            .set("is_admin", guest.is_none())
            .set("playlist_auth_id", guest)
            .set("viewerable_type", morph)
            .set("viewerable_id", container),
    )
    .await?;
    ids.insert("viewer", ulid);
    insert(
        "viewer_watch_progress",
        Values::new()
            .set("playlist_viewer_id", viewer)
            .set("content_type", "aiostreams")
            .set("aio_item_id", format!("{name}-aio"))
            .set("title", format!("{name} watched")),
    )
    .await?;
    insert(
        "viewer_favorites",
        Values::new()
            .set("playlist_viewer_id", viewer)
            .set("content_type", "aiostreams")
            .set("aio_item_id", format!("{name}-aio"))
            .set("title", format!("{name} favorite")),
    )
    .await?;
    let notification = uuid();
    db::table("tv_notifications")
        .insert(
            Values::new()
                .set("id", db::raw!("cast({notification} as uuid)"))
                .set("notifiable_type", morph)
                .set("notifiable_id", container)
                .set("playlist_auth_id", guest)
                // One for no guest in particular is for everyone on the playlist
                .set("title", format!("{} message", guest.map_or(Served.text(), |_| name)))
                .set("created_at", from_now(0)),
        )
        .await?;
    ids.insert("notification", notification);
    if let Some(guest) = guest {
        let request = insert(
            "media_requests",
            Values::new()
                .set("playlist_auth_id", guest)
                .set("arr_integration_id", library["arr"].parse::<i64>().unwrap_or_default())
                .set("title", format!("{name} request"))
                .set("status", "completed")
                .set("external_id", "42")
                .set("request_type", "movie")
                .set("payload", json!({}))
                .set("requested_at", from_now(0)),
        )
        .await?;
        ids.insert("request", request.to_string());
    }
    Ok(ids)
}

struct World {
    /// Where its files are, on every disk.
    folder: String,
    /// The ids of its playlists, of every kind.
    playlists: Vec<String>,
    /// Alice, whose playlists these are, and Bob.
    owner: i64,
    foreigner: i64,
    /// What there is to ask for, by who may see it.
    targets: BTreeMap<Marker, Ids>,
    /// Another guest's things on each playlist.
    others: BTreeMap<&'static str, Ids>,
    /// The playlists' ids and uuids, by name (see `morph`).
    containers: BTreeMap<&'static str, (String, String)>,
    guests: BTreeMap<&'static str, i64>,
    /// The owner's profile on each.
    owners: BTreeMap<&'static str, Ids>,
}

impl World {
    async fn new() -> laravel::Result<Self> {
        for (name, value) in [
            ("enable_cache", json!(true)),
            ("copilot_enabled", json!(false)),
            ("sports_espn_enabled", json!(true)),
            ("tmdb_api_key", json!("key")),
        ] {
            db::table("settings")
                .upsert(
                    vec![
                        Values::new()
                            .set("group", "general")
                            .set("name", name)
                            .set("payload", value),
                    ],
                    ["group", "name"],
                    ["payload"],
                )
                .await?;
        }
        let (owner, foreigner) = (user("alice").await?, user("bob").await?);
        let mut targets = BTreeMap::new();
        let folder = format!("access-matrix-{}", uuid());
        let (mine, theirs) = (
            servers(owner, &folder, Served).await?,
            servers(foreigner, &folder, Foreign).await?,
        );
        let provider = playlist(owner, &mine, Served).await?;
        for (marker, user, playlist) in [
            (Served, owner, provider.clone()),
            (Hidden, owner, provider.clone()),
            (Elsewhere, owner, playlist(owner, &mine, Elsewhere).await?),
            (Foreign, foreigner, playlist(foreigner, &theirs, Foreign).await?),
        ] {
            let mut ids = library(user, &playlist, marker).await?;
            let recorded_as = if marker == Served { Owners } else { marker };
            ids.extend(record(user, &ids, recorded_as, None).await?);
            targets.insert(marker, ids);
        }
        // Neither of these is public either
        for marker in [Elsewhere, Foreign] {
            let user = if marker == Foreign { foreigner } else { owner };
            let ids = targets.get_mut(&marker).or_abort(500)?;
            let auth = guest(user, "playlist", &ids["playlist"], &format!("{}-guest", marker.text())).await?;
            let extra = profile(marker, ("playlist", &ids["playlist"]), Some(auth), ids).await?;
            ids.extend(extra);
            let (id, address) = custom_playlist(user, marker.text(), ids).await?;
            let username = format!("{}-custom-guest", marker.text());
            guest(user, "custom_playlist", &id.to_string(), &username).await?;
            ids.insert("custom_uuid", address);
            ids.insert("custom", id.to_string());
        }

        let mut containers = BTreeMap::from([(
            "playlist",
            (provider["playlist"].clone(), provider["playlist_uuid"].clone()),
        )]);
        let alias = uuid();
        let name = Served.text();
        let id = insert(
            "playlist_aliases",
            Values::new()
                .set("id", random_id())
                .set("name", "Alias")
                .set("uuid", alias.as_str())
                .set("playlist_id", provider["playlist"].parse::<i64>().unwrap_or_default())
                .set("username", "alias")
                .set("password", "secret")
                .set(
                    "group_filter",
                    json!({
                        "selected_groups": [format!("{name} live")],
                        "selected_vod_groups": [format!("{name} vod")],
                        "selected_categories": [format!("{name} series")],
                    }),
                )
                .set("user_id", owner),
        )
        .await?;
        containers.insert("alias", (id.to_string(), alias));
        let served = targets.get_mut(&Served).or_abort(500)?;
        let (id, custom) = custom_playlist(owner, "Custom", served).await?;
        let served = targets[&Served].clone();
        containers.insert("custom_playlist", (id.to_string(), custom));

        let (id, merged) = merged_playlist(owner, &provider, &targets[&Elsewhere]).await?;
        containers.insert("merged_playlist", (id.to_string(), merged));
        let from =
            |kind: &str| json!([{"playlist_id": number(&provider, "playlist"), "name": format!("{name} {kind}")}]);
        let address = uuid();
        let alias = insert(
            "playlist_aliases",
            Values::new()
                .set("id", random_id())
                .set("name", "Merged alias")
                .set("uuid", address.as_str())
                .set("merged_playlist_id", id)
                .set(
                    "group_filter",
                    json!({
                        "selected_groups": from("live"),
                        "selected_vod_groups": from("vod"),
                        "selected_categories": from("series"),
                    }),
                )
                .set("user_id", owner),
        )
        .await?;
        containers.insert("merged_alias", (alias.to_string(), address));

        let mut others = BTreeMap::new();
        let mut guests = BTreeMap::new();
        let mut owners = BTreeMap::new();
        for (name, (id, _)) in &containers {
            let on = (morph(name), id.as_str());
            let other = guest(owner, on.0, id, &format!("{name}-other")).await?;
            let mut ids = record(owner, &served, Others, Some(other)).await?;
            ids.extend(profile(Private, on, Some(other), &served).await?);
            others.insert(*name, ids);
            owners.insert(*name, profile(Owners, on, None, &served).await?);
            guests.insert(*name, guest(owner, on.0, id, &format!("{name}-guest")).await?);
        }
        Ok(Self {
            folder,
            playlists: targets
                .values()
                .flat_map(|ids| [ids.get("playlist"), ids.get("custom")])
                .flatten()
                .chain(containers.values().map(|(id, _)| id))
                .cloned()
                .collect(),
            owner,
            foreigner,
            targets,
            others,
            containers,
            guests,
            owners,
        })
    }
}

impl Drop for World {
    /// Removes its files, and the guides cached for its playlists.
    fn drop(&mut self) {
        let local = app::support::storage::local_disk();
        for disk in [Some(local.clone()), disk("cache").ok(), disk("dvr").ok()]
            .into_iter()
            .flatten()
        {
            let _ = std::fs::remove_dir_all(disk.join(&self.folder));
        }
        let ids: Vec<String> = self.playlists.iter().map(|id| format!("-{id}-epg.")).collect();
        let guides = std::fs::read_dir(local.join("playlist-epg-files"));
        for guide in guides.into_iter().flatten().flatten() {
            if ids.iter().any(|id| guide.file_name().to_string_lossy().contains(id)) {
                let _ = std::fs::remove_file(guide.path());
            }
        }
    }
}

/// A caller set up in the world: its login, its token, and what it asks for.
struct Session {
    caller: Caller,
    username: String,
    password: String,
    bearer: Option<String>,
    /// What renews its bearer token.
    refresh: String,
    /// Its own things: what a call mixes another's with.
    own: Ids,
    targets: BTreeMap<Marker, Ids>,
    others: Ids,
}

impl Session {
    async fn new(app: &Application, world: &World, caller: Caller) -> laravel::Result<Self> {
        let container = caller.container();
        let (_, address) = &world.containers[container];
        let guest_name = format!("{container}-guest");
        let (username, password) = match caller {
            PlaylistOwner | AliasOwner | CustomOwner | MergedOwner | MergedAliasOwner => {
                ("alice".to_owned(), address.clone())
            }
            AliasLogin => ("alias".to_owned(), "secret".to_owned()),
            WrongPassword => (guest_name, "wrong".to_owned()),
            PlaylistGuest | AliasGuest | CustomGuest | MergedGuest | MergedAliasGuest | DisabledGuest
            | ExpiredGuest => (guest_name, "secret".to_owned()),
            NoLogin | Token | ForeignToken => ("nobody".to_owned(), "nothing".to_owned()),
        };
        // A login's token is taken before the login stops working
        let mut refresh = "none".to_owned();
        let bearer = match caller {
            Token => Some(token(world.owner).await?),
            ForeignToken => Some(token(world.foreigner).await?),
            NoLogin => None,
            WrongPassword => Some("1|wrong".to_owned()),
            _ => {
                let pair = app
                    .post("/api/accounts/token")
                    .with_ip(random_ip())
                    .json(json!({"username": username, "password": password}))
                    .await
                    .assert_ok()
                    .json();
                refresh = pair["refresh"].as_str().unwrap_or_default().to_owned();
                pair["access"].as_str().map(str::to_owned)
            }
        };
        // And its stream ids, of the channels it isn't listed too
        let login = login::credentials(&username, &password, laravel::now().timestamp()).await?;
        let stream_ids = login.as_ref().and_then(StreamIds::of);
        let logins = || db::table("playlist_auths").filter(col("user_id").eq(world.owner));
        match caller {
            DisabledGuest => {
                logins().update(Values::new().set("enabled", false)).await?;
            }
            ExpiredGuest => {
                logins().update(Values::new().set("expires_at", from_now(-60))).await?;
            }
            _ => {}
        }

        // What it's served comes through its own playlist
        let mut targets = world.targets.clone();
        let served = targets.get_mut(&Served).or_abort(500)?;
        served.insert("playlist_uuid", address.clone());
        let others = world.others[container].clone();
        for ids in targets.values_mut() {
            let stream = match &stream_ids {
                Some(stream_ids) => stream_ids.id(ids["channel"].parse().unwrap_or_default()),
                None => uuid(),
            };
            ids.insert("stream_uuid", stream);
            if !ids.contains_key("custom_uuid") {
                ids.insert("custom_uuid", world.containers["custom_playlist"].1.clone());
            }
        }
        // A guest has recordings and a profile of its own
        if [PlaylistGuest, AliasGuest, CustomGuest, MergedGuest, MergedAliasGuest].contains(&caller) {
            let auth = world.guests[container];
            let ids = &world.containers[container].0;
            let library = targets[&Served].clone();
            let mut mine = record(world.owner, &library, Served, Some(auth)).await?;
            mine.extend(profile(Served, (morph(container), ids), Some(auth), &library).await?);
            targets.get_mut(&Served).or_abort(500)?.extend(mine);
        }
        if [
            PlaylistOwner,
            AliasOwner,
            AliasLogin,
            CustomOwner,
            MergedOwner,
            MergedAliasOwner,
        ]
        .contains(&caller)
        {
            let served = targets.get_mut(&Served).or_abort(500)?;
            served.insert("tv_channel", format!("private-tv.{}.{address}", morph(container)));
            served.insert("notification", world.owners[container]["notification"].clone());
            served.insert("viewer", world.owners[container]["viewer"].clone());
        }
        let own = targets[if caller == ForeignToken { &Foreign } else { &Served }].clone();
        Ok(Self {
            caller,
            username,
            password,
            bearer,
            refresh,
            own,
            targets,
            others,
        })
    }
}

impl Session {
    /// What it's served, but for the recordings, profile and messages of another guest of the
    /// same playlist.
    fn with_others(&self) -> Ids {
        let mut ids = self.targets[&Served].clone();
        ids.extend(self.others.clone());
        ids
    }
}

/// An address of its own for each call, so none is throttled.
fn random_ip() -> std::net::IpAddr {
    let bytes = laravel::str::uuid().into_bytes();
    std::net::Ipv4Addr::new(100, bytes[0] & 0x7f, bytes[1], bytes[2]).into()
}

#[derive(Clone)]
struct Call {
    /// The route or action, as `UNREACHED` names it.
    name: String,
    target: Marker,
    method: Method,
    uri: String,
    body: Option<Value>,
    /// What this answer may show: what the caller sees, or what the address serves.
    allowed: Vec<Marker>,
    /// Whether an answer at all is a leak, as it names nothing.
    silent: bool,
    /// What it was sent, when it answers with that.
    echoed: Option<String>,
}

fn params(uri: &str) -> Vec<&str> {
    uri.split('{')
        .skip(1)
        .filter_map(|part| part.split_once('}').map(|(param, _)| param))
        .collect()
}

/// What a parameter may be filled with, or `None` for one this file doesn't know.
fn values(method: &Method, uri: &str, param: &str, ids: &Ids, session: &Session) -> Option<Vec<String>> {
    let id = |key: &str| vec![ids.get(key).cloned().unwrap_or_else(|| "0".to_owned())];
    let fixed = |values: &[&str]| values.iter().map(|value| (*value).to_owned()).collect::<Vec<_>>();
    let under = |prefix: &str| uri.starts_with(prefix);
    Some(match param {
        "username" => vec![session.username.clone()],
        "password" => vec![session.password.clone()],
        "uuid" if under("/dvr/") && uri.ends_with("/live.m3u8") => id("running_uuid"),
        "uuid" if under("/dvr/") => id("recording_uuid"),
        "uuid" if under("/custom-playlist/") => id("custom_uuid"),
        "uuid" if under("/epg/") || under("/api/epg/{uuid}") => id("epg_uuid"),
        "uuid" if under("/proxy/ts/stream/") => id("stream_uuid"),
        "uuid" => id("playlist_uuid"),
        "record" if uri == "/epgs/{record}/epg.xml" => id("epg_uuid"),
        "record" => id("channel"),
        "file" if under("/dvr/") => id("recording_uuid")
            .into_iter()
            .map(|uuid| format!("{uuid}.ts"))
            .collect(),
        "file" if under("/cached-content/") => id("cached").into_iter().map(|uuid| format!("{uuid}.mkv")).collect(),
        "file" if under("/network/") => fixed(&["now-playing", "playlist.m3u", "stream.ts", "live1.ts"]),
        "file" if under("/lang/") => fixed(&["en.json"]),
        "file" if uri.contains("/aiostreams/") => fixed(&["top.json"]),
        "stream" => ["channel", "vod", "episode"]
            .iter()
            .map(|key| format!("{}.ts", id(key)[0]))
            .collect(),
        "stream_id" => id("vod"),
        "id" if under("/recordings/{id}/stop") => id("running"),
        "id" if under("/recordings/{id}/extend") => id("scheduled"),
        "id" if under("/recordings/") => id("recording"),
        "id" if under("/channel/") || uri.contains("/channels/") => id("channel"),
        "secret" => id("secret"),
        "key" => id("short_key"),
        "id" if uri == "/group/{id}" && method == Method::DELETE => id("custom_group"),
        "id" if under("/group/") => id("group"),
        "id" if uri.contains("/groups/") => id("tag"),
        "id" if uri.contains("/notifications/") => id("notification"),
        "id" if under("/laravel-horizon/") => fixed(&["1"]),
        "network" => id("network"),
        "epg" => id("epg_uuid"),
        "integration" => id("aio"),
        "item" => id("vod"),
        "segment" => id("vod").into_iter().map(|vod| format!("{vod}.mkv")).collect(),
        "action" => fixed(&["catalog"]),
        "kind" => fixed(&["movie"]),
        "duration" => fixed(&["60"]),
        "date" => vec![from_now(-120).strftime("%Y-%m-%d:%H-%M").to_string()],
        "search" => fixed(&["zz"]),
        "filename" if under("/network/") => fixed(&["live.m3u8"]),
        "*path" if under("/recordings/") => fixed(&["live.m3u8"]),
        "filename" | "*path" | "*rest" | "*view" | "tag" | "page" | "hash" | "encoded" => fixed(&["x"]),
        _ => return None,
    })
}

/// A path with each parameter filled in each way there is, or the parameter nothing fills.
fn fill(method: &Method, uri: &str, ids: &Ids, session: &Session) -> Result<Vec<String>, String> {
    let mut filled = vec![uri.to_owned()];
    for param in params(uri) {
        let values = values(method, uri, param, ids, session).ok_or_else(|| format!("{uri}: {{{param}}}"))?;
        filled = filled
            .iter()
            .flat_map(|uri| {
                values
                    .iter()
                    .map(move |value| uri.replacen(&format!("{{{param}}}"), value, 1))
            })
            .collect();
    }
    Ok(filled)
}

fn number(ids: &Ids, key: &str) -> Value {
    json!(ids.get(key).and_then(|id| id.parse::<i64>().ok()).unwrap_or_default())
}

fn text(ids: &Ids, key: &str) -> Value {
    json!(ids.get(key).cloned().unwrap_or_default())
}

/// Every field the routes read, from one library.
fn body(uri: &str, ids: &Ids, session: &Session) -> Value {
    let stamp = |minutes: i64| from_now(minutes).to_string();
    let mut body = json!({
        "username": session.username,
        "password": session.password,
        "ids": [number(ids, "channel")],
        "channel_ids": [number(ids, "channel")],
        "failover_channel_ids": [number(ids, "vod")],
        "mappings": [{
            "primary_channel_id": number(ids, "channel"),
            "failover_channel_ids": [number(ids, "vod")],
        }],
        "channel_id": number(ids, "channel"),
        "channel": number(ids, "channel"),
        "playlist_uuid": text(ids, "playlist_uuid"),
        "group_id": number(ids, "group"),
        "target_group_id": number(ids, "custom_group"),
        "epg_channel_id": number(ids, "epg_channel"),
        "updates": {"enabled": true, "group_id": number(ids, "group")},
        "enabled": true,
        "name": "Renamed",
        "title": "Renamed",
        "tvg_id": text(ids, "tvg_id"),
        "description": "New",
        "extra_minutes": 5,
        "start_time": stamp(900),
        "end_time": stamp(960),
        "log": "a log",
        "token": uuid(),
        "platform": "ios",
        "channel_name": text(ids, "tv_channel"),
        "channel_number": 7,
        "url": format!("{PROVIDER}/new"),
        "type": "live",
        "client_id": "player",
        "socket_id": "1.1",
        "stream_id": number(ids, "channel"),
        "refresh": session.refresh,
        "device_code": "none",
    });
    // The TV app's routes take a login and an id, the token API's an address and a name
    if !uri.starts_with("/api/") {
        body.as_object_mut()
            .map(|body| (body.remove("username"), body.remove("password")));
        body["stream_id"] = json!("stream-1");
    }
    // Deleted with what was moved to it
    if uri == "/group/{id}" {
        body["target_group_id"] = Value::Null;
        body["force"] = json!(true);
    }
    // Rules that match a description are refused
    if uri.starts_with("/series-rules") {
        body.as_object_mut().map(|body| body.remove("description"));
    }
    body
}

/// The routes that take no session, as the router has them, but for the sign-in pages.
fn routes(app: &Application) -> Vec<(Method, String)> {
    app.routes()
        .iter()
        .filter(|route| {
            !route.middleware.iter().any(|middleware| {
                middleware == "laravel::auth::middleware::Authenticate"
                    || middleware.starts_with("laravel::auth::middleware::RedirectIfAuthenticated")
            })
        })
        .flat_map(|route| {
            let uri = route.uri.clone();
            route
                .methods
                .iter()
                .filter(|method| *method != "HEAD")
                .filter_map(move |method| Some((method.parse().ok()?, uri.clone())))
        })
        .collect()
}

/// Whether a route is one of the Xtream API's, whose actions are called one by one.
fn is_xtream(uri: &str) -> bool {
    ["/player_api.php", "/get.php"].contains(&uri)
}

fn route_calls(app: &Application, session: &Session, unknown: &mut BTreeSet<String>) -> Vec<Call> {
    let mut calls = Vec::new();
    let others = session.with_others();
    for (method, uri) in routes(app) {
        if is_xtream(&uri) {
            continue;
        }
        for target in TARGETS.into_iter().chain([Private]) {
            let ids = session.targets.get(&target).unwrap_or(&others);
            // The pages' fallbacks look nothing up
            if uri.ends_with("{*rest}") && target != Foreign {
                continue;
            }
            let mut allowed = session.caller.sees().to_vec();
            if BY_ADDRESS.contains(&uri.as_str()) {
                allowed.push(if target == Private { Served } else { target });
            }
            if BY_PLAYLIST_ADDRESS.contains(&uri.as_str()) {
                allowed.push(if target == Private { Served } else { target });
                // The whole playlist's address, not the alias's or the custom playlist's
                if target == Hidden || ([Served, Private].contains(&target) && session.caller.container() == "playlist")
                {
                    allowed.extend([Served, Hidden]);
                }
            }
            // Another's throughout, then in a call on something of the caller's own, and back
            let mut mixes = vec![(ids, ids)];
            if method != Method::GET && target != Served {
                mixes.extend([(&session.own, ids), (ids, &session.own)]);
            }
            for (path, sent) in mixes {
                let filled = match fill(&method, &uri, path, session) {
                    Ok(filled) => filled,
                    Err(param) => {
                        unknown.insert(param);
                        continue;
                    }
                };
                for filled in filled {
                    let login = format!("username={}&password={}", session.username, session.password);
                    calls.push(Call {
                        name: format!("{method} {uri}"),
                        target,
                        method: method.clone(),
                        uri: if uri.ends_with("/logs") {
                            format!("{filled}?device_id=device")
                        } else if method == Method::GET || uri == "/series-rules" {
                            let query = format!(
                                "tvg_id={}&playlist_uuid={}&group_id={}&title=Renamed",
                                sent["tvg_id"], sent["playlist_uuid"], sent["group"]
                            );
                            format!("{filled}?{login}&{query}")
                        } else {
                            filled
                        },
                        body: (method != Method::GET).then(|| body(&uri, sent, session)),
                        allowed: allowed.clone(),
                        silent: uri == "/api/tv/{username}/{password}/broadcasting/auth"
                            && target != Served
                            && !std::ptr::eq(sent, &session.own),
                        echoed: ECHOES.contains(&uri.as_str()).then(|| sent["tvg_id"].clone()),
                    });
                }
            }
        }
    }
    calls
}

/// The inputs an action is called with, for one library.
fn inputs(action: &str, ids: &Ids) -> Vec<Value> {
    let day = 86_400;
    let now = laravel::now().timestamp().as_second();
    let item = |kind: &str, key: &str| json!({"content_type": kind, "type": kind, "stream_id": number(ids, key)});
    let common = json!({
        "vod_id": number(ids, "vod"),
        "series_id": number(ids, "series"),
        "stream_id": number(ids, "channel"),
        "stream_ids": text(ids, "channel"),
        "channel_id": number(ids, "channel"),
        "rule_id": number(ids, "rule"),
        "recording_id": text(ids, "recording_uuid"),
        "viewer_id": text(ids, "viewer"),
        "request_id": number(ids, "request"),
        "name": "Ann Actor",
        "title": format!("New show {}", text(ids, "channel")),
        "q": "news",
        "query": "news",
        "limit": 50,
        "start_time": from_now(600).to_string(),
        "end_time": from_now(660).to_string(),
        "priority": 40,
        "position_seconds": 10,
        "duration_seconds": 100,
        "completed": false,
        "leagues": "soccer/eng.1",
        "league": "soccer/eng.1",
        "fixture": "1",
        "from": now,
        "to": now + day,
        "team_key": "soccer/eng.1:1",
        "followed": true,
        "favorited": true,
        "follows": [{"team_key": "soccer/eng.1:1", "name": "Team"}],
        "favorites": [{"content_type": "live", "stream_id": number(ids, "channel"), "favorited": true}],
        "api_version": 1,
        "integration_id": number(ids, "aio"),
        "catalog_id": "top",
        "id": "tt1",
        "external_id": 7,
        "writable_paths": ["/media"],
        "mapping_uuid": text(ids, "emby_library"),
        "revision": "a".repeat(64),
        "status": "success",
    });
    let with = |extra: Value| {
        let mut input = common.clone();
        if let (Some(input), Some(extra)) = (input.as_object_mut(), extra.as_object()) {
            input.extend(extra.clone());
        }
        input
    };
    match action {
        "get_progress" | "update_progress" | "toggle_favorite" | "get_favorites" => vec![
            with(item("live", "channel")),
            with(item("vod", "vod")),
            with(item("episode", "episode")),
            with(item("dvr_recording", "recording")),
            with(
                json!({"content_type": "aiostreams", "type": "aiostreams", "aio_item_id": "tt1", "stream_id": Value::Null}),
            ),
        ],
        "cancel_dvr_recording" => vec![with(json!({"recording_id": text(ids, "scheduled_uuid")}))],
        "get_recently_watched" => vec![with(json!({"include_up_next": true}))],
        "get_dvr_recordings" => vec![with(json!({"status": Value::Null, "offset": 0}))],
        "request_search" => vec![with(json!({"type": "movie"}))],
        "request_submit" => vec![with(
            json!({"type": "movie", "external_id": 13, "integration_id": number(ids, "arr")}),
        )],
        "get_aiostreams_catalog" | "get_aiostreams_meta" | "get_aiostreams_streams" => {
            vec![with(json!({"type": "movie"}))]
        }
        "m3u_editor_register_publisher" | "m3u_editor_sync_result" => {
            vec![with(json!({"integration_id": number(ids, "emby")}))]
        }
        // A listing whole, then one group's
        "get_live_streams" => vec![with(json!({})), with(json!({"category_id": number(ids, "group")}))],
        "get_vod_streams" => vec![with(json!({})), with(json!({"category_id": number(ids, "vod_group")}))],
        "get_series" => vec![with(json!({})), with(json!({"category_id": number(ids, "category")}))],
        _ => vec![common.clone()],
    }
}

fn action_calls(session: &Session) -> Vec<Call> {
    let others = session.with_others();
    let mut calls = Vec::new();
    for action in app::xtream::actions() {
        for (target, ids) in TARGETS
            .iter()
            .map(|target| (*target, &session.targets[target]))
            .chain([(Private, &others)])
        {
            for mut input in inputs(action, ids) {
                input["username"] = json!(session.username);
                input["password"] = json!(session.password);
                input["action"] = json!(action);
                calls.push(Call {
                    name: format!("action {action}"),
                    target,
                    // The M3U output reads its login from the address
                    method: if action == "m3u_plus" {
                        Method::GET
                    } else {
                        Method::POST
                    },
                    uri: if action == "m3u_plus" {
                        format!(
                            "/get.php?username={}&password={}&type=m3u_plus",
                            session.username, session.password
                        )
                    } else {
                        "/player_api.php".to_owned()
                    },
                    body: (action != "m3u_plus").then_some(input),
                    allowed: session.caller.sees().to_vec(),
                    silent: false,
                    echoed: None,
                });
            }
        }
    }
    calls
}

/// Whether a call writes, which goes before the reads so they show what it did, or deletes, which
/// goes last.
fn order(call: &Call) -> u8 {
    let deletes = ["delete", "cancel", "remove", "dismiss", "/stop"];
    let writes = ["create", "update", "toggle", "sync", "submit", "register", "schedule"];
    if call.name == "DELETE /group/{id}" {
        // Its channels go with it
        3
    } else if call.method == Method::DELETE || deletes.iter().any(|word| call.name.contains(word)) {
        2
    } else if writes.iter().any(|word| call.name.contains(word))
        || (call.method != Method::GET && !call.name.starts_with("action"))
    {
        0
    } else {
        1
    }
}

/// What names a row's owner's things, and so what a new row mustn't point at.
const REFERENCES: [(&str, &str); 10] = [
    ("target_group_id", "custom_group"),
    ("group_id", "custom_group"),
    ("channel_id", "channel"),
    ("channel_failover_id", "channel"),
    ("channel_failover_id", "vod"),
    ("group_id", "group"),
    ("group_id", "vod_group"),
    ("epg_channel_id", "epg_channel"),
    ("series_id", "series"),
    ("category_id", "category"),
];

/// Logs every row written from here on, as it was and as it became.
async fn watch_rows() -> laravel::Result<()> {
    let run = async |sql: String| db::default_connection()?.query(AssertSqlSafe(sql)).statement().await;
    let tables: Vec<String> = db::table("information_schema.tables")
        .filter(col("table_schema").eq("public") & col("table_type").eq("BASE TABLE"))
        .pluck("table_name")
        .await?;
    run("CREATE TABLE access_log (id bigserial, name text, row jsonb)".to_owned()).await?;
    run(
        "CREATE FUNCTION access_log() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
         IF TG_OP = 'UPDATE' AND to_jsonb(OLD) = to_jsonb(NEW) THEN RETURN NULL; END IF; \
         IF TG_OP <> 'INSERT' THEN INSERT INTO access_log (name, row) VALUES (TG_TABLE_NAME, to_jsonb(OLD)); END IF; \
         IF TG_OP <> 'DELETE' THEN INSERT INTO access_log (name, row) VALUES (TG_TABLE_NAME, to_jsonb(NEW)); END IF; \
         RETURN NULL; END $$"
            .to_owned(),
    )
    .await?;
    for table in tables {
        run(format!(
            "CREATE TRIGGER access_log AFTER INSERT OR UPDATE OR DELETE ON \"{table}\" \
             FOR EACH ROW EXECUTE FUNCTION access_log()"
        ))
        .await?;
    }
    Ok(())
}

/// The rows written since the last look, with their tables.
async fn written() -> laravel::Result<Vec<(String, Value)>> {
    let rows: Vec<(i64, String, Value)> = db::table("access_log")
        .select(["id", "name", "row"])
        .order_by("id")
        .get()
        .await?;
    if let Some((last, _, _)) = rows.last() {
        db::table("access_log").filter(col("id").le(*last)).delete().await?;
    }
    Ok(rows.into_iter().map(|(_, name, row)| (name, row)).collect())
}

/// Whether a row names or points at something of the marker's.
fn is_of(row: &Value, marker: Marker, session: &Session) -> bool {
    let points = |ids: &Ids| {
        REFERENCES.iter().any(|(column, key)| {
            row[*column]
                .as_i64()
                .is_some_and(|id| ids.get(*key) == Some(&id.to_string()))
        })
    };
    row.to_string().contains(marker.text()) || session.targets.get(&marker).is_some_and(points)
}

/// All an answer shows: its headers, and its body (unzipped).
fn shown(response: &TestResponse) -> String {
    let mut text = String::new();
    for value in response.headers().values() {
        text.push_str(&String::from_utf8_lossy(value.as_bytes()));
        text.push('\n');
    }
    let bytes = response.bytes();
    if bytes.starts_with(&[0x1f, 0x8b]) {
        let _ = flate2::read::GzDecoder::new(bytes.as_ref()).read_to_string(&mut text);
    } else {
        text.push_str(&String::from_utf8_lossy(bytes));
    }
    text
}

/// What was asked of a provider or the proxy since the last look.
fn asked(http: &HttpFake, seen: &mut usize) -> String {
    let sent = http.sent();
    let text = sent[*seen..]
        .iter()
        .map(|request| {
            let body = request.json::<Value>().map(|body| body.to_string()).unwrap_or_default();
            format!("{} {body}\n", request.url())
        })
        .collect();
    *seen = sent.len();
    text
}

/// What the providers and the proxy answer.
fn upstreams() -> HttpFake {
    client::fake()
        .with("*/streams/by-metadata*", json!({"matching_streams": []}))
        .with("*/streams", json!({"stream_id": "stream-1"}))
        .with("*/transcode", json!({"stream_id": "transcoded-1"}))
        .with("*/search/person*", json!({"results": [{"id": 31}]}))
        .with(
            "*/person/31/combined_credits*",
            json!({"cast": [{"id": 13, "media_type": "movie", "title": "A Movie", "release_date": "1994-07-06"}]}),
        )
        .with("*/person/31*", json!({"name": "Ann Actor"}))
        .with(
            "*/api/v3/movie/lookup*",
            json!([{"title": "A Movie", "tmdbId": 13, "year": 1994}]),
        )
        .with("*/api/v3/qualityprofile*", json!([{"id": 1, "name": "Any"}]))
        .with("*/api/v3/rootfolder*", json!([{"id": 1, "path": "/movies"}]))
        .with("*/api/v3/movie*", json!({"id": 1}))
        .with("*/catalog/*", json!({"metas": []}))
        .with("*/meta/*", json!({"meta": {"id": "tt1", "name": "A Movie"}}))
        .with("*", json!({}))
}

/// What came of a caller's calls.
struct Sweep {
    leaks: Vec<String>,
    /// The routes and actions called, and those that got an answer.
    called: BTreeSet<String>,
    reached: BTreeSet<String>,
}

/// Makes every call as `caller`, or only those for what it's served (`entitled`).
async fn sweep(
    app: &Application,
    http: &HttpFake,
    world: &World,
    caller: Caller,
    entitled: bool,
) -> laravel::Result<Sweep> {
    let session = Session::new(app, world, caller).await?;
    let mut unknown = BTreeSet::new();
    let mut calls = action_calls(&session);
    calls.extend(route_calls(app, &session, &mut unknown));
    calls.sort_by_key(order);
    assert!(unknown.is_empty(), "parameters `values` doesn't fill: {unknown:#?}");

    let mut leaks = Vec::new();
    let (mut called, mut reached) = (BTreeSet::new(), BTreeSet::new());
    let mut seen = http.sent().len();
    // What setting up wrote
    written().await?;
    for call in calls.into_iter().filter(|call| !entitled || call.target == Served) {
        let mut request = app
            .request(call.method.clone(), &call.uri)
            .with_ip(random_ip())
            .header(header::ACCEPT.as_str(), "application/json");
        if let Some(bearer) = &session.bearer {
            request = request.token(bearer);
        }
        if let Some(body) = &call.body {
            request = request.json(body);
        }
        let response = request.await;
        let status = response.status().as_u16();
        assert_ne!(status, 429, "{} was throttled", call.name);
        let mut answer = shown(&response);
        if let Some(echoed) = &call.echoed {
            answer = answer.replace(echoed.as_str(), "");
        }
        let upstream = asked(http, &mut seen);
        let mut found = Vec::new();
        for marker in MARKERS.into_iter().filter(|marker| !call.allowed.contains(marker)) {
            if answer.contains(marker.text()) {
                found.push(format!("shows {marker:?}"));
            }
            // The proxy knows a stream by its channel's id
            let channel = session
                .targets
                .get(&marker)
                .map(|ids| format!("value={}&", ids["channel"]));
            if upstream.contains(marker.text()) || channel.is_some_and(|channel| upstream.contains(&channel)) {
                found.push(format!("asks upstream for {marker:?}"));
            }
        }
        if status < 400 && call.silent {
            found.push("answers".to_owned());
        }
        for (table, row) in written().await? {
            for marker in MARKERS.into_iter().filter(|marker| !call.allowed.contains(marker)) {
                if is_of(&row, marker, &session) {
                    found.push(format!("writes {marker:?} in {table}"));
                }
            }
        }
        found.dedup();
        if !found.is_empty() {
            leaks.push(format!(
                "{} for {:?} -> {status}: {}",
                call.name,
                call.target,
                found.join(", ")
            ));
        }
        // Another verb's route
        if status != 405 {
            called.insert(call.name.clone());
        }
        if status < 400 {
            reached.insert(call.name);
        }
    }
    leaks.dedup();
    Ok(Sweep { leaks, called, reached })
}

async fn assert_no_leaks(app: &Application, caller: Caller) -> laravel::Result<()> {
    let _fakes = (queue::fake(), broadcast::fake());
    let http = upstreams();
    let world = World::new().await?;
    watch_rows().await?;
    let Sweep { leaks, .. } = sweep(app, &http, &world, caller, false).await?;
    assert!(leaks.is_empty(), "{caller:?} ({}):\n{}", leaks.len(), leaks.join("\n"));
    Ok(())
}

/// A test for each caller, so they run side by side.
macro_rules! callers {
    ($($name:ident: $caller:ident,)*) => {
        $(
            #[laravel::test]
            async fn $name(app: Application) -> laravel::Result<()> {
                assert_no_leaks(&app, $caller).await
            }
        )*
    };
}

callers! {
    a_playlists_owner_reaches_only_that_playlist: PlaylistOwner,
    a_playlists_guest_reaches_only_that_playlist_and_their_own_things: PlaylistGuest,
    an_aliass_owner_login_reaches_only_what_it_serves: AliasOwner,
    an_aliass_own_login_reaches_only_what_it_serves: AliasLogin,
    an_aliass_guest_reaches_only_what_it_serves: AliasGuest,
    a_custom_playlists_owner_login_reaches_only_what_it_serves: CustomOwner,
    a_custom_playlists_guest_reaches_only_what_it_serves: CustomGuest,
    a_merged_playlists_owner_login_reaches_only_what_it_serves: MergedOwner,
    a_merged_playlists_guest_reaches_only_what_it_serves: MergedGuest,
    a_merged_aliass_owner_login_reaches_only_what_it_serves: MergedAliasOwner,
    a_merged_aliass_guest_reaches_only_what_it_serves: MergedAliasGuest,
    a_token_reaches_only_its_users_things: Token,
    another_users_token_reaches_nothing: ForeignToken,
    no_login_reaches_nothing: NoLogin,
    a_wrong_password_reaches_nothing: WrongPassword,
    a_disabled_guest_reaches_nothing: DisabledGuest,
    an_expired_guest_reaches_nothing: ExpiredGuest,
}

/// A refusal says nothing where nobody gets in: each route and action answers a guest or the
/// owner's token, asking for their own, or is in [`UNREACHED`].
#[laravel::test]
async fn every_route_and_action_is_reached_by_someone(app: Application) -> laravel::Result<()> {
    let _fakes = (queue::fake(), broadcast::fake());
    let http = upstreams();
    let world = World::new().await?;
    watch_rows().await?;
    let guest = sweep(&app, &http, &world, PlaylistGuest, true).await?;
    let token = sweep(&app, &http, &world, Token, true).await?;
    let refused: BTreeSet<&String> = guest
        .called
        .iter()
        .filter(|name| !guest.reached.contains(*name) && !token.reached.contains(*name))
        .collect();
    let covers = |entry: &str, name: &str| match entry.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => name == entry,
    };
    let missing: Vec<&&String> = refused
        .iter()
        .filter(|name| !UNREACHED.iter().any(|(entry, _)| covers(entry, name)))
        .collect();
    let stale: Vec<&str> = UNREACHED
        .iter()
        .map(|(entry, _)| *entry)
        .filter(|entry| !refused.iter().any(|name| covers(entry, name)))
        .collect();
    assert!(missing.is_empty(), "refuse everyone: {missing:#?}");
    assert!(stale.is_empty(), "in UNREACHED, but reached or gone: {stale:#?}");
    Ok(())
}

/// A name that climbs out of its folder or address to `file`, after `valid` (whose extension it
/// keeps) or alone, with either slash.
fn climbing(valid: &str, file: &Path) -> Vec<String> {
    let (stem, extension) = valid.rfind('.').map_or((valid, ""), |dot| valid.split_at(dot));
    let climb = format!("{}{}{extension}", "../".repeat(24), &file.to_string_lossy()[1..]);
    vec![
        climb.clone(),
        format!("{stem}/{climb}"),
        format!(r"{stem}\{}", climb.replace('/', r"\")),
    ]
}

/// Where a request to a provider or the proxy climbed to `file`: in its own address, or in one it
/// carries.
fn climbed(http: &HttpFake, seen: &mut usize, file: &str) -> Option<String> {
    fn addresses(value: &Value, found: &mut Vec<String>) {
        match value {
            Value::String(text) => found.push(text.clone()),
            Value::Array(items) => items.iter().for_each(|item| addresses(item, found)),
            Value::Object(fields) => fields.values().for_each(|field| addresses(field, found)),
            _ => {}
        }
    }
    let sent = http.sent();
    let mut asked = Vec::new();
    for request in &sent[*seen..] {
        asked.push(request.url().to_string());
        if let Ok(body) = request.json::<Value>() {
            addresses(&body, &mut asked);
        }
    }
    *seen = sent.len();
    asked.into_iter().find(|address| {
        client::reqwest::Url::parse(address).is_ok_and(|url| {
            url.path_segments()
                .is_some_and(|mut segments| segments.any(|segment| segment.starts_with(file)))
        })
    })
}

/// The router decodes a path, so a name in one may hold a slash. Each part of every route's path,
/// and each field of every action, is a name that climbs: none may read a file outside its folder,
/// or ask a provider or the proxy for another of its addresses.
async fn assert_names_stay_put(app: &Application, caller: Caller) -> laravel::Result<()> {
    let _fakes = (queue::fake(), broadcast::fake());
    let http = upstreams();
    let world = World::new().await?;
    let session = Session::new(app, &world, caller).await?;
    let ids = &session.targets[&Served];

    // Outside every disk, with each extension a route asks for
    let name = format!("climbed-{}", uuid());
    let folder = std::fs::canonicalize(std::env::temp_dir())?.join(&name);
    std::fs::create_dir_all(&folder)?;
    for extension in ["", ".ts", ".mkv", ".mp4", ".m3u8", ".json"] {
        std::fs::write(folder.join(format!("{name}{extension}")), &name)?;
    }
    let file = folder.join(&name);

    let mut calls: Vec<(String, Method, String, Option<Value>)> = Vec::new();
    for (method, uri) in routes(app).into_iter().filter(|(_, uri)| !is_xtream(uri)) {
        for climber in params(&uri) {
            let Some(valid) = values(&method, &uri, climber, ids, &session) else {
                continue;
            };
            for valid in valid {
                for climb in climbing(&valid, &file) {
                    let mut path = uri.clone();
                    for param in params(&uri) {
                        let value = if param == climber {
                            app::support::url::rawurlencode(&climb)
                        } else {
                            values(&method, &uri, param, ids, &session).unwrap_or_default()[0].clone()
                        };
                        path = path.replacen(&format!("{{{param}}}"), &value, 1);
                    }
                    calls.push((
                        format!("{method} {uri} {{{climber}}}"),
                        method.clone(),
                        format!("{path}?username={}&password={}", session.username, session.password),
                        (method != Method::GET).then(|| body(&uri, ids, &session)),
                    ));
                }
            }
        }
    }
    for action in app::xtream::actions().filter(|action| *action != "m3u_plus") {
        for mut input in inputs(action, ids) {
            input["username"] = json!(session.username);
            input["password"] = json!(session.password);
            input["action"] = json!(action);
            let fields: Vec<String> = input
                .as_object()
                .map(|input| input.keys().cloned().collect())
                .unwrap_or_default();
            for field in fields {
                if ["username", "password", "action"].contains(&field.as_str()) {
                    continue;
                }
                let valid = match &input[&field] {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                for climb in climbing(&valid, &file) {
                    let mut input = input.clone();
                    input[&field] = json!(climb);
                    calls.push((
                        format!("action {action} [{field}]"),
                        Method::POST,
                        "/player_api.php".to_owned(),
                        Some(input),
                    ));
                }
            }
        }
    }

    let mut escapes = BTreeSet::new();
    let mut seen = http.sent().len();
    for (called, method, uri, body) in calls {
        let mut request = app
            .request(method, &uri)
            .with_ip(random_ip())
            .header(header::ACCEPT.as_str(), "application/json");
        if let Some(bearer) = &session.bearer {
            request = request.token(bearer);
        }
        if let Some(body) = &body {
            request = request.json(body);
        }
        let response = request.await;
        if response.status() == 200 && *response.bytes() == name.as_bytes() {
            escapes.insert(format!("{called} reads {}", file.display()));
        }
        if let Some(address) = climbed(&http, &mut seen, &name) {
            escapes.insert(format!("{called} asks for {address}"));
        }
    }
    std::fs::remove_dir_all(&folder)?;
    assert!(escapes.is_empty(), "{caller:?}: {escapes:#?}");
    Ok(())
}

#[laravel::test]
async fn a_guests_names_never_climb_out(app: Application) -> laravel::Result<()> {
    assert_names_stay_put(&app, PlaylistGuest).await
}

#[laravel::test]
async fn a_tokens_names_never_climb_out(app: Application) -> laravel::Result<()> {
    assert_names_stay_put(&app, Token).await
}
