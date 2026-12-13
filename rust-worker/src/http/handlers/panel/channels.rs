//! The Channels table's actions (`App\Panel\Channels\...`).

use laravel::db::Builder;
use laravel::prelude::*;
use laravel::validation::Sometimes;
use serde_json::{Value, json};

use super::{Boolean, Call, Numeric, PhpArray, Size, hand_back};
use crate::http::response::php_json;
use crate::models::{Channel, ChannelPolicy, Epg, EpgPolicy, Group, GroupPolicy};
use crate::playlist::channels::{self as shared, Update as Change};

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

impl Columns {
    /// The one column it sets.
    fn update(self, overwrite: bool) -> Option<Change> {
        use Sometimes::Present;

        Some(if let Present(value) = self.enabled {
            Change::Enabled(value)
        } else if let Present(value) = self.epg_map_enabled {
            Change::EpgMapEnabled(value)
        } else if let Present(value) = self.can_merge {
            Change::CanMerge(value)
        } else if let Present(value) = self.probe_enabled {
            Change::ProbeEnabled(value)
        } else if let Present(value) = self.logo_type {
            Change::LogoType(value)
        } else if let Present(value) = self.logo {
            Change::Logo(value)
        } else if let Present(value) = self.aed_profile_id {
            Change::AedProfile(value)
        } else if let Present(value) = self.shift {
            Change::Shift(value)
        } else if let Present(value) = self.tvg_shift {
            Change::TvgShift(value)
        } else if let Present(value) = self.stream_id_custom {
            Change::StreamIdCustom(value)
        } else if let Present(value) = self.tvg_type {
            Change::TvgType(value)
        } else if let Present(value) = self.stream_profile_id {
            Change::StreamProfile(value, overwrite)
        } else {
            return None;
        })
    }
}

/// `channels/update` (`UpdateChannels`): sets one column on every selected channel, 100 ids
/// at a time, then the side effects its Filament action had: an AED profile clears the EPG
/// caches of the channels' playlists, and enabling or disabling queues a Plex DVR sync.
pub(super) async fn update(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Update = call.input().await?;
    owned(call, &input.ids).await?;
    let Some(update) = input.values.update(input.overwrite) else {
        return Err(super::hand_back());
    };
    let updated = shared::update(&input.ids, update, input.vod, call.fresh_timestamp()).await?;
    Ok(php_json(200, &json!({ "updated": updated })))
}

/// `Channel::query()`: the channels, without AIOStreams failover clones.
fn channels() -> Builder<Channel> {
    shared::query()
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

    let moved =
        crate::playlist::groups::move_channels(&input.ids, input.playlist_id, &group, call.fresh_timestamp()).await?;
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
    shared::recount(&input.ids, input.start, input.vod).await?;
    Ok(php_json(200, &json!({ "renumbered": input.ids.len() })))
}

/// `channels/refresh-logo-cache` (`RefreshChannelLogos`): the cached logos of the selected
/// channels and their EPG channels (and a VOD's poster images) removed.
pub(super) async fn refresh_logo_cache(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Selection = call.input().await?;
    owned(call, &input.ids).await?;
    let cleared = shared::refresh_logo_cache(&input.ids, input.vod).await?;
    Ok(php_json(200, &json!({ "cleared": cleared })))
}

/// `channels/unmap-epg` (`UnmapChannelEpg`): the selected channels' EPG channel cleared, 500
/// ids at a time, with the cached EPG files of the playlists that output them.
pub(super) async fn unmap_epg(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Selection = call.input().await?;
    owned(call, &input.ids).await?;
    let unmapped = shared::unmap_epg(&input.ids, call.fresh_timestamp()).await?;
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

    let added = shared::add_failovers(&input.ids, &master, call.fresh_timestamp()).await?;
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
                // The UI's home page, which the authentication pages need a route for
                routing.web(|route: &mut Router| {
                    route.get("/", crate::http::handlers::ui::dashboard::show);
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
