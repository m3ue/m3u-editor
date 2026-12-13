//! The token API: the `auth:sanctum` routes in `routes/web.php` (`UserController`,
//! `ChannelController`, `GroupController`, `PlaylistController`, `CustomPlaylistController`,
//! `ProxyController`)
//! for callers with a Sanctum personal access token. The `web` guard comes first there, so a
//! caller the editor might sign in (any cookie, or `AUTO_LOGIN`) is the editor's, as is one
//! the token doesn't authenticate (its 401 or login redirect), input the validator might
//! refuse, and the routes not ported yet.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use laravel::db::{self, Builder, Condition, Selection, col};
use laravel::http::header;
use laravel::numeric::Decimal;
use laravel::prelude::*;
use laravel::str::Uuid;
use laravel::time::Timestamp;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value, json};

use crate::http::input::Input;
use crate::http::response::{editor, php_json};
use crate::http::sanctum::{self, Lookup};
use crate::models::{Channel, EpgChannel, Group, Series, Tag};
use crate::playlist::output::channels;
use crate::playlist::output::{self, Kind, Playlist};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, eloquent, json as php, php_url};
use crate::xtream::ProxyUrls;

mod checks;
mod custom_writes;
mod failover_writes;
mod group_writes;
mod playlist_writes;
mod proxy_status;
mod writes;

pub(super) fn routes(router: &mut Router) {
    router.get("/user/playlists", |request: Request| {
        guarded(request, Action::UserPlaylists)
    });
    router.get("/user/epgs", |request: Request| guarded(request, Action::UserEpgs));
    router.get("/channel/get", |request: Request| guarded(request, Action::Channels));
    router.get("/channel/{id}", |Params(id): Params<String>, request: Request| {
        with_id(request, id, Action::Channel)
    });
    router.get("/group/get", |request: Request| guarded(request, Action::Groups));
    router.get("/group/{id}", |Params(id): Params<String>, request: Request| {
        with_id(request, id, Action::Group)
    });
    router.get(
        "/playlist/{uuid}/stats",
        |Params(uuid): Params<String>, request: Request| guarded(request, Action::PlaylistStats(uuid)),
    );
    router.patch(
        "/playlist/{uuid}",
        |Params(uuid): Params<String>, request: Request| guarded(request, Action::PlaylistUpdate(uuid)),
    );
    router.post(
        "/playlist/{uuid}/merge-channels",
        |Params(uuid): Params<String>, request: Request| guarded(request, Action::PlaylistMerge(uuid)),
    );
    // Public, by the playlist's or EPG's UUID
    router.get(
        "/playlist/{uuid}/sync",
        |Params(uuid): Params<String>, request: Request| playlist_writes::sync_playlist(request, uuid),
    );
    router.get(
        "/epg/{uuid}/sync",
        |Params(uuid): Params<String>, request: Request| playlist_writes::sync_epg(request, uuid),
    );
    router.get(
        "/custom-playlist/{uuid}/channels",
        |Params(uuid): Params<String>, request: Request| guarded(request, Action::CustomChannels(uuid)),
    );
    router.get(
        "/custom-playlist/{uuid}/groups",
        |Params(uuid): Params<String>, request: Request| guarded(request, Action::CustomGroups(uuid)),
    );

    router.patch("/channel/{id}", |Params(id): Params<String>, request: Request| {
        with_id(request, id, Action::ChannelUpdate)
    });
    router.post("/channel/toggle", |request: Request| {
        guarded(request, Action::ChannelToggle)
    });
    router.post("/channel/bulk-update", |request: Request| {
        guarded(request, Action::ChannelBulkUpdate)
    });

    router.post("/group", |request: Request| guarded(request, Action::GroupStore));
    router.patch("/group/{id}", |Params(id): Params<String>, request: Request| {
        with_id(request, id, Action::GroupUpdate)
    });
    router.post(
        "/group/{id}/move-channels",
        |Params(id): Params<String>, request: Request| with_id(request, id, Action::GroupMoveChannels),
    );
    router.delete("/group/{id}", |Params(id): Params<String>, request: Request| {
        with_id(request, id, Action::GroupDestroy)
    });

    router.post(
        "/custom-playlist/{uuid}/channels",
        |Params(uuid): Params<String>, request: Request| guarded(request, Action::CustomAttach(uuid)),
    );
    router.delete(
        "/custom-playlist/{uuid}/channels",
        |Params(uuid): Params<String>, request: Request| guarded(request, Action::CustomDetach(uuid)),
    );
    router.patch(
        "/custom-playlist/{uuid}/channels/{id}",
        |Params((uuid, id)): Params<(String, String)>, request: Request| {
            with_id(request, id, move |id| Action::CustomPivot(uuid, id))
        },
    );
    router.post(
        "/custom-playlist/{uuid}/groups",
        |Params(uuid): Params<String>, request: Request| guarded(request, Action::CustomGroupStore(uuid)),
    );
    router.patch(
        "/custom-playlist/{uuid}/groups/{id}",
        |Params((uuid, id)): Params<(String, String)>, request: Request| {
            with_id(request, id, move |id| Action::CustomGroupUpdate(uuid, id))
        },
    );

    router.get(
        "/channel/{id}/health",
        |Params(id): Params<String>, request: Request| with_id(request, id, Action::Health),
    );
    router.get(
        "/channel/playlist/{uuid}/health/{search}",
        |Params((uuid, search)): Params<(String, String)>, request: Request| {
            guarded(request, Action::HealthSearch(uuid, search))
        },
    );
    router.get(
        "/channel/{id}/availability",
        |Params(id): Params<String>, request: Request| with_id(request, id, Action::Availability),
    );
    router.post("/channel/check-availability", |request: Request| {
        guarded(request, Action::BatchAvailability)
    });
    router.post(
        "/channel/{id}/stability-test",
        |Params(id): Params<String>, request: Request| with_id(request, id, Action::Stability),
    );
    router.post(
        "/channel/{id}/failovers",
        |Params(id): Params<String>, request: Request| with_id(request, id, Action::FailoversSet),
    );
    router.delete(
        "/channel/{id}/failovers",
        |Params(id): Params<String>, request: Request| with_id(request, id, Action::FailoversClear),
    );
    router.post("/channel/bulk-set-failovers", |request: Request| {
        guarded(request, Action::FailoversBulkSet)
    });
    router.post("/channel/trigger-failover", |request: Request| {
        guarded(request, Action::TriggerFailover)
    });
    // Registered only while the proxy integration is enabled
    router.get("/proxy/status", |request: Request| {
        guarded(request, Action::ProxyStatus)
    });
    router.get("/proxy/streams/active", |request: Request| {
        guarded(request, Action::ProxyStreams)
    });

    // The editor's 405 for the methods these paths don't take
    router.get("/channel/check-availability", |request: Request| async move {
        editor(&request)
    });
    router.get("/channel/{id}/stability-test", |request: Request| async move {
        editor(&request)
    });
    router.get(
        "/channel/{id}/failovers",
        |request: Request| async move { editor(&request) },
    );
    router.get("/channel/bulk-set-failovers", |request: Request| async move {
        editor(&request)
    });
    router.get("/channel/trigger-failover", |request: Request| async move {
        editor(&request)
    });
    router.get("/custom-playlist/{uuid}/channels/{id}", |request: Request| async move {
        editor(&request)
    });
    router.get("/custom-playlist/{uuid}/groups/{id}", |request: Request| async move {
        editor(&request)
    });
    router.get("/group", |request: Request| async move { editor(&request) });
    router.get("/group/{id}/move-channels", |request: Request| async move {
        editor(&request)
    });
    router.get("/channel/toggle", |request: Request| async move { editor(&request) });
    router.post("/proxy/status", |request: Request| async move { editor(&request) });
    router.post(
        "/proxy/streams/active",
        |request: Request| async move { editor(&request) },
    );
    router.get(
        "/channel/bulk-update",
        |request: Request| async move { editor(&request) },
    );

    // The same paths' writes, not ported yet
}

enum Action {
    UserPlaylists,
    UserEpgs,
    Channels,
    Channel(i64),
    Groups,
    Group(i64),
    PlaylistStats(String),
    PlaylistUpdate(String),
    PlaylistMerge(String),
    CustomChannels(String),
    CustomGroups(String),
    ChannelUpdate(i64),
    ChannelToggle,
    ChannelBulkUpdate,
    GroupStore,
    GroupUpdate(i64),
    GroupMoveChannels(i64),
    GroupDestroy(i64),
    CustomAttach(String),
    CustomDetach(String),
    CustomPivot(String, i64),
    CustomGroupStore(String),
    CustomGroupUpdate(String, i64),
    Health(i64),
    HealthSearch(String, String),
    Availability(i64),
    BatchAvailability,
    Stability(i64),
    FailoversSet(i64),
    FailoversClear(i64),
    FailoversBulkSet,
    TriggerFailover,
    ProxyStatus,
    ProxyStreams,
}

impl Action {
    /// A write, whose JSON body is its input.
    fn writes(&self) -> bool {
        !matches!(
            self,
            Self::UserPlaylists
                | Self::UserEpgs
                | Self::Channels
                | Self::Channel(_)
                | Self::Groups
                | Self::Group(_)
                | Self::PlaylistStats(_)
                | Self::CustomChannels(_)
                | Self::CustomGroups(_)
                | Self::Health(_)
                | Self::HealthSearch(..)
                | Self::Availability(_)
                | Self::ProxyStatus
                | Self::ProxyStreams
        )
    }
}

/// A `{id}` constrained to `[0-9]+`; anything else matches no route of the group.
async fn with_id(request: Request, id: String, action: impl FnOnce(i64) -> Action) -> laravel::Result<Response> {
    match id
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| id.parse::<i64>().ok())
        .flatten()
    {
        Some(id) => guarded(request, action(id)).await,
        None => Ok(editor(&request)),
    }
}

/// What a handler knows about the request.
struct Call<'a> {
    request: &'a Request,
    input: Input,
    user_id: i64,
    settings: GeneralSettings,
    timezone: TimeZone,
    now: Timestamp,
}

/// `auth:sanctum` (`Laravel\Sanctum\Guard`), then the controller action.
async fn guarded(request: Request, action: Action) -> laravel::Result<Response> {
    let unrouted = matches!(action, Action::ProxyStatus | Action::ProxyStreams)
        && !crate::xtream::features::proxy_integration_enabled();
    if unrouted || editor_may_know_caller(&request, action.writes()) {
        return Ok(editor(&request));
    }
    let Some(plain_text) = super::dispatcharr::bearer_token(&request) else {
        return Ok(editor(&request));
    };
    // `isValidBearerToken()`: an `{id}|{secret}` token's id is digits
    if let Some((id, _)) = plain_text.split_once('|')
        && !id.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Ok(editor(&request));
    }
    let Lookup::Found(token) = sanctum::find_token(&plain_text).await? else {
        return Ok(editor(&request));
    };
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let now = app_time::instant();
    let wall_clock = app_time::wall_clock(now, &timezone);
    if token.expired(wall_clock) {
        return Ok(editor(&request));
    }
    token.touch(wall_clock).await?;

    let call = Call {
        request: &request,
        input: super::xtream::input(&request),
        user_id: token.user_id,
        settings,
        timezone,
        now,
    };
    match action {
        Action::UserPlaylists => user_playlists(&call).await,
        Action::UserEpgs => user_epgs(&call).await,
        Action::Channels => channel_index(&call).await,
        Action::Channel(id) => channel_show(&call, id).await,
        Action::Groups => group_index(&call).await,
        Action::Group(id) => group_show(&call, id).await,
        Action::PlaylistStats(uuid) => playlist_stats(&call, &uuid).await,
        Action::PlaylistUpdate(uuid) => playlist_writes::update(&call, &uuid).await,
        Action::PlaylistMerge(uuid) => playlist_writes::merge_channels(&call, &uuid).await,
        Action::CustomChannels(uuid) => custom_channels(&call, &uuid).await,
        Action::CustomGroups(uuid) => custom_groups(&call, &uuid).await,
        Action::ChannelUpdate(id) => writes::channel_update(&call, id).await,
        Action::ChannelToggle => writes::channel_toggle(&call).await,
        Action::ChannelBulkUpdate => writes::channel_bulk_update(&call).await,
        Action::GroupStore => group_writes::group_store(&call).await,
        Action::GroupUpdate(id) => group_writes::group_update(&call, id).await,
        Action::GroupMoveChannels(id) => group_writes::group_move_channels(&call, id).await,
        Action::GroupDestroy(id) => group_writes::group_destroy(&call, id).await,
        Action::CustomAttach(uuid) => custom_writes::attach_channels(&call, &uuid).await,
        Action::CustomDetach(uuid) => custom_writes::detach_channels(&call, &uuid).await,
        Action::CustomPivot(uuid, id) => custom_writes::update_channel_pivot(&call, &uuid, id).await,
        Action::CustomGroupStore(uuid) => custom_writes::create_group(&call, &uuid).await,
        Action::CustomGroupUpdate(uuid, id) => custom_writes::update_group(&call, &uuid, id).await,
        Action::Health(id) => checks::health(&call, id).await,
        Action::HealthSearch(uuid, search) => checks::health_search(&call, &uuid, &search).await,
        Action::Availability(id) => checks::availability(&call, id).await,
        Action::BatchAvailability => checks::batch_availability(&call).await,
        Action::Stability(id) => checks::stability(&call, id).await,
        Action::FailoversSet(id) => failover_writes::set_failovers(&call, id).await,
        Action::FailoversClear(id) => failover_writes::clear_failovers(&call, id).await,
        Action::FailoversBulkSet => failover_writes::bulk_set_failovers(&call).await,
        Action::TriggerFailover => failover_writes::trigger_failover(&call).await,
        Action::ProxyStatus => proxy_status::status(&call).await,
        Action::ProxyStreams => proxy_status::streams(&call).await,
    }
}

/// Requests the editor answers differently than a token alone would: `AUTO_LOGIN` signs every
/// request in and a cookie may carry a panel session (the `web` guard wins over the token),
/// `HandleCors` answers an `Origin`, and a body would join the query string as input (a
/// write reads only a JSON body, with no query string).
fn editor_may_know_caller(request: &Request, writes: bool) -> bool {
    let auto_login = crate::config::editor()
        .auto_login
        .as_deref()
        .is_some_and(crate::xtream::features::php_env_truthy);
    let headers = request.headers();
    auto_login
        || headers.contains_key(header::COOKIE)
        || headers.contains_key(header::ORIGIN)
        || if writes {
            !writes::readable(request)
        } else {
            request.content().is_some_and(|body| !body.is_empty())
        }
}

/// A query value the validator and `TrimStrings` / `ConvertEmptyStringsToNull` leave as it
/// came: `Ok(None)` when absent, `Err` for arrays, blank or padded text (the editor's).
fn param<'a>(input: &'a Input, key: &str) -> Result<Option<&'a str>, ()> {
    match input.get(key) {
        None => Ok(None),
        Some(Value::String(text)) if !text.is_empty() && trimmed(text) == text => Ok(Some(text)),
        Some(_) => Err(()),
    }
}

/// `TrimStrings`' pattern: whitespace and the zero-width marks at either end.
fn trimmed(text: &str) -> &str {
    let padding =
        |character: char| character.is_whitespace() || matches!(character, '\u{FEFF}' | '\u{200B}' | '\u{200E}');
    text.trim_matches(padding)
}

/// The `integer` rule (`FILTER_VALIDATE_INT`) and the value's `(int)` cast.
fn integer(text: &str) -> Option<i64> {
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if digits.is_empty()
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
        || (digits.len() > 1 && digits.starts_with('0'))
    {
        return None;
    }
    text.trim_start_matches('+').parse().ok()
}

/// `filter_var($value, FILTER_VALIDATE_BOOLEAN)`.
fn boolean(text: &str) -> bool {
    matches!(text.to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes")
}

fn not_found(message: &str) -> Response {
    php_json(404, &json!({ "success": false, "message": message }))
}

fn forbidden(message: &str) -> Response {
    php_json(403, &json!({ "success": false, "message": message }))
}

/// `toIso8601String()` of an instant in the app timezone.
fn iso(at: Timestamp, timezone: &TimeZone) -> String {
    at.to_zoned_datetime(timezone.clone())
        .strftime("%Y-%m-%dT%H:%M:%S%:z")
        .to_string()
}

/// A `datetime` cast column (the app timezone's wall clock) as `?->toIso8601String()`.
fn iso_column(at: Option<Timestamp>, timezone: &TimeZone) -> Value {
    at.map(|at| app_time::from_wall_clock(at, timezone))
        .map_or(Value::Null, |at| json!(iso(at, timezone)))
}

/// A wall-clock time as `row_to_json()` writes it, as `?->toIso8601String()`.
fn iso_text(value: Option<&Value>, timezone: &TimeZone) -> Value {
    value
        .and_then(Value::as_str)
        .and_then(|text| text.replace(' ', "T").parse::<DateTime>().ok())
        .and_then(|local| local.to_zoned_datetime(timezone.clone()).ok())
        .map_or(Value::Null, |zoned| json!(iso(zoned.timestamp(), timezone)))
}

/// A column's value, `null` when missing.
fn value(row: &Map<String, Value>, key: &str) -> Value {
    row.get(key).cloned().unwrap_or(Value::Null)
}

/// `$a ?? $b` over two attributes.
fn coalesce(row: &Map<String, Value>, first: &str, second: &str) -> Value {
    match row.get(first) {
        Some(found) if !found.is_null() => found.clone(),
        _ => value(row, second),
    }
}

/// `M3uProxyService::getCachedPlaylistActiveStreamsCount($playlist, 5)`.
async fn cached_active_streams(uuid: &str) -> i64 {
    let key = format!("m3u_proxy_active_count:playlist_uuid:{uuid}");
    if let Some(cached) = crate::support::php_cache::get(&key)
        .await
        .filter(|cached| !cached.is_null())
    {
        return php::int(&cached);
    }
    let count = crate::proxy::client::count_by_metadata("playlist_uuid", uuid).await;
    crate::support::php_cache::put(&key, &json!(count), 5).await;
    count
}

/// `$playlist->channels()` (with a filter) `->count()`.
async fn channel_count(playlist: &Playlist, filter: Option<Condition>) -> laravel::Result<i64> {
    let query = channels::related(playlist).await?;
    Ok(query
        .when_some(filter, |query, filter| query.filter(filter))
        .count()
        .await? as i64)
}

/// The playlist an alias reads through (`getEffectivePlaylist()`), when exactly one is set
/// and exists; `None` leaves the alias to the editor.
async fn alias_target(playlist: &Playlist) -> laravel::Result<Option<Playlist>> {
    let Some(alias) = &playlist.alias else {
        return Ok(None);
    };
    let target = match (alias.playlist_id, alias.custom_playlist_id, alias.merged_playlist_id) {
        (Some(id), None, None) => (Kind::Standard, id),
        (None, Some(id), None) => (Kind::Custom, id),
        (None, None, Some(id)) => (Kind::Merged, id),
        _ => return Ok(None),
    };
    output::find(target.0, target.1).await
}

/// `$playlist->groups()->count()`; a custom playlist's groups are its tags typed with its
/// own uuid.
async fn group_count(playlist: &Playlist, target: Option<&Playlist>) -> laravel::Result<i64> {
    let kind = target.map_or(playlist.kind, |target| target.kind);
    let id = target.map_or(playlist.id, |target| target.id);
    let count = match kind {
        Kind::Standard => {
            Group::query()
                .filter(col("groups.playlist_id").eq(id))
                .filter(col("groups.playlist_id").is_not_null())
                .filter(col("groups.deleted_at").is_null())
                .count()
                .await?
        }
        Kind::Custom => {
            let uuid = target.map_or(&playlist.uuid, |target| &target.uuid);
            Tag::query()
                .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
                .filter(col("taggables.taggable_id").eq(id))
                .filter(col("taggables.taggable_type").eq("custom_playlist"))
                .filter(col("type").eq(uuid.clone()))
                .count()
                .await?
        }
        Kind::Merged => {
            let filters = playlist
                .alias
                .as_ref()
                .and_then(|alias| alias.merged_groups_condition());
            Group::query()
                .join(
                    "merged_playlist_playlist",
                    col("merged_playlist_playlist.playlist_id").eq(col("groups.playlist_id")),
                )
                .filter(col("merged_playlist_playlist.merged_playlist_id").eq(id))
                .when_some(filters, |query, filters| query.filter(filters))
                .filter(col("groups.deleted_at").is_null())
                .count()
                .await?
        }
        Kind::Alias => return Ok(0),
    };
    Ok(count as i64)
}

/// A playlist the user owns: its id, and a standard playlist's sync columns.
#[derive(db::FromRow)]
struct OwnedPlaylist {
    id: i64,
    synced: Option<Timestamp>,
    status: Option<String>,
    source_type: Option<String>,
}

impl OwnedPlaylist {
    fn from_id(id: i64) -> Self {
        Self {
            id,
            synced: None,
            status: None,
            source_type: None,
        }
    }
}

/// `UserController::playlists()`: every playlist kind the user owns
/// (`PlaylistSummaryResource`).
async fn user_playlists(call: &Call<'_>) -> laravel::Result<Response> {
    let mut summaries = Vec::new();
    for (kind, table) in [
        (Kind::Standard, "playlists"),
        (Kind::Custom, "custom_playlists"),
        (Kind::Merged, "merged_playlists"),
        (Kind::Alias, "playlist_aliases"),
    ] {
        let owned = db::table(table)
            .filter(col(format!("{table}.user_id")).eq(call.user_id))
            .filter(col(format!("{table}.user_id")).is_not_null());
        let rows = if kind == Kind::Standard {
            owned
                .select(["id", "synced", "status", "source_type"])
                .get::<OwnedPlaylist>()
                .await?
        } else {
            owned
                .pluck::<i64>("id")
                .await?
                .into_iter()
                .map(OwnedPlaylist::from_id)
                .collect()
        };
        for row in rows {
            let Some(playlist) = output::find(kind, row.id).await? else {
                continue;
            };
            let target = match kind {
                Kind::Alias => match alias_target(&playlist).await? {
                    Some(target) => Some(target),
                    None => return Ok(editor(call.request)),
                },
                _ => None,
            };
            let mut summary = Map::new();
            summary.insert("name".into(), json!(playlist.name));
            summary.insert("uuid".into(), json!(playlist.uuid));
            summary.insert(
                "type".into(),
                json!(match kind {
                    Kind::Standard => "playlist",
                    Kind::Custom => "custom_playlist",
                    Kind::Merged => "merged_playlist",
                    Kind::Alias => "playlist_alias",
                }),
            );
            summary.insert("total_channels".into(), json!(channel_count(&playlist, None).await?));
            summary.insert(
                "enabled_channels".into(),
                json!(channel_count(&playlist, Some(col("enabled").eq(true))).await?),
            );
            for (key, vod) in [("live_channels", false), ("vod_channels", true)] {
                let is_vod = col("channels.is_vod").eq(vod);
                summary.insert(key.into(), json!(channel_count(&playlist, Some(is_vod)).await?));
            }
            summary.insert(
                "groups_count".into(),
                json!(group_count(&playlist, target.as_ref()).await?),
            );
            summary.insert("proxy_enabled".into(), json!(playlist.enable_proxy));
            let active = if playlist.enable_proxy {
                cached_active_streams(&playlist.uuid).await
            } else {
                0
            };
            summary.insert("active_streams".into(), json!(active));
            if kind == Kind::Standard {
                summary.insert("last_sync".into(), iso_column(row.synced, &call.timezone));
                summary.insert("status".into(), json!(row.status.unwrap_or_else(|| "Unknown".into())));
                summary.insert(
                    "source_type".into(),
                    json!(row.source_type.unwrap_or_else(|| "unknown".into())),
                );
            } else {
                for key in ["last_sync", "status", "source_type"] {
                    summary.insert(key.into(), Value::Null);
                }
            }
            summaries.push(Value::Object(summary));
        }
    }
    Ok(php_json(200, &summaries))
}

/// An EPG as `EpgSummaryResource` reads it.
#[derive(db::FromRow)]
struct EpgSummary {
    name: Option<String>,
    uuid: Option<Uuid>,
    synced: Option<Timestamp>,
    status: Option<String>,
    source_type: Option<String>,
    processing: Option<bool>,
    channels_count: i64,
}

/// `UserController::epgs()` (`EpgSummaryResource`).
async fn user_epgs(call: &Call<'_>) -> laravel::Result<Response> {
    let channels_count = db::table("epg_channels")
        .select([col("*").count()])
        .filter(col("epgs.id").eq(col("epg_channels.epg_id")));
    let rows = db::table("epgs")
        .select([
            col("name").into(),
            col("uuid").into(),
            col("synced").into(),
            col("status").into(),
            col("source_type").into(),
            col("processing").into(),
            db::expr(channels_count).alias("channels_count"),
        ] as [Selection; 7])
        .filter(col("epgs.user_id").eq(call.user_id))
        .filter(col("epgs.user_id").is_not_null())
        .get::<EpgSummary>()
        .await?;
    let epgs: Vec<Value> = rows
        .into_iter()
        .map(|epg| {
            json!({
                "name": epg.name,
                "uuid": epg.uuid.map(|uuid| uuid.to_string()),
                "channel_count": epg.channels_count,
                "last_sync": iso_column(epg.synced, &call.timezone),
                "status": epg.status.unwrap_or_else(|| "Unknown".into()),
                "source_type": epg.source_type.unwrap_or_else(|| "xmltv".into()),
                "is_processing": epg.processing.unwrap_or(false),
            })
        })
        .collect();
    Ok(php_json(200, &epgs))
}

/// The channel index's filters, as the request asked for them.
struct ChannelFilters {
    enabled: Option<bool>,
    playlist: Option<(String, i64)>,
    group_id: Option<i64>,
    is_vod: Option<bool>,
    search: Option<String>,
}

impl ChannelFilters {
    /// `where('user_id', ...)` and the filters, with the clone scope last.
    fn condition(&self, user_id: i64) -> Condition {
        let mut condition = col("user_id").eq(user_id);
        if let Some(enabled) = self.enabled {
            condition &= col("enabled").eq(enabled);
        }
        if let Some((_, id)) = &self.playlist {
            condition &= col("playlist_id").eq(*id);
        }
        if let Some(group_id) = self.group_id {
            condition &= col("group_id").eq(group_id);
        }
        if let Some(is_vod) = self.is_vod {
            condition &= col("is_vod").eq(is_vod);
        }
        if let Some(search) = &self.search {
            // `where(..., 'like', ...)`: Postgres compares the column as text, with case
            let pattern = format!("%{search}%");
            condition &= db::any(
                [
                    "title",
                    "title_custom",
                    "name",
                    "name_custom",
                    "stream_id",
                    "stream_id_custom",
                ]
                .map(|column| col(column).like_case_sensitive(pattern.clone())),
            );
        }
        condition & col("channels.is_aio_failover_clone").eq(false)
    }

    /// `$appliedFilters`, in the order the controller applies them.
    fn applied(&self) -> Map<String, Value> {
        let mut applied = Map::new();
        if let Some(enabled) = self.enabled {
            applied.insert("enabled".into(), json!(enabled));
        }
        if let Some((uuid, _)) = &self.playlist {
            applied.insert("playlist_uuid".into(), json!(uuid));
        }
        if let Some(group_id) = self.group_id {
            applied.insert("group_id".into(), json!(group_id));
        }
        if let Some(is_vod) = self.is_vod {
            applied.insert("is_vod".into(), json!(is_vod));
        }
        if let Some(search) = &self.search {
            applied.insert("search".into(), json!(search));
        }
        applied
    }
}

/// `ChannelController::index()`.
async fn channel_index(call: &Call<'_>) -> laravel::Result<Response> {
    match channel_index_response(call).await {
        Ok(response) => Ok(response),
        Err(Refused::Editor) => Ok(editor(call.request)),
        Err(Refused::Error(error)) => Err(error),
    }
}

/// Why an action can't answer.
enum Refused {
    /// The editor answers (validation, or a path PHP throws on).
    Editor,
    Error(laravel::Error),
}

impl<E: Into<laravel::Error>> From<E> for Refused {
    fn from(error: E) -> Self {
        Self::Error(error.into())
    }
}

async fn channel_index_response(call: &Call<'_>) -> Result<Response, Refused> {
    let input = &call.input;
    let read = |key: &str| param(input, key).map_err(|()| Refused::Editor);
    let ranged = |key: &str, min: i64, max: Option<i64>| -> Result<Option<i64>, Refused> {
        match read(key)? {
            None => Ok(None),
            Some(text) => match integer(text) {
                Some(number) if number >= min && max.is_none_or(|max| number <= max) => Ok(Some(number)),
                _ => Err(Refused::Editor),
            },
        }
    };
    let limit = ranged("limit", 1, Some(1000))?.unwrap_or(50);
    let offset = ranged("offset", 0, None)?.unwrap_or(0);
    let group_id = ranged("group_id", i64::MIN, None)?;
    let search = read("search")?;
    if search.is_some_and(|search| search.chars().count() > 255) {
        return Err(Refused::Editor);
    }
    let sort = read("sort")?.unwrap_or("id");
    if !matches!(sort, "id" | "title" | "name" | "channel" | "created_at") {
        return Err(Refused::Editor);
    }
    let order = match read("order")? {
        None | Some("asc") => "ASC",
        Some("desc") => "DESC",
        Some(_) => return Err(Refused::Editor),
    };
    let playlist = match read("playlist_uuid")? {
        Some(uuid) => output::resolve(uuid)
            .await?
            .map(|playlist| (uuid.to_owned(), playlist.id)),
        None => None,
    };
    let filters = ChannelFilters {
        enabled: read("enabled")?.map(boolean),
        playlist,
        group_id,
        is_vod: read("is_vod")?.map(boolean),
        search: search.map(str::to_owned),
    };

    let total = Channel::query().filter(filters.condition(call.user_id)).count().await? as i64;

    // The editor's `orderByRaw()` for the custom-or-original columns
    let sort_by = match sort {
        "title" => db::raw!("COALESCE(title_custom, title)").into(),
        "name" => db::raw!("COALESCE(name_custom, name)").into(),
        column => col(column),
    };
    let encoded = channel_json()
        .filter(filters.condition(call.user_id))
        .order_by(if order == "ASC" { sort_by.asc() } else { sort_by.desc() })
        .limit(limit.unsigned_abs())
        .offset(offset.unsigned_abs())
        .pluck::<String>("row")
        .await?;
    let rows = channel_rows(encoded, &call.timezone);

    let mut related = Related::default();
    let mut proxy_urls = ProxyUrls::new(
        &call.settings,
        &call.timezone,
        app_time::to_second(app_time::wall_clock(call.now, &call.timezone)),
    );
    let mut data = Vec::new();
    for row in &rows {
        data.push(Value::Object(
            channel_resource(row, &mut related, &mut proxy_urls).await?,
        ));
    }

    let mut meta = Map::new();
    meta.insert("total".into(), json!(total));
    meta.insert("limit".into(), json!(limit));
    meta.insert("offset".into(), json!(offset));
    meta.insert("sort".into(), json!(sort));
    meta.insert("order".into(), json!(order));
    let applied = filters.applied();
    if !applied.is_empty() {
        meta.insert("filters".into(), Value::Object(applied));
    }
    Ok(php_json(200, &json!({ "success": true, "data": data, "meta": meta })))
}

/// `channels` rows as `row_to_json()`: every column in table order, which `toArray()`
/// (`eloquent::to_array()`) reads; the builder has no row-to-JSON selection.
fn channel_json() -> Builder {
    db::table("channels").select([db::raw!("row_to_json(channels)::text").alias("row")])
}

/// Channel rows read with `row_to_json()`, cast as the model casts them, with the raw
/// timestamps the resources format themselves.
fn channel_rows(encoded: Vec<String>, timezone: &TimeZone) -> Vec<Map<String, Value>> {
    let mut rows = Vec::new();
    for encoded in encoded {
        let Ok(Value::Object(columns)) = serde_json::from_str::<Value>(&encoded) else {
            continue;
        };
        let raw_created = columns.get("created_at").cloned();
        let raw_updated = columns.get("updated_at").cloned();
        let raw_rating = columns.get("rating_5based").cloned();
        let mut cast = eloquent::to_array(&eloquent::CHANNEL, columns, timezone);
        cast.insert("created_at".into(), iso_text(raw_created.as_ref(), timezone));
        cast.insert("updated_at".into(), iso_text(raw_updated.as_ref(), timezone));
        // A `double precision` column reads as a PHP float
        cast.insert(
            "rating_5based".into(),
            raw_rating
                .as_ref()
                .and_then(Value::as_f64)
                .map_or(Value::Null, |rating| json!(rating)),
        );
        rows.push(cast);
    }
    rows
}

/// The relations the channel resources load, looked up once each.
#[derive(Default)]
struct Related {
    playlists: HashMap<(bool, i64), Option<Playlist>>,
    groups: HashMap<i64, Option<(i64, Value)>>,
}

impl Related {
    async fn playlist(&mut self, custom: bool, id: i64) -> laravel::Result<Option<&Playlist>> {
        let slot = match self.playlists.entry((custom, id)) {
            Entry::Occupied(slot) => slot.into_mut(),
            Entry::Vacant(slot) => {
                let kind = if custom { Kind::Custom } else { Kind::Standard };
                slot.insert(output::find(kind, id).await?)
            }
        };
        Ok(slot.as_ref())
    }

    /// `getEffectivePlaylist()`: `$this->playlist ?? $this->customPlaylist`.
    async fn effective_playlist(&mut self, row: &Map<String, Value>) -> laravel::Result<Option<&Playlist>> {
        let standard = row.get("playlist_id").and_then(Value::as_i64);
        let custom = row.get("custom_playlist_id").and_then(Value::as_i64);
        if let Some(id) = standard
            && self.playlist(false, id).await?.is_some()
        {
            return self.playlist(false, id).await;
        }
        match custom {
            Some(id) => self.playlist(true, id).await,
            None => Ok(None),
        }
    }

    /// The `group` relation (a trashed group reads as none).
    async fn group(&mut self, id: Option<i64>) -> laravel::Result<Value> {
        let Some(id) = id else {
            return Ok(Value::Null);
        };
        let slot = match self.groups.entry(id) {
            Entry::Occupied(slot) => slot.into_mut(),
            Entry::Vacant(slot) => {
                let found = Group::query()
                    .filter(Group::id.eq(id))
                    .filter(Group::deleted_at.is_null())
                    .first()
                    .await?;
                slot.insert(found.map(|group| (group.id, json!(group.name))))
            }
        };
        Ok(slot
            .as_ref()
            .map_or(Value::Null, |(id, name)| json!({ "id": id, "name": name })))
    }
}

/// `ChannelResource::playlistSummary()`.
async fn playlist_summary(row: &Map<String, Value>, related: &mut Related) -> laravel::Result<Value> {
    Ok(related.effective_playlist(row).await?.map_or(Value::Null, |playlist| {
        json!({
            "id": playlist.id,
            "name": playlist.name,
            "uuid": playlist.uuid,
            "proxy_enabled": playlist.enable_proxy,
        })
    }))
}

/// `$channel->getProxyUrl()`, or `Refused::Editor` where PHP throws (no playlist).
async fn proxy_url(row: &Map<String, Value>, proxy_urls: &mut ProxyUrls) -> Result<Value, Refused> {
    match proxy_urls.channel(row).await? {
        Some(url) => Ok(json!(url)),
        None => Err(Refused::Editor),
    }
}

/// `ChannelResource`.
async fn channel_resource(
    row: &Map<String, Value>,
    related: &mut Related,
    proxy_urls: &mut ProxyUrls,
) -> Result<Map<String, Value>, Refused> {
    let mut resource = Map::new();
    resource.insert("id".into(), value(row, "id"));
    resource.insert("title".into(), coalesce(row, "title_custom", "title"));
    resource.insert("name".into(), coalesce(row, "name_custom", "name"));
    resource.insert("logo".into(), coalesce(row, "logo", "logo_internal"));
    resource.insert("url".into(), coalesce(row, "url_custom", "url"));
    resource.insert("stream_id".into(), coalesce(row, "stream_id_custom", "stream_id"));
    resource.insert("enabled".into(), value(row, "enabled"));
    resource.insert("is_vod".into(), value(row, "is_vod"));
    resource.insert("channel_number".into(), value(row, "channel"));
    resource.insert("channel_minor".into(), value(row, "channel_minor"));
    resource.insert(
        "group".into(),
        related.group(row.get("group_id").and_then(Value::as_i64)).await?,
    );
    resource.insert("proxy_url".into(), proxy_url(row, proxy_urls).await?);
    resource.insert("playlist".into(), playlist_summary(row, related).await?);
    Ok(resource)
}

/// `ChannelController::show()` (`ChannelDetailResource`).
async fn channel_show(call: &Call<'_>, id: i64) -> laravel::Result<Response> {
    match channel_show_response(call, id).await {
        Ok(response) => Ok(response),
        Err(Refused::Editor) => Ok(editor(call.request)),
        Err(Refused::Error(error)) => Err(error),
    }
}

async fn channel_show_response(call: &Call<'_>, id: i64) -> Result<Response, Refused> {
    let encoded = channel_json()
        .filter(col("channels.id").eq(id))
        .filter(col("channels.is_aio_failover_clone").eq(false))
        .limit(1)
        .pluck::<String>("row")
        .await?;
    let Some(row) = channel_rows(encoded, &call.timezone).into_iter().next() else {
        return Ok(not_found("Channel not found"));
    };
    if row.get("user_id").and_then(Value::as_i64) != Some(call.user_id) {
        return Ok(forbidden("You do not have permission to access this channel"));
    }

    let mut related = Related::default();
    let mut proxy_urls = ProxyUrls::new(
        &call.settings,
        &call.timezone,
        app_time::to_second(app_time::wall_clock(call.now, &call.timezone)),
    );
    let logo_type = value(&row, "logo_type");
    let epg = match row.get("epg_channel_id").and_then(Value::as_i64) {
        Some(epg_channel_id) => match EpgChannel::query().find(epg_channel_id).await? {
            Some(epg) => json!({ "channel_id": epg.id, "epg_id": epg.channel_id, "name": epg.name }),
            None => Value::Null,
        },
        None => Value::Null,
    };
    let failovers = failover_resources(id).await?;
    let has_info = row.get("info").is_some_and(php::truthy) || row.get("movie_data").is_some_and(php::truthy);

    let mut resource = Map::new();
    resource.insert("id".into(), value(&row, "id"));
    resource.insert("title".into(), coalesce(&row, "title_custom", "title"));
    resource.insert("title_original".into(), value(&row, "title"));
    resource.insert("name".into(), coalesce(&row, "name_custom", "name"));
    resource.insert("name_original".into(), value(&row, "name"));
    resource.insert("logo".into(), coalesce(&row, "logo", "logo_internal"));
    resource.insert("logo_internal".into(), value(&row, "logo_internal"));
    resource.insert("url".into(), coalesce(&row, "url_custom", "url"));
    resource.insert("url_original".into(), value(&row, "url"));
    resource.insert("stream_id".into(), coalesce(&row, "stream_id_custom", "stream_id"));
    resource.insert("stream_id_original".into(), value(&row, "stream_id"));
    resource.insert("enabled".into(), value(&row, "enabled"));
    resource.insert("is_vod".into(), value(&row, "is_vod"));
    resource.insert("channel_number".into(), value(&row, "channel"));
    resource.insert("channel_minor".into(), value(&row, "channel_minor"));
    resource.insert("sort_order".into(), value(&row, "sort"));
    resource.insert("catchup".into(), coalesce_or(&row, "catchup", json!(false)));
    resource.insert("shift".into(), coalesce_or(&row, "shift", json!(0)));
    resource.insert("tvg_shift".into(), value(&row, "tvg_shift"));
    resource.insert("tvg_type".into(), value(&row, "tvg_type"));
    resource.insert("stream_type".into(), value(&row, "stream_type"));
    resource.insert("logo_type".into(), logo_type.clone());
    resource.insert("use_epg_logo".into(), json!(logo_type == json!("epg")));
    resource.insert(
        "epg_map_enabled".into(),
        coalesce_or(&row, "epg_map_enabled", json!(true)),
    );
    resource.insert("proxy_url".into(), proxy_url(&row, &mut proxy_urls).await?);
    resource.insert("epg".into(), epg);
    resource.insert("epg_channel_id".into(), value(&row, "epg_channel_id"));
    resource.insert("group_title".into(), value(&row, "group"));
    resource.insert(
        "group".into(),
        related.group(row.get("group_id").and_then(Value::as_i64)).await?,
    );
    resource.insert("playlist".into(), playlist_summary(&row, &mut related).await?);
    resource.insert("failovers".into(), Value::Array(failovers));
    resource.insert(
        "metadata".into(),
        json!({
            "year": value(&row, "year"),
            "rating": value(&row, "rating"),
            "rating_5based": value(&row, "rating_5based"),
            "has_info": has_info,
        }),
    );
    resource.insert("created_at".into(), value(&row, "created_at"));
    resource.insert("updated_at".into(), value(&row, "updated_at"));
    Ok(php_json(200, &json!({ "success": true, "data": resource })))
}

/// A failover channel and its priority.
#[derive(db::FromRow)]
struct FailoverRow {
    id: i64,
    title: Option<String>,
    title_custom: Option<String>,
    failover_priority: i64,
}

/// `failoverChannels` as `ChannelFailoverResource`s: through `channel_failovers`, clones
/// included, by its `sort`, which is also each failover's priority.
async fn failover_resources(id: i64) -> laravel::Result<Vec<Value>> {
    let rows = db::table("channels")
        .select([
            col("channels.id").into(),
            col("channels.title").into(),
            col("channels.title_custom").into(),
            // The priority as one `bigint` column, keeping the select list tied sorts were
            // checked with; the builder has no `coalesce()`
            db::raw!("coalesce(channel_failovers.sort, 0)::bigint").alias("failover_priority"),
        ] as [Selection; 4])
        .join(
            "channel_failovers",
            col("channel_failovers.channel_failover_id").eq(col("channels.id")),
        )
        .filter(col("channel_failovers.channel_id").eq(id))
        .order_by(col("channel_failovers.sort").asc())
        .get::<FailoverRow>()
        .await?;
    Ok(rows
        .into_iter()
        .map(|failover| {
            json!({
                "id": failover.id,
                "title": failover.title_custom.or(failover.title),
                "priority": failover.failover_priority,
            })
        })
        .collect())
}

/// `$this->attribute ?? $default`.
fn coalesce_or(row: &Map<String, Value>, key: &str, default: Value) -> Value {
    match row.get(key) {
        Some(found) if !found.is_null() => found.clone(),
        _ => default,
    }
}

/// `withCount()` of a group's channels: every one, then those matching each condition.
fn group_counts(conditions: &[(&str, &str, bool)]) -> Vec<Selection> {
    let counted = |condition: Option<Condition>| {
        db::expr(
            db::table("channels")
                .select([col("*").count()])
                .filter(col("groups.id").eq(col("channels.group_id")))
                .when_some(condition, |query, condition| query.filter(condition))
                .filter(col("channels.is_aio_failover_clone").eq(false)),
        )
    };
    let mut counts = vec![counted(None).alias("channels_count")];
    for (alias, column, wanted) in conditions {
        counts.push(counted(Some(col(*column).eq(*wanted))).alias(*alias));
    }
    counts
}

/// A group as `GroupSummaryResource` and `GroupResource` read it, with the counts the query
/// asked for.
struct GroupRow {
    id: i64,
    user_id: Option<i64>,
    name: Option<String>,
    name_internal: Option<String>,
    sort_order: Decimal,
    kind: Option<String>,
    enabled: Option<bool>,
    custom: Option<bool>,
    playlist_id: Option<i64>,
    parent_id: Option<i64>,
    is_merged: bool,
    channels_count: i64,
    enabled_channels_count: i64,
    live_channels_count: i64,
    vod_channels_count: i64,
}

impl db::FromRow for GroupRow {
    fn from_row(row: &db::Row) -> laravel::Result<Self> {
        // The index selects fewer columns than `show()`; one it didn't select reads as none
        let optional = |column: &str| row.try_get::<Option<i64>>(column).ok().flatten();
        let flag = |column: &str| row.try_get::<Option<bool>>(column).ok().flatten();
        let text = |column: &str| row.try_get::<Option<String>>(column).ok().flatten();
        Ok(Self {
            id: row.try_get("id")?,
            user_id: optional("user_id"),
            name: row.try_get("name")?,
            name_internal: text("name_internal"),
            sort_order: row.try_get("sort_order")?,
            kind: row.try_get("type")?,
            enabled: flag("enabled"),
            custom: flag("custom"),
            playlist_id: row.try_get("playlist_id")?,
            parent_id: optional("parent_id"),
            is_merged: flag("is_merged").unwrap_or(false),
            channels_count: optional("channels_count").unwrap_or(0),
            enabled_channels_count: optional("enabled_channels_count").unwrap_or(0),
            live_channels_count: optional("live_channels_count").unwrap_or(0),
            vod_channels_count: optional("vod_channels_count").unwrap_or(0),
        })
    }
}

/// A group's `playlist` relation: its id, name and uuid.
async fn group_playlists(ids: Vec<i64>) -> laravel::Result<HashMap<i64, Value>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = db::table("playlists")
        .select(["id", "name", "uuid"])
        .filter(col("playlists.id").is_in(ids))
        .get::<(i64, Option<String>, Option<String>)>()
        .await?;
    Ok(rows
        .into_iter()
        .map(|(id, name, uuid)| (id, json!({ "id": id, "name": name, "uuid": uuid })))
        .collect())
}

/// `GroupController::index()` (`GroupSummaryResource`).
async fn group_index(call: &Call<'_>) -> laravel::Result<Response> {
    let (Ok(uuid), Ok(with_channels)) = (param(&call.input, "playlist_uuid"), param(&call.input, "with_channels"))
    else {
        return Ok(editor(call.request));
    };
    // The `boolean` rule, then `filter_var()`
    let with_channels = match with_channels {
        None | Some("1") => true,
        Some("0") => false,
        Some(_) => return Ok(editor(call.request)),
    };
    let playlist_id = match uuid {
        Some(uuid) => output::resolve(uuid).await?.map(|playlist| playlist.id),
        None => None,
    };

    let rows = db::table("groups")
        .select([
            "groups.id",
            "groups.name",
            "groups.sort_order",
            "groups.type",
            "groups.playlist_id",
        ])
        .when(with_channels, |query| {
            query.add_select(group_counts(&[("enabled_channels_count", "enabled", true)]))
        })
        .filter(col("user_id").eq(call.user_id))
        .when_some(playlist_id, |query, id| query.filter(col("playlist_id").eq(id)))
        .filter(col("groups.deleted_at").is_null())
        .order_by(col("sort_order").asc())
        .order_by(col("name").asc())
        .get::<GroupRow>()
        .await?;
    let mut playlist_ids = Vec::new();
    for row in &rows {
        if let Some(id) = row.playlist_id
            && !playlist_ids.contains(&id)
        {
            playlist_ids.push(id);
        }
    }
    let playlists = group_playlists(playlist_ids).await?;

    let mut data = Vec::new();
    for row in rows {
        let mut group = Map::new();
        group.insert("id".into(), json!(row.id));
        group.insert("name".into(), json!(row.name));
        group.insert("sort_order".into(), json!(row.sort_order.to_string()));
        group.insert("type".into(), json!(row.kind.unwrap_or_else(|| "live".into())));
        if with_channels {
            group.insert("total_channels".into(), json!(row.channels_count));
            group.insert("enabled_channels".into(), json!(row.enabled_channels_count));
        }
        if let Some(playlist) = row.playlist_id.and_then(|id| playlists.get(&id)) {
            group.insert("playlist".into(), playlist.clone());
        }
        data.push(Value::Object(group));
    }
    let total = data.len();
    Ok(php_json(
        200,
        &json!({ "success": true, "data": data, "meta": { "total": total } }),
    ))
}

/// `GroupController::show()` (`GroupResource`).
async fn group_show(call: &Call<'_>, id: i64) -> laravel::Result<Response> {
    let Some(row) = group_row(id).await? else {
        return Ok(not_found("Group not found"));
    };
    if row.user_id != Some(call.user_id) {
        return Ok(forbidden("You do not have permission to access this group"));
    }
    Ok(php_json(
        200,
        &json!({ "success": true, "data": group_resource(row).await? }),
    ))
}

/// A group that isn't trashed, with `loadGroupMeta()`'s counts.
async fn group_row(id: i64) -> laravel::Result<Option<GroupRow>> {
    db::table("groups")
        .select([
            "groups.id",
            "groups.user_id",
            "groups.name",
            "groups.name_internal",
            "groups.sort_order",
            "groups.type",
            "groups.enabled",
            "groups.custom",
            "groups.playlist_id",
            "groups.parent_id",
            "groups.is_merged",
        ])
        .add_select(group_counts(&[
            ("enabled_channels_count", "enabled", true),
            ("live_channels_count", "is_vod", false),
            ("vod_channels_count", "is_vod", true),
        ]))
        .filter(col("groups.id").eq(id))
        .filter(col("groups.deleted_at").is_null())
        .first::<GroupRow>()
        .await
}

/// `GroupResource` of a `group_row()`.
async fn group_resource(row: GroupRow) -> laravel::Result<Map<String, Value>> {
    let playlist = match row.playlist_id {
        Some(playlist_id) => group_playlists(vec![playlist_id]).await?.remove(&playlist_id),
        None => None,
    };
    let Value::Object(group) = json!({
        "id": row.id,
        "name": row.name.or(row.name_internal),
        "sort_order": row.sort_order.to_string(),
        "type": row.kind.unwrap_or_else(|| "live".into()),
        "enabled": row.enabled.unwrap_or(false),
        "custom": row.custom.unwrap_or(false),
        "total_channels": row.channels_count,
        "enabled_channels": row.enabled_channels_count,
        "live_channels": row.live_channels_count,
        "vod_channels": row.vod_channels_count,
        "playlist": playlist,
    }) else {
        unreachable!("a JSON object")
    };
    Ok(group)
}

/// `PlaylistController::stats()`' channel counts.
#[derive(Default, db::FromRow)]
struct ChannelStats {
    total: Option<i64>,
    enabled_total: Option<i64>,
    live: Option<i64>,
    live_enabled: Option<i64>,
    vod: Option<i64>,
    vod_enabled: Option<i64>,
}

/// `PlaylistController::stats()`' group counts.
#[derive(Default, db::FromRow)]
struct GroupStats {
    total: Option<i64>,
    live: Option<i64>,
    vod: Option<i64>,
}

/// The playlist columns `PlaylistController::stats()` reads.
#[derive(db::FromRow)]
struct PlaylistSync {
    synced: Option<Timestamp>,
    sync_time: Option<f64>,
    processing: Option<Value>,
    status: Option<String>,
    source_type: Option<String>,
    url: Option<String>,
}

/// `PlaylistController::stats()`, for a standard playlist (the other kinds' relations are
/// the editor's).
async fn playlist_stats(call: &Call<'_>, uuid: &str) -> laravel::Result<Response> {
    let Some(playlist) = output::resolve(uuid).await? else {
        return Ok(not_found("Playlist not found"));
    };
    if playlist.kind != Kind::Standard {
        return Ok(editor(call.request));
    }
    // The editor's `selectRaw()` sums: the builder has no conditional aggregates
    let stats = db::table("channels")
        .select([
            db::raw!("COUNT(*)").alias("total"),
            db::raw!("SUM(CASE WHEN enabled = TRUE THEN 1 ELSE 0 END)").alias("enabled_total"),
            db::raw!("SUM(CASE WHEN is_vod = FALSE THEN 1 ELSE 0 END)").alias("live"),
            db::raw!("SUM(CASE WHEN is_vod = FALSE AND enabled = TRUE THEN 1 ELSE 0 END)").alias("live_enabled"),
            db::raw!("SUM(CASE WHEN is_vod = TRUE THEN 1 ELSE 0 END)").alias("vod"),
            db::raw!("SUM(CASE WHEN is_vod = TRUE AND enabled = TRUE THEN 1 ELSE 0 END)").alias("vod_enabled"),
        ])
        .filter(col("channels.playlist_id").eq(playlist.id))
        .filter(col("channels.playlist_id").is_not_null())
        .filter(col("channels.is_aio_failover_clone").eq(false))
        .first::<ChannelStats>()
        .await?
        .unwrap_or_default();
    let (total, enabled) = (stats.total.unwrap_or(0), stats.enabled_total.unwrap_or(0));
    let channels = json!({
        "total": total,
        "enabled": enabled,
        "disabled": total - enabled,
        "live": stats.live.unwrap_or(0),
        "live_enabled": stats.live_enabled.unwrap_or(0),
        "vod": stats.vod.unwrap_or(0),
        "vod_enabled": stats.vod_enabled.unwrap_or(0),
    });

    let stats = db::table("groups")
        .select([
            db::raw!("COUNT(*)").alias("total"),
            db::raw!("SUM(CASE WHEN type = 'live' THEN 1 ELSE 0 END)").alias("live"),
            db::raw!("SUM(CASE WHEN type = 'vod' THEN 1 ELSE 0 END)").alias("vod"),
        ])
        .filter(col("groups.playlist_id").eq(playlist.id))
        .filter(col("groups.playlist_id").is_not_null())
        .filter(col("groups.deleted_at").is_null())
        .first::<GroupStats>()
        .await?
        .unwrap_or_default();
    let groups = json!({
        "total": stats.total.unwrap_or(0),
        "live": stats.live.unwrap_or(0),
        "vod": stats.vod.unwrap_or(0),
    });

    let series = |enabled_only: bool| {
        Series::query()
            .filter(col("series.playlist_id").eq(playlist.id))
            .filter(col("series.playlist_id").is_not_null())
            .when(enabled_only, |query| query.filter(col("enabled").eq(true)))
            .count()
    };
    let series = json!({ "total": series(false).await?, "enabled": series(true).await? });

    let Some(row) = db::table("playlists")
        .select(["synced", "sync_time", "processing", "status", "source_type", "url"])
        .filter(col("id").eq(playlist.id))
        .first::<PlaylistSync>()
        .await?
    else {
        return Ok(editor(call.request));
    };
    // `isProcessing()`: any `true` among the decoded flags
    let is_processing = match row.processing {
        Some(Value::Object(flags)) => flags.values().any(|flag| flag == &json!(true)),
        Some(Value::Array(flags)) => flags.iter().any(|flag| flag == &json!(true)),
        _ => false,
    };
    let (status, source) = (row.status, row.source_type);
    let host = row
        .url
        .filter(|url| !url.is_empty() && url != "0")
        .map(|url| php_url::parts(&url).host.map_or(Value::Null, Value::from))
        .unwrap_or(Value::Null);
    let active_streams = if playlist.enable_proxy {
        cached_active_streams(&playlist.uuid).await
    } else {
        0
    };

    Ok(php_json(
        200,
        &json!({
            "success": true,
            "data": {
                "uuid": playlist.uuid,
                "name": playlist.name,
                "channels": channels,
                "groups": groups,
                "series": series,
                "sync": {
                    "last_sync": iso_column(row.synced, &call.timezone),
                    "sync_time_seconds": row.sync_time,
                    "is_processing": is_processing,
                    "status": status.unwrap_or_else(|| "Unknown".into()),
                },
                "proxy": {
                    "enabled": playlist.enable_proxy,
                    "active_streams": active_streams,
                    "max_connections": playlist.streams.unwrap_or(1),
                },
                "source": {
                    "type": source.unwrap_or_else(|| "unknown".into()),
                    "url": host,
                },
            },
        }),
    ))
}

/// `CustomPlaylistController::resolveOwnedCustomPlaylist()`.
async fn owned_custom_playlist(call: &Call<'_>, uuid: &str) -> laravel::Result<Result<Playlist, Response>> {
    let Some(playlist) = output::resolve(uuid)
        .await?
        .filter(|playlist| playlist.kind == Kind::Custom)
    else {
        return Ok(Err(not_found("Custom playlist not found")));
    };
    if playlist.user_id != call.user_id {
        return Ok(Err(forbidden(
            "You do not have permission to manage this custom playlist",
        )));
    }
    Ok(Ok(playlist))
}

/// A custom playlist's channel and its pivot columns.
#[derive(db::FromRow)]
struct CustomChannelRow {
    id: i64,
    title: Option<String>,
    title_custom: Option<String>,
    enabled: Option<bool>,
    is_vod: Option<bool>,
    channel_number: Option<i32>,
    channel_minor: Option<i16>,
    sort: Option<Decimal>,
}

/// `CustomPlaylistController::channels()` (`CustomPlaylistChannelResource`, paginated).
async fn custom_channels(call: &Call<'_>, uuid: &str) -> laravel::Result<Response> {
    let playlist = match owned_custom_playlist(call, uuid).await? {
        Ok(playlist) => playlist,
        Err(response) => return Ok(response),
    };
    let per_page = match param(&call.input, "per_page") {
        Ok(None) => 50,
        Ok(Some(text)) => match integer(text) {
            Some(number) if (1..=200).contains(&number) => number,
            _ => return Ok(editor(call.request)),
        },
        Err(()) => return Ok(editor(call.request)),
    };
    // `Paginator::resolveCurrentPage()`: a valid integer of at least 1, else 1
    let page = match call.input.get("page") {
        Some(Value::String(text)) => integer(trimmed(text)).filter(|page| *page >= 1).unwrap_or(1),
        _ => 1,
    };

    let relation = || {
        db::table("channels")
            .join(
                "channel_custom_playlist",
                col("channels.id").eq(col("channel_custom_playlist.channel_id")),
            )
            .filter(col("channel_custom_playlist.custom_playlist_id").eq(playlist.id))
            .filter(col("channels.is_aio_failover_clone").eq(false))
    };
    let total = relation().count().await? as i64;

    let mut data = Vec::new();
    if total > 0 {
        let rows = relation()
            .select([
                "channels.id",
                "channels.title",
                "channels.title_custom",
                "channels.enabled",
                "channels.is_vod",
                "channel_custom_playlist.channel_number",
                "channel_custom_playlist.channel_minor",
                "channel_custom_playlist.sort",
            ])
            .limit(per_page.unsigned_abs())
            .offset((page - 1).saturating_mul(per_page).unsigned_abs())
            .get::<CustomChannelRow>()
            .await?;
        let ids: Vec<i64> = rows.iter().map(|row| row.id).collect();

        // `with(['tags' => where('type', $playlist->uuid)])`, `ordered()` by `order_column`
        let mut tags: HashMap<i64, String> = HashMap::new();
        if !ids.is_empty() {
            let rows = Tag::query()
                .select_column("tags.name")
                .add_select(["taggables.taggable_id"])
                .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
                .filter(col("taggables.taggable_id").is_in(ids))
                .filter(col("taggables.taggable_type").eq(channels::CHANNEL_MORPH))
                .filter(col("type").eq(playlist.uuid.clone()))
                .order_by(col("order_column").asc())
                .get::<(Option<Value>, i64)>()
                .await?;
            for (name, channel_id) in rows {
                tags.entry(channel_id)
                    .or_insert_with(|| crate::playlist::output::alias::tag_name(&name.unwrap_or(Value::Null)));
            }
        }

        for row in rows {
            let title = row
                .title_custom
                .filter(|title| !title.is_empty() && title != "0")
                .or(row.title);
            data.push(json!({
                "id": row.id,
                "title": title,
                "enabled": row.enabled.unwrap_or(false),
                "is_vod": row.is_vod.unwrap_or(false),
                "group": tags.get(&row.id),
                "channel_number": row.channel_number,
                "channel_minor": row.channel_minor,
                "sort": row.sort.map(|sort| sort.to_string()),
            }));
        }
    }
    let last_page = ((total + per_page - 1) / per_page).max(1);
    Ok(php_json(
        200,
        &json!({
            "success": true,
            "data": data,
            "meta": { "current_page": page, "per_page": per_page, "total": total, "last_page": last_page },
        }),
    ))
}

/// `CustomPlaylistController::groups()` (`CustomPlaylistGroupResource`).
async fn custom_groups(call: &Call<'_>, uuid: &str) -> laravel::Result<Response> {
    let playlist = match owned_custom_playlist(call, uuid).await? {
        Ok(playlist) => playlist,
        Err(response) => return Ok(response),
    };
    let tags = Tag::query()
        .select_column("tags.id")
        .add_select(["tags.name", "tags.order_column"])
        .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
        .filter(col("taggables.taggable_id").eq(playlist.id))
        .filter(col("taggables.taggable_type").eq("custom_playlist"))
        .filter(col("type").eq(playlist.uuid.clone()))
        .order_by(col("order_column").asc())
        .get::<(i64, Option<Value>, Option<i32>)>()
        .await?;
    let groups: Vec<Value> = tags
        .into_iter()
        .map(|(id, name, order_column)| {
            json!({
                "id": id,
                "name": crate::playlist::output::alias::tag_name(&name.unwrap_or(Value::Null)),
                "order_column": order_column,
            })
        })
        .collect();
    Ok(php_json(200, &json!({ "success": true, "data": groups })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_integers_like_filter_var() {
        assert_eq!(integer("42"), Some(42));
        assert_eq!(integer("+7"), Some(7));
        assert_eq!(integer("-3"), Some(-3));
        assert_eq!(integer("0"), Some(0));
        assert_eq!(integer("007"), None);
        assert_eq!(integer("1.5"), None);
        assert_eq!(integer(""), None);
        assert_eq!(integer("+"), None);
    }

    #[test]
    fn reads_booleans_like_filter_var() {
        assert!(boolean("TRUE"));
        assert!(boolean("on"));
        assert!(!boolean("0"));
        assert!(!boolean("nope"));
    }
}
