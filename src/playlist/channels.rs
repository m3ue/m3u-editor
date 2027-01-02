//! The channel bulk actions the Channels and VOD tables and the panel API share
//! (`App\Panel\Channels\...`): one column set on a selection, renumbering, the logo cache,
//! unmapping and failovers.

use std::collections::HashMap;

use laravel::db::{self, Builder, Condition, Expr, IntoExpr, Values, col, values};
use laravel::time::Timestamp;
use serde_json::Value;

use crate::media::logo_cache;
use crate::models::{Channel, ChannelFailover, EpgChannel};
use crate::playlist::import::sql;
use crate::playlist::output::epg;

/// `Channel::query()`: the channels, without AIOStreams failover clones.
pub fn query() -> Builder<Channel> {
    Channel::query().filter(Channel::is_aio_failover_clone.eq(false))
}

/// How many rows a bulk update writes per statement. A Select all can pass a whole provider's
/// rows, and the request has 30 seconds: large batches keep that to a few round trips while each
/// `in (...)` stays far below PostgreSQL's 65,535 bind parameters.
pub const UPDATE_BATCH: usize = 5000;

/// The one column a bulk update sets (`UpdateChannels::COLUMNS`).
pub enum Update {
    Enabled(bool),
    EpgMapEnabled(bool),
    CanMerge(bool),
    ProbeEnabled(bool),
    LogoType(String),
    Logo(Option<String>),
    AedProfile(Option<i64>),
    Shift(i64),
    TvgShift(String),
    StreamIdCustom(Option<String>),
    TvgType(Option<String>),
    /// The profile, and whether channels that have one get it too.
    StreamProfile(Option<i64>, bool),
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

impl Update {
    fn change(self) -> Change {
        // The columns their Filament action saved model by model only change where they differ
        let differs = |column: &'static str, value: bool| db::col(column).ne(value);
        let not_aio_managed = || Channel::aio_integration_id.is_null();
        match self {
            Self::Enabled(value) => Change::set("enabled", value),
            Self::EpgMapEnabled(value) => Change::set("epg_map_enabled", value).only(differs("epg_map_enabled", value)),
            Self::CanMerge(value) => Change::set("can_merge", value).only(if value {
                not_aio_managed()
            } else {
                differs("can_merge", value)
            }),
            Self::ProbeEnabled(value) => Change::set("probe_enabled", value).only(value.then(not_aio_managed)),
            Self::LogoType(value) => Change::set("logo_type", value),
            Self::Logo(value) => Change::set("logo", value.filter(|logo| !php_empty(logo))),
            Self::AedProfile(value) => Change::set("aed_profile_id", value),
            Self::Shift(value) => Change::set("shift", value),
            Self::TvgShift(value) => Change::set("tvg_shift", value),
            Self::StreamIdCustom(value) => Change::set("stream_id_custom", trimmed_or_null(value)),
            Self::TvgType(value) => Change::set("tvg_type", trimmed_or_null(value)),
            Self::StreamProfile(value, overwrite) => Change::set("stream_profile_id", value.filter(|id| *id != 0))
                .only((!overwrite).then(|| Channel::stream_profile_id.is_null())),
        }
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

/// `UpdateChannels`: one column set on every selected channel, 100 ids at a time, then the
/// side effects its Filament action had: an AED profile clears the EPG caches of the channels'
/// playlists, and enabling or disabling queues a Plex DVR sync. The channels updated.
pub async fn update(ids: &[i64], update: Update, vod: bool, now: Timestamp) -> laravel::Result<u64> {
    let enabled = match update {
        Update::Enabled(enabled) => Some(enabled),
        _ => None,
    };
    let change = update.change();
    let mut updated = 0;
    for chunk in ids.chunks(UPDATE_BATCH) {
        let values = Values::new()
            .set(change.column, change.value.clone())
            .set("updated_at", now);
        updated += if change.column == "can_merge" {
            manual_merge(chunk, values, change.scope.clone()).await?
        } else {
            update_chunk(chunk, values, change.scope.clone()).await?
        };
        if change.column == "aed_profile_id" {
            // A query update skips the Channel::updated cache clear
            epg::clear_cache_for_channel_ids(chunk).await?;
        }
    }

    if let Some(enabled) = enabled {
        let kind = if vod { "vod" } else { "channel" };
        let change = if enabled { "enable" } else { "disable" };
        crate::jobs::SyncPlexDvr::queue_if_configured(None, &format!("{kind}_bulk_{change}")).await?;
    }
    Ok(updated)
}

async fn update_chunk(ids: &[i64], values: Values, scope: Option<Condition>) -> laravel::Result<u64> {
    let mut channels = query().filter(Channel::id.is_in(ids.iter().copied()));
    if let Some(scope) = scope {
        channels = channels.filter(scope);
    }
    channels.update_values(values).await
}

/// The caller has authorized this selection. Lock live channels before holds,
/// in the same order as the plugin planner. An explicit Disable Merge also
/// takes back a hold when the flag was already false and the update skips it.
pub(crate) async fn manual_merge(ids: &[i64], values: Values, scope: Option<Condition>) -> laravel::Result<u64> {
    db::transaction(async |_| {
        let live = db::table("channels")
            .filter(db::col("id").is_in(ids) & db::col("is_vod").eq(false) & db::col("is_aio_failover_clone").eq(false))
            .order_by("id")
            .lock_for_update()
            .pluck::<i64>("id")
            .await?;
        if !live.is_empty() {
            db::table("extension_plugin_channel_holds")
                .filter(db::col("channel_id").is_in(live))
                .delete()
                .await?;
        }
        update_chunk(ids, values, scope).await
    })
    .await
}

/// `RecountChannels` (`SortService::bulkRecountChannels()`): the selected channels numbered from
/// `start` in sort order (ties by id), then the EPG caches of their playlists cleared, and a
/// live renumber's Plex DVR sync.
pub async fn recount(ids: &[i64], start: i64, vod: bool) -> laravel::Result<()> {
    // The numbering joins from the unnested ids, so it holds whatever the table's statistics say:
    // filtered with `id = ANY($2::bigint[])` a table not yet analyzed is scanned with the text
    // array cast again for every row, and with `id IN (SELECT unnest(...))` a table a vacuum
    // counted as empty (one that ran while an import's rows were uncommitted) is planned as a
    // nested loop over every pair of channels (hours over a provider's)
    let picked = sql::int_array(ids);
    let numbered = db::table(db::raw!("unnest({picked}::bigint[]) as picked (id)"))
        .join("channels", col("channels.id").eq(col("picked.id")))
        .select((col("channels.id"), sql::place("channels.sort, channels.id")));
    db::table("channels")
        .update_from(
            db::sub(numbered, "numbered"),
            col("numbered.id").eq(col("channels.id")),
            values! {
                channel: col("numbered.place") + (start - 1).max(0),
                channel_minor: db::raw!("null"),
            },
        )
        .await?;
    epg::clear_cache_for_channel_ids(ids).await?;
    if !vod {
        crate::jobs::SyncPlexDvr::queue_if_configured(None, "channel_recount").await?;
    }
    Ok(())
}

/// `RefreshChannelLogos`: the cached logos of the selected channels and their EPG channels (and
/// a VOD's poster images) removed. The cache files cleared.
pub async fn refresh_logo_cache(ids: &[i64], vod: bool) -> laravel::Result<usize> {
    let mut urls: Vec<String> = Vec::new();
    for chunk in ids.chunks(500) {
        let found = query().filter(Channel::id.is_in(chunk.iter().copied())).get().await?;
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
            if vod {
                for image in ["movie_image", "cover_big"] {
                    if let Some(Value::String(url)) = channel.info.as_ref().and_then(|info| info.get(image)) {
                        urls.push(url.clone());
                    }
                }
            }
        }
    }
    Ok(logo_cache::clear_by_urls(urls.iter().map(String::as_str)))
}

/// `UnmapChannelEpg`: the selected channels' EPG channel cleared, 500 ids at a time, with the
/// cached EPG files of the playlists that output them. The channels unmapped.
pub async fn unmap_epg(ids: &[i64], now: Timestamp) -> laravel::Result<u64> {
    let mut unmapped = 0;
    for chunk in ids.chunks(500) {
        unmapped += query()
            .filter(Channel::id.is_in(chunk.iter().copied()))
            .update_values(Values::new().set("epg_channel_id", None::<i64>).set("updated_at", now))
            .await?;
        epg::clear_cache_for_channel_ids(chunk).await?;
    }
    Ok(unmapped)
}

/// `AddChannelFailovers`: each selected channel but the master becomes its failover
/// (`firstOrCreate()`, owned by the master's owner). The failovers added.
pub async fn add_failovers(ids: &[i64], master: &Channel, now: Timestamp) -> laravel::Result<u64> {
    let mut added = 0;
    for id in ids.iter().copied().filter(|id| *id != master.id) {
        let link = || {
            db::table("channel_failovers")
                .filter(db::col("channel_id").eq(master.id) & db::col("channel_failover_id").eq(id))
        };
        if link().exists().await? {
            // Added by hand now, so no auto-merge cleans it up or takes it over
            link()
                .filter(db::col("auto_merge_playlist_id").is_not_null() | db::col("origin_unknown").eq(true))
                .update(
                    Values::new()
                        .set("auto_merge_playlist_id", None::<i64>)
                        .set("origin_unknown", false)
                        .set("updated_at", now),
                )
                .await?;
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
    Ok(added)
}

/// Channels deleted one by one through the model's `deleting` hook (`ChannelObserver`): an
/// AIOStreams custom channel's failover clones go with it, and a DVR-made VOD channel's
/// recording (unlinked first, so the recording's own hook doesn't come back for it).
pub async fn delete(ids: &[i64]) -> laravel::Result<()> {
    let channels = query().filter(Channel::id.is_in(ids.to_vec())).get().await?;
    if channels.is_empty() {
        return Ok(());
    }
    let settings = crate::support::settings::GeneralSettings::load().await?;
    let clock = crate::dvr::actions::Clock {
        now: crate::support::app_time::instant(),
        timezone: settings.timezone(),
        settings: &settings,
    };
    // The DVR rules and recordings pinned to them move to their stand-ins first (#1928)
    let deleting: Vec<i64> = channels.iter().map(|channel| channel.id).collect();
    crate::dvr::actions::release_channels(&deleting, &clock.timezone).await?;
    for channel in channels {
        if channel.is_custom.unwrap_or(false) && channel.aio_integration_id.is_some() {
            let clones = ChannelFailover::query()
                .filter(ChannelFailover::channel_id.eq(channel.id))
                .pluck(ChannelFailover::channel_failover_id)
                .await?;
            if !clones.is_empty() {
                Channel::query()
                    .filter(Channel::id.is_in(clones))
                    .filter(Channel::is_aio_failover_clone.eq(true))
                    .delete()
                    .await?;
            }
        }
        if let Some(recording_id) = channel.dvr_recording_id {
            Channel::query()
                .filter(Channel::id.eq(channel.id))
                .update_values(Values::new().set("dvr_recording_id", None::<i64>))
                .await?;
            if let Some(mut recording) = crate::dvr::actions::Target::find(recording_id).await? {
                // The model's delete releases nothing on the proxy
                recording.proxy_network_id = None;
                crate::dvr::actions::delete(&clock, &recording).await?;
            }
        }
        Channel::query().filter(Channel::id.eq(channel.id)).delete().await?;
    }
    Ok(())
}
