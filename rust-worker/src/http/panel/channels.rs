//! The Channels table's actions (`App\Panel\Channels\...`).

use std::collections::HashMap;

use laravel::db::AssertSqlSafe;
use laravel::db::{self, Builder, Condition, Expr, IntoExpr, Values};
use laravel::prelude::*;
use laravel::validation::Sometimes;
use serde_json::{Value, json};

use super::super::response::php_json;
use super::{Boolean, Call, Numeric, PhpArray, Size, hand_back, request_job};
use crate::media::logo_cache;
use crate::models::{Channel, ChannelPolicy, Epg, EpgChannel, EpgPolicy, Group, GroupPolicy};
use crate::playlist::import::sql;
use crate::playlist::output::epg;

/// A selection and the one column to set on it (`UpdateChannels`).
#[laravel::input]
#[validate(anyone)]
struct Update {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    #[validate(
        required,
        nested,
        allowed_keys(
            "enabled",
            "epg_map_enabled",
            "can_merge",
            "probe_enabled",
            "logo_type",
            "logo",
            "aed_profile_id",
            "shift",
            "tvg_shift",
            "stream_id_custom",
            "tvg_type",
            "stream_profile_id",
        ),
        Size(1)
    )]
    values: Columns,
    #[serde(default)]
    #[validate(Boolean)]
    overwrite: bool,
    #[serde(default)]
    #[validate(Boolean)]
    vod: bool,
}

/// `UpdateChannels::COLUMNS`: the columns a bulk update may set, each with its rules.
#[laravel::input]
#[validate(anyone)]
struct Columns {
    #[validate(Boolean)]
    enabled: Sometimes<bool>,
    #[validate(Boolean)]
    epg_map_enabled: Sometimes<bool>,
    #[validate(Boolean)]
    can_merge: Sometimes<bool>,
    #[validate(Boolean)]
    probe_enabled: Sometimes<bool>,
    #[validate(one_of("channel", "epg"))]
    logo_type: Sometimes<String>,
    #[validate(string)]
    logo: Sometimes<Option<String>>,
    aed_profile_id: Sometimes<Option<i64>>,
    #[validate(min_value(0))]
    shift: Sometimes<i64>,
    #[validate(Numeric)]
    tvg_shift: Sometimes<String>,
    #[validate(string, max_length(255))]
    stream_id_custom: Sometimes<Option<String>>,
    #[validate(string, max_length(255))]
    tvg_type: Sometimes<Option<String>>,
    stream_profile_id: Sometimes<Option<i64>>,
}

/// The column an update sets, its value as the column stores it (`stored()`), and the
/// channels of the selection it skips (`scope()`).
struct Change {
    column: &'static str,
    value: Expr,
    scope: Option<Condition>,
}

impl Change {
    fn set(column: &'static str, value: impl IntoExpr) -> Self {
        Self {
            column,
            value: value.into_expr(),
            scope: None,
        }
    }

    fn only(self, scope: impl Into<Option<Condition>>) -> Self {
        Self {
            scope: scope.into(),
            ..self
        }
    }
}

impl Columns {
    fn change(self, overwrite: bool) -> Option<Change> {
        use Sometimes::Present;

        // The columns their Filament action saved model by model only change where they differ
        let differs = |column: &'static str, value: bool| laravel::db::col(column).ne(value);
        let not_aio_managed = || Channel::aio_integration_id.is_null();
        Some(if let Present(value) = self.enabled {
            Change::set("enabled", value)
        } else if let Present(value) = self.epg_map_enabled {
            Change::set("epg_map_enabled", value).only(differs("epg_map_enabled", value))
        } else if let Present(value) = self.can_merge {
            Change::set("can_merge", value).only(if value {
                not_aio_managed()
            } else {
                differs("can_merge", value)
            })
        } else if let Present(value) = self.probe_enabled {
            Change::set("probe_enabled", value).only(value.then(not_aio_managed))
        } else if let Present(value) = self.logo_type {
            Change::set("logo_type", value)
        } else if let Present(value) = self.logo {
            Change::set("logo", value.filter(|logo| !php_empty(logo)))
        } else if let Present(value) = self.aed_profile_id {
            Change::set("aed_profile_id", value)
        } else if let Present(value) = self.shift {
            Change::set("shift", value)
        } else if let Present(value) = self.tvg_shift {
            Change::set("tvg_shift", value)
        } else if let Present(value) = self.stream_id_custom {
            Change::set("stream_id_custom", trimmed_or_null(value))
        } else if let Present(value) = self.tvg_type {
            Change::set("tvg_type", trimmed_or_null(value))
        } else if let Present(value) = self.stream_profile_id {
            Change::set("stream_profile_id", value.filter(|id| *id != 0))
                .only((!overwrite).then(|| Channel::stream_profile_id.is_null()))
        } else {
            return None;
        })
    }
}

/// PHP's `empty()` on a string: `""` and `"0"`.
fn php_empty(text: &str) -> bool {
    text.is_empty() || text == "0"
}

/// `trim((string) $value) ?: null`.
fn trimmed_or_null(value: Option<String>) -> Option<String> {
    let value = value?;
    let trimmed = value.trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B']);
    (!php_empty(trimmed)).then(|| trimmed.to_owned())
}

/// `channels/update` (`UpdateChannels`): sets one column on every selected channel, 100 ids
/// at a time, then the side effects its Filament action had: an AED profile clears the EPG
/// caches of the channels' playlists, and enabling or disabling queues a Plex DVR sync.
pub(super) async fn update(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Update = call.input().await?;
    owned(call, &input.ids).await?;
    let enabled = input.values.enabled.present().copied();
    let Some(change) = input.values.change(input.overwrite) else {
        return Err(super::hand_back());
    };

    let now = call.fresh_timestamp();
    let mut updated = 0;
    for chunk in input.ids.chunks(100) {
        let mut query = channels().filter(Channel::id.is_in(chunk.iter().copied()));
        if let Some(scope) = &change.scope {
            query = query.filter(scope.clone());
        }
        updated += query
            .update_values(
                Values::new()
                    .set(change.column, change.value.clone())
                    .set("updated_at", now),
            )
            .await?;
        if change.column == "aed_profile_id" {
            // A query update skips the Channel::updated cache clear
            epg::clear_cache_for_channel_ids(chunk).await?;
        }
    }

    if let Some(enabled) = enabled {
        let kind = if input.vod { "vod" } else { "channel" };
        let change = if enabled { "enable" } else { "disable" };
        let trigger = format!("{kind}_bulk_{change}");
        request_job("plex_dvr_sync", json!({ "trigger": trigger })).await?;
    }
    Ok(php_json(200, &json!({ "updated": updated })))
}

/// `Channel::query()`: the channels, without AIOStreams failover clones.
fn channels() -> Builder<Channel> {
    Channel::query().filter(Channel::is_aio_failover_clone.eq(false))
}

/// `PanelAction::owned($user, $input, Channel::class)`.
async fn owned(call: &Call<'_>, ids: &[i64]) -> laravel::Result<()> {
    call.owned(channels(), Channel::id, Channel::user_id, ids, "Channel not found.")
        .await
}

/// A selection (`ids`, `['required', 'array', 'min:1']` of `['required', 'integer', 'distinct']`).
#[laravel::input]
#[validate(anyone)]
struct Selection {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    #[serde(default)]
    #[validate(Boolean)]
    vod: bool,
}

/// `MoveChannels`: a selection, and the playlist and group it moves to.
#[laravel::input]
#[validate(anyone)]
struct Move {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    playlist_id: i64,
    group_id: i64,
}

/// `channels/move` (`MoveChannels`): the selected channels of one playlist join a group, 100
/// ids at a time, only those not already in it changing.
pub(super) async fn move_to_group(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Move = call.input().await?;
    owned(call, &input.ids).await?;
    let groups = Group::query().filter(Group::deleted_at.is_null());
    let group = call
        .authorized(groups, &[input.group_id], GroupPolicy::update, "Group not found.")
        .await?
        .remove(0);
    if group.is_merged {
        // `ChannelObserver::saving()` refuses it; the editor words the error
        return Err(hand_back());
    }

    let now = call.fresh_timestamp();
    let name = group.name.clone().unwrap_or_default();
    let mut moved = 0;
    for chunk in input.ids.chunks(100) {
        moved += channels()
            .filter(
                Channel::id.is_in(chunk.iter().copied())
                    & Channel::playlist_id.eq(input.playlist_id)
                    & (Channel::group_id.is_distinct_from(group.id) | Channel::group.is_distinct_from(name.clone())),
            )
            .update_values(
                Values::new()
                    .set("group", group.name.clone())
                    .set("group_id", group.id)
                    .set("updated_at", now),
            )
            .await?;
    }
    Ok(php_json(200, &json!({ "moved": moved })))
}

/// `RecountChannels`: a selection and the first number.
#[laravel::input]
#[validate(anyone)]
struct Recount {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    start: i64,
    #[serde(default)]
    #[validate(Boolean)]
    vod: bool,
}

/// `channels/recount` (`RecountChannels`): `SortService::bulkRecountChannels()`, numbering the
/// selected channels from `start` in sort order (ties by id), then the EPG caches of their
/// playlists cleared, and a live renumber's Plex DVR sync.
pub(super) async fn recount(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Recount = call.input().await?;
    owned(call, &input.ids).await?;
    // A window function update, which the query builder has no form for
    sql::connection()?
        .query(AssertSqlSafe(
            "UPDATE channels SET channel = t.rn + $1, channel_minor = NULL FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY sort, id) AS rn \
             FROM channels WHERE id = ANY($2::bigint[])) t WHERE channels.id = t.id",
        ))
        .bind((input.start - 1).max(0))
        .bind(sql::int_array(&input.ids))
        .update()
        .await?;
    epg::clear_cache_for_channel_ids(&input.ids).await?;
    if !input.vod {
        request_job("plex_dvr_sync", json!({ "trigger": "channel_recount" })).await?;
    }
    Ok(php_json(200, &json!({ "renumbered": input.ids.len() })))
}

/// `channels/refresh-logo-cache` (`RefreshChannelLogos`): the cached logos of the selected
/// channels and their EPG channels (and a VOD's poster images) removed.
pub(super) async fn refresh_logo_cache(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Selection = call.input().await?;
    owned(call, &input.ids).await?;
    let mut urls: Vec<String> = Vec::new();
    for chunk in input.ids.chunks(500) {
        let found = channels()
            .filter(Channel::id.is_in(chunk.iter().copied()))
            .get()
            .await?;
        let epg_ids: Vec<i64> = found.iter().filter_map(|channel| channel.epg_channel_id).collect();
        let icons: HashMap<i64, EpgChannel> = if epg_ids.is_empty() {
            HashMap::new()
        } else {
            EpgChannel::query()
                .filter(EpgChannel::id.is_in(epg_ids))
                .get()
                .await?
                .into_iter()
                .map(|epg_channel| (epg_channel.id, epg_channel))
                .collect()
        };
        for channel in found {
            let epg_channel = channel.epg_channel_id.and_then(|id| icons.get(&id));
            urls.extend(channel.logo);
            urls.extend(channel.logo_internal);
            urls.extend(epg_channel.and_then(|epg_channel| epg_channel.icon_custom.clone()));
            urls.extend(epg_channel.and_then(|epg_channel| epg_channel.icon.clone()));
            if input.vod {
                for image in ["movie_image", "cover_big"] {
                    if let Some(Value::String(url)) = channel.info.as_ref().and_then(|info| info.get(image)) {
                        urls.push(url.clone());
                    }
                }
            }
        }
    }
    let cleared = logo_cache::clear_by_urls(urls.iter().map(String::as_str));
    Ok(php_json(200, &json!({ "cleared": cleared })))
}

/// `channels/unmap-epg` (`UnmapChannelEpg`): the selected channels' EPG channel cleared, 500
/// ids at a time, with the cached EPG files of the playlists that output them.
pub(super) async fn unmap_epg(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Selection = call.input().await?;
    owned(call, &input.ids).await?;
    let now = call.fresh_timestamp();
    let mut unmapped = 0;
    for chunk in input.ids.chunks(500) {
        unmapped += channels()
            .filter(Channel::id.is_in(chunk.iter().copied()))
            .update_values(Values::new().set("epg_channel_id", None::<i64>).set("updated_at", now))
            .await?;
        epg::clear_cache_for_channel_ids(chunk).await?;
    }
    Ok(php_json(200, &json!({ "unmapped": unmapped })))
}

/// `AddChannelFailovers`: a selection and the master channel.
#[laravel::input]
#[validate(anyone)]
struct Failovers {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    master_id: i64,
}

/// `channels/add-failovers` (`AddChannelFailovers`): each selected channel but the master
/// becomes its failover (`firstOrCreate()`, owned by the master's owner).
pub(super) async fn add_failovers(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Failovers = call.input().await?;
    owned(call, &input.ids).await?;
    let master = call
        .authorized(
            channels(),
            &[input.master_id],
            ChannelPolicy::update,
            "Channel not found.",
        )
        .await?
        .remove(0);

    let now = call.fresh_timestamp();
    let mut added = 0;
    for id in input.ids.iter().copied().filter(|id| *id != master.id) {
        let link = || {
            db::table("channel_failovers")
                .filter(db::col("channel_id").eq(master.id) & db::col("channel_failover_id").eq(id))
        };
        if link().exists().await? {
            continue;
        }
        db::table("channel_failovers")
            .insert(
                Values::new()
                    .set("channel_id", master.id)
                    .set("channel_failover_id", id)
                    .set("user_id", master.user_id)
                    .set("updated_at", now)
                    .set("created_at", now),
            )
            .await?;
        added += 1;
    }
    Ok(php_json(200, &json!({ "added": added })))
}

/// `MapChannelsToEpg`: the EPG, and the selected channels or a playlist's (some groups').
#[laravel::input]
#[validate(anyone)]
struct MapEpg {
    epg_id: i64,
    ids: Option<Vec<i64>>,
    playlist_id: Option<i64>,
    #[serde(default)]
    group_ids: Option<Vec<i64>>,
    #[serde(default)]
    #[validate(Boolean)]
    r#override: bool,
    #[serde(default)]
    #[validate(Boolean)]
    recurring: bool,
    #[serde(default)]
    #[validate(PhpArray)]
    settings: Option<Value>,
}

/// `channels/map-epg` (`MapChannelsToEpg`): queues the mapping once the EPG and the channels
/// (or playlist) are the user's.
pub(super) async fn map_epg(call: &Call<'_>) -> laravel::Result<Response> {
    let input: MapEpg = call.input().await?;
    if input.ids.is_none() && input.playlist_id.is_none() {
        return Err(hand_back());
    }
    call.authorized(Epg::query(), &[input.epg_id], EpgPolicy::update, "Epg not found.")
        .await?;
    scope(call, input.ids.as_deref(), false, input.playlist_id).await?;
    call.queue().await
}

/// `FindReplaceChannels`: what to replace, and where.
#[laravel::input]
#[validate(anyone)]
struct FindReplace {
    #[validate(required, one_of("title", "name", "info->description", "info->genre"))]
    column: String,
    #[serde(default)]
    #[validate(Boolean)]
    use_regex: bool,
    #[validate(required)]
    find_replace: String,
    #[serde(default)]
    replace_with: Option<String>,
    ids: Option<Vec<i64>>,
    #[serde(default)]
    #[validate(Boolean)]
    all_playlists: bool,
    playlist_id: Option<i64>,
}

/// `channels/find-replace` (`FindReplaceChannels`): queues the replace once its scope is the
/// user's.
pub(super) async fn find_replace(call: &Call<'_>) -> laravel::Result<Response> {
    let input: FindReplace = call.input().await?;
    scope(call, input.ids.as_deref(), input.all_playlists, input.playlist_id).await?;
    call.queue().await
}

/// `ResetChannelFindReplace`: the column to reset, and where.
#[laravel::input]
#[validate(anyone)]
struct FindReplaceReset {
    #[validate(required, one_of("title", "name", "logo", "url"))]
    column: String,
    ids: Option<Vec<i64>>,
    #[serde(default)]
    #[validate(Boolean)]
    all_playlists: bool,
    playlist_id: Option<i64>,
}

/// `channels/find-replace-reset` (`ResetChannelFindReplace`): queues the reset once its scope
/// is the user's.
pub(super) async fn find_replace_reset(call: &Call<'_>) -> laravel::Result<Response> {
    let input: FindReplaceReset = call.input().await?;
    scope(call, input.ids.as_deref(), input.all_playlists, input.playlist_id).await?;
    call.queue().await
}

/// `channels/probe` (`ProbeChannels`): queues the probe of the selected channels.
pub(super) async fn probe(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Selection = call.input().await?;
    owned(call, &input.ids).await?;
    call.queue().await
}

/// `PanelAction::scope($user, $input, Channel::class)`.
async fn scope(
    call: &Call<'_>,
    ids: Option<&[i64]>,
    all_playlists: bool,
    playlist_id: Option<i64>,
) -> laravel::Result<()> {
    call.scope(
        channels(),
        Channel::id,
        Channel::user_id,
        (ids, all_playlists, playlist_id),
        "Channel not found.",
    )
    .await
}

#[cfg(test)]
mod tests {
    use laravel::Application;
    use laravel::config::Env;
    use laravel::routing::Router;
    use laravel::testing::MakesHttpRequests;
    use laravel::validation::Valid;
    use serde_json::json;

    use super::Update;

    #[tokio::test]
    async fn decodes_one_column() {
        let app = Application::configure()
            .replace_env(Env::default())
            .with_routing(|routing, _| {
                routing.api(|route: &mut Router| {
                    route.post("/update", |Valid(_input): Valid<Update>| async { "ok" });
                });
            })
            .create();
        for values in [
            json!({"enabled": true}),
            json!({"shift": "2"}),
            json!({"tvg_type": "  movie\t"}),
            json!({"probe_enabled": 1}),
        ] {
            app.post("/api/update")
                .json(json!({"ids": [1, 2], "values": values}))
                .await
                .assert_ok();
        }
        for values in [
            json!({}),
            json!({"enabled": true, "shift": 1}),
            json!({"title": "x"}),
            json!({"enabled": "yes"}),
        ] {
            app.post("/api/update")
                .json(json!({"ids": [1, 2], "values": values}))
                .await
                .assert_status(422);
        }
    }
}
