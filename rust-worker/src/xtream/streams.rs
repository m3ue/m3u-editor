//! `get_live_streams`, `get_vod_streams` and `get_series`: a playlist's listings, streamed as
//! a JSON array as the editor streams them.

use std::collections::HashMap;

use futures_util::StreamExt;
use laravel::db::{self, Builder, Condition, Selection, col};
use laravel::http::{Response, Streamed};
use laravel::numeric::Decimal;
use serde_json::{Map, Value, json};

use super::categories::{CUSTOM_FALLBACK_OFFSET, DYNAMIC_GROUP_OFFSET};
use super::{Context, Reply};
use crate::playlist::output::alias::ContentType;
use crate::playlist::output::channels::{
    self, CHANNEL_MORPH, OutputChannel, SERIES_MORPH, Vod, is_custom_context, tag_type,
};
use crate::playlist::output::m3u::{self, Environment};
use crate::playlist::output::numbering::{self, Number, Sequence};
use crate::playlist::output::series::merged_series_condition;
use crate::playlist::output::{Kind, Playlist};
use crate::support::json::{self, json_encode_ascii};
use crate::support::{app_time, numbers, php_url};

/// What the listings answer with: a JSON reply, or the streamed array.
pub enum Listing {
    Reply(Reply),
    Stream(Response),
}

/// The streamed array's response (`response()->stream()` with these headers).
fn stream_response(streamed: Streamed) -> Response {
    Response::new(
        streamed
            .content_type("application/json")
            .with_header("X-Accel-Buffering", "no"),
    )
}

/// `$request->input('category_id')` when it names one category (truthy, not `all`).
fn requested_category(context: &Context) -> Option<Value> {
    context
        .input
        .get("category_id")
        .filter(|value| json::truthy(value) && value.as_str() != Some("all"))
        .cloned()
}

/// A category id bound into a bigint comparison: PostgreSQL's parse of the text PDO sends.
fn bigint(value: &Value) -> laravel::Result<i64> {
    let text = json::to_string(value);
    text.trim()
        .parse::<i64>()
        .map_err(|_| laravel::Error::msg(format!("invalid input syntax for type bigint: \"{text}\"")))
}

/// `(int) $categoryId`.
fn php_int(value: &Value) -> i64 {
    json::int(value)
}

/// The source playlist of TMDB dynamic groups: the playlist, or an alias's target playlist.
fn dynamic_source(playlist: &Playlist) -> Option<i64> {
    match (playlist.kind, playlist.alias.as_ref()) {
        (Kind::Standard, _) => Some(playlist.id),
        (Kind::Alias, Some(alias)) => alias.playlist_id,
        _ => None,
    }
}

/// `DynamicGroup::idFromXtreamCategoryId()`.
fn dynamic_group_id(value: &Value) -> Option<i64> {
    let id = php_int(value);
    (id >= DYNAMIC_GROUP_OFFSET).then_some(id - DYNAMIC_GROUP_OFFSET)
}

/// The custom playlist whose pivot the listing numbers by.
fn custom_playlist_id(playlist: &Playlist) -> i64 {
    playlist
        .alias
        .as_ref()
        .and_then(|alias| alias.custom_playlist_id)
        .unwrap_or(playlist.id)
}

/// The columns a custom playlist's listing adds: its first tag, and its pivot numbers.
fn custom_columns(tag_type: &str, custom_playlist_id: i64) -> Vec<Selection> {
    let morph = CHANNEL_MORPH;
    vec![
        db::raw!("(SELECT t.id FROM taggables tb INNER JOIN tags t ON t.id = tb.tag_id WHERE tb.taggable_id = channels.id AND tb.taggable_type = {morph} AND t.type = {tag_type} ORDER BY t.order_column ASC LIMIT 1)").alias("custom_group_id"),
        db::raw!("(SELECT ccp.channel_number FROM channel_custom_playlist ccp WHERE ccp.channel_id = channels.id AND ccp.custom_playlist_id = {custom_playlist_id})").alias("ccp_channel_number"),
        db::raw!("(SELECT ccp.channel_minor FROM channel_custom_playlist ccp WHERE ccp.channel_id = channels.id AND ccp.custom_playlist_id = {custom_playlist_id})").alias("ccp_channel_minor"),
    ]
}

/// A category filter on a channel listing.
#[derive(Clone)]
enum ChannelFilter {
    /// A custom playlist's tag, or (in the fallback range) an untagged channel's group.
    Custom {
        tag_type: String,
        tag_id: i64,
        fallback_group: Option<i64>,
    },
    /// A provider group and the children folded into it.
    Groups(Vec<i64>),
    /// A TMDB dynamic group's members, in its order.
    Dynamic(i64),
}

impl ChannelFilter {
    fn condition(&self) -> Condition {
        match self {
            Self::Custom {
                tag_type,
                tag_id,
                fallback_group,
            } => {
                let tags = || {
                    db::table("tags")
                        .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
                        .filter(
                            col("channels.id").eq(col("taggables.taggable_id"))
                                & col("taggables.taggable_type").eq(CHANNEL_MORPH)
                                & col("tags.type").eq(tag_type.clone()),
                        )
                };
                let mut condition = db::exists(tags().filter(col("tags.id").eq(*tag_id)));
                if let Some(group_id) = fallback_group {
                    condition |= !db::exists(tags()) & col("channels.group_id").eq(*group_id);
                }
                condition
            }
            Self::Groups(ids) => col("channels.group_id").is_in(ids.clone()),
            Self::Dynamic(id) => col("channels.id").is_in(
                db::table("dynamic_group_items")
                    .select(["item_id"])
                    .filter(col("dynamic_group_id").eq(*id) & col("item_type").eq(CHANNEL_MORPH)),
            ),
        }
    }

    fn reorder(&self) -> Option<i64> {
        match self {
            Self::Dynamic(id) => Some(*id),
            _ => None,
        }
    }
}

/// `XtreamCategoryService::resolveGroupFilterIds()`: the group and the groups folded into it.
async fn group_filter_ids(table: &str, category: &Value) -> laravel::Result<Vec<i64>> {
    let id = bigint(category)?;
    let mut ids = vec![id];
    let children = db::table(table)
        .filter(col("parent_id").eq(id))
        .when(table == "groups", |query| {
            query.filter(col("groups.deleted_at").is_null())
        })
        .pluck::<i64>("id")
        .await?;
    ids.extend(children);
    Ok(ids)
}

/// The category filter a request asks for.
async fn channel_filter(playlist: &Playlist, category: &Value, allow_dynamic: bool) -> laravel::Result<ChannelFilter> {
    if is_custom_context(playlist) {
        let category_id = php_int(category);
        return Ok(ChannelFilter::Custom {
            tag_type: tag_type(playlist),
            tag_id: bigint(category)?,
            fallback_group: (category_id >= CUSTOM_FALLBACK_OFFSET).then_some(category_id - CUSTOM_FALLBACK_OFFSET),
        });
    }
    if allow_dynamic && let Some(id) = dynamic_group_id(category) {
        return Ok(ChannelFilter::Dynamic(id));
    }
    Ok(ChannelFilter::Groups(group_filter_ids("groups", category).await?))
}

/// A channel's stream icon: its logo, its EPG icon, or the placeholder (proxied when the
/// playlist proxies logos).
fn stream_icon(
    channel: &OutputChannel,
    environment: &Environment,
    base_url: &str,
    proxy_logos: bool,
    profile: Option<&str>,
) -> String {
    let logo_type = channel.logo_type.as_deref();
    let mut icon = format!("{base_url}/placeholder.png");
    if channel.logo.as_deref().is_some_and(m3u::php_truthy) {
        icon = channel.logo.clone().unwrap_or_default();
    } else if logo_type == Some("epg") && channel.epg_icon.as_deref().is_some_and(m3u::php_truthy) {
        icon = channel.epg_icon.clone().unwrap_or_default();
    } else if logo_type == Some("channel")
        && (channel.logo.as_deref().is_some_and(m3u::php_truthy)
            || channel.logo_internal.as_deref().is_some_and(m3u::php_truthy))
    {
        let logo = channel
            .logo
            .clone()
            .or_else(|| channel.logo_internal.clone())
            .unwrap_or_default();
        icon = if php_url::is_valid(&logo) {
            logo
        } else {
            format!("{base_url}/{logo}")
        };
    }
    if proxy_logos && php_url::is_valid(&icon) && !icon.starts_with(&environment.root_url) {
        icon = environment.logo_proxy_url_for(&icon, profile);
    }
    icon
}

/// The category a channel lists under.
fn channel_category(channel: &OutputChannel, custom: bool) -> String {
    if custom {
        if let Some(tag) = channel.custom_group_id.filter(|id| *id != 0) {
            return tag.to_string();
        }
        return match channel.group_id.filter(|id| *id != 0) {
            Some(group) => (CUSTOM_FALLBACK_OFFSET + group).to_string(),
            None => "all".into(),
        };
    }
    // `channelStreamCategoryId()`: a group folded into a merged group reports its parent
    channel
        .merged_group_id
        .or(channel.group_id)
        .map_or_else(|| "all".into(), |id| id.to_string())
}

/// A channel's own number (its pivot's in a custom playlist).
fn own_number(channel: &OutputChannel, custom: bool) -> Option<Number> {
    numbering::resolve(
        channel.channel.map(i64::from),
        channel.channel_minor.map(i64::from),
        custom.then_some(channel.ccp_channel_number).flatten().map(i64::from),
        custom.then_some(channel.ccp_channel_minor).flatten().map(i64::from),
    )
}

/// `ChannelNumber::major()`.
fn major(number: Option<&Number>) -> Value {
    match number {
        None => Value::Null,
        Some(Number::Whole(number)) => json!(number),
        Some(Number::Sub(text)) => json!(numbers::int(text)),
    }
}

/// `ChannelNumberSequence::numbersFor()`: the numbers the subset's channels get in the full
/// listing's sequence.
async fn numbers_for(
    playlist: &Playlist,
    full: Vod,
    subset: Vod,
    filter: Option<&ChannelFilter>,
    custom: bool,
) -> laravel::Result<HashMap<i64, Option<Number>>> {
    let wanted_ids: Vec<i64> = channels::scope(playlist, subset)
        .await?
        .select(["channels.id"])
        .when_some(filter, |query, filter| query.filter(filter.condition()))
        .get()
        .await?;
    let wanted: HashMap<i64, ()> = wanted_ids.into_iter().map(|id| (id, ())).collect();
    numbering::numbers_in_sequence(playlist, full, &wanted, custom).await
}

/// `applyDynamicGroupFilter()`'s ordering on a channel listing: the group's member
/// positions, then id.
fn dynamic_channel_order(query: Builder, dynamic_group_id: i64) -> Builder {
    dynamic_order(query, "channels", CHANNEL_MORPH, dynamic_group_id)
}

/// `applyDynamicGroupFilter()`'s ordering: the group's member positions, then id.
fn dynamic_order(query: Builder, table: &str, morph: &str, dynamic_group_id: i64) -> Builder {
    let table_id = format!("{table}.id");
    let position = db::table("dynamic_group_items").select(["position"]).filter(
        col("dynamic_group_id").eq(dynamic_group_id)
            & col("item_type").eq(morph)
            & col("item_id").eq(col(table_id.as_str())),
    );
    query
        .unordered()
        .order_by(position.asc())
        .order_by(col(table_id.as_str()).asc())
}

/// `XtreamCategoryService::dynamicCategoryIdsByItem()`: each item's dynamic category ids.
async fn dynamic_category_ids(source_playlist_id: i64, is_vod: bool) -> laravel::Result<HashMap<i64, Vec<i64>>> {
    let (table, morph) = if is_vod {
        ("channels", CHANNEL_MORPH)
    } else {
        ("series", SERIES_MORPH)
    };
    let memberships = db::table("dynamic_group_items")
        .join(
            "dynamic_groups",
            col("dynamic_groups.id").eq(col("dynamic_group_items.dynamic_group_id")),
        )
        .join(
            table,
            col(format!("{table}.id").as_str()).eq(col("dynamic_group_items.item_id")),
        )
        .select(["dynamic_group_items.item_id", "dynamic_group_items.dynamic_group_id"])
        .filter(
            col("dynamic_groups.playlist_id").eq(source_playlist_id)
                & col("dynamic_groups.type").eq(if is_vod { "vod" } else { "series" })
                & col("dynamic_groups.enabled").eq(true)
                & col("dynamic_group_items.item_type").eq(morph)
                & col(format!("{table}.enabled").as_str()).eq(true),
        )
        .get::<(i64, i64)>()
        .await?;
    let mut map: HashMap<i64, Vec<i64>> = HashMap::new();
    for (item, group) in memberships {
        map.entry(item).or_default().push(DYNAMIC_GROUP_OFFSET + group);
    }
    Ok(map)
}

/// `[(int) $categoryId, ...dynamic]`, unique.
fn category_ids(category: &str, dynamic: Option<&Vec<i64>>) -> Vec<i64> {
    let mut ids = vec![numbers::int(category)];
    for id in dynamic.into_iter().flatten() {
        if !ids.contains(id) {
            ids.push(*id);
        }
    }
    ids
}

/// `get_live_streams`.
pub async fn live(context: &Context) -> laravel::Result<Listing> {
    let playlist = context.login.playlist.clone();
    if playlist.kind == Kind::Standard && playlist.is_network_playlist {
        return Ok(Listing::Reply(Reply::ok(network_streams(context, playlist.id).await?)));
    }
    let custom = is_custom_context(&playlist);
    let category = requested_category(context);
    let filter = match &category {
        Some(category) => Some(channel_filter(&playlist, category, false).await?),
        None => None,
    };
    let numbers =
        if numbering::is_positional(&playlist) && (category.is_some() || playlist.numbering.include_vod_in_m3u) {
            Some(numbers_for(&playlist, Vod::PerPlaylist, Vod::None, filter.as_ref(), custom).await?)
        } else {
            None
        };

    let tag_type = tag_type(&playlist);
    let ccp_id = custom_playlist_id(&playlist);
    let query = channels::query(&playlist, Vod::None)
        .await?
        .when(custom, |query| query.add_select(custom_columns(&tag_type, ccp_id)))
        .when_some(filter.as_ref(), |query, filter| query.filter(filter.condition()));
    let mut rows = channels::prefetch(query.cursor::<OutputChannel>());

    let environment = Environment::new(context.root_url.clone(), context.settings.clone());
    let base_url = context.base_url.clone();
    let timezone = context.timezone.clone();
    let pattern = m3u::tvg_id_pattern();
    let catchup_days = crate::config::editor()
        .default_epg_catchup_days
        .as_deref()
        .map_or(7, numbers::int);
    let streamed = Streamed::channel(move |sender| async move {
        let mut sequence = Sequence::new(&playlist.numbering);
        let disable_catchup = playlist.disable_catchup;
        sender.send("[").await?;
        let mut first = true;
        while let Some(channel) = rows.next().await {
            let channel = channel?;
            let icon = stream_icon(&channel, &environment, &base_url, playlist.enable_logo_proxy, None);
            let category_id = channel_category(&channel, custom);
            let own = own_number(&channel, custom);
            let number = match &numbers {
                Some(numbers) => numbers.get(&channel.id).cloned().unwrap_or(own),
                None => sequence.next(own),
            };
            let mut tvg_id = m3u::tvg_id(&channel, playlist.numbering.id_channel_by, number.as_ref());
            if let Some(pattern) = &pattern
                && let Some(cleaned) = pattern.replace_all(&tvg_id, "")
            {
                tvg_id = cleaned;
            }
            let supports_catchup = channel.catchup.as_deref().is_some_and(m3u::php_truthy)
                || channel.linked_catchup.as_deref().is_some_and(m3u::php_truthy);
            let shift = channel.shift.unwrap_or(0);
            let archives = !disable_catchup && (supports_catchup || shift != 0);
            let mut stream = json!({
                "num": major(number.as_ref()),
                "name": channel.title_custom.clone().or_else(|| channel.title.clone()),
                "stream_type": live_stream_type(&channel),
                "stream_id": channel.id,
                "stream_icon": icon,
                "epg_channel_id": tvg_id,
                "added": added(channel.created_at, &timezone),
                "category_id": category_id,
                "category_ids": [numbers::int(&category_id)],
                "tv_archive": i32::from(archives),
                "tv_archive_duration": archive_duration(&channel, disable_catchup, supports_catchup, catchup_days),
                "custom_sid": channel.stream_id_custom.clone().unwrap_or_default(),
                "thumbnail": icon,
                "direct_source": "",
            });
            if let Some(stats) = emby_stream_stats(channel.stream_stats.as_ref()) {
                stream["stream_stats"] = stats;
            }
            if !first {
                sender.send(",").await?;
            }
            first = false;
            sender.send(json_encode_ascii(&stream)).await?;
        }
        sender.send("]").await
    });
    Ok(Listing::Stream(stream_response(streamed)))
}

/// `(string) $model->created_at->timestamp`.
fn added(at: Option<laravel::time::Timestamp>, timezone: &laravel::time::tz::TimeZone) -> String {
    at.map_or_else(String::new, |at| {
        app_time::from_wall_clock(at, timezone).as_second().to_string()
    })
}

/// `resolveXtreamLiveStreamType()`: the stored type (override first) when it's a live type,
/// else `live`.
fn live_stream_type(channel: &OutputChannel) -> String {
    let stored = [channel.tvg_type.as_deref(), channel.stream_type.as_deref()]
        .into_iter()
        .flatten()
        .map(|candidate| candidate.trim().to_lowercase())
        .find(|candidate| !candidate.is_empty());
    match stored {
        Some(kind) if ["live", "created_live", "radio_streams"].contains(&kind.as_str()) => kind,
        _ => "live".into(),
    }
}

/// `resolveTvArchiveDuration()`: the archive window in days.
fn archive_duration(channel: &OutputChannel, disable_catchup: bool, supports_catchup: bool, default_days: i64) -> i64 {
    if disable_catchup || (!supports_catchup && channel.shift.unwrap_or(0) == 0) {
        return 0;
    }
    // `catchupShiftHours()`: a usable linked catch-up channel's window, else its own
    let linked = if channel.linked_catchup.as_deref().is_some_and(m3u::php_truthy) {
        i64::from(channel.linked_catchup_shift.unwrap_or(0))
    } else {
        0
    };
    let hours = if linked != 0 {
        linked
    } else {
        i64::from(channel.shift.unwrap_or(0))
    };
    if hours != 0 {
        return (hours as f64 / 24.0).ceil() as i64;
    }
    default_days
}

/// `Channel::getEmbyStreamStats()`: the probed video and audio streams in Emby's shape.
pub(crate) fn emby_stream_stats(stats: Option<&Value>) -> Option<Value> {
    let entries = crate::playlist::output::items(stats);
    if entries.is_empty() {
        return None;
    }
    let mut video: Option<Value> = None;
    let mut audio: Option<Value> = None;
    let mut format_bit_rate: Option<Value> = None;
    for entry in &entries {
        if let Some(bit_rate) = entry
            .get("format")
            .and_then(|format| format.get("bit_rate"))
            .filter(|rate| !rate.is_null())
        {
            format_bit_rate = Some(bit_rate.clone());
            continue;
        }
        let stream = entry.get("stream").filter(|stream| !stream.is_null()).unwrap_or(entry);
        let codec_type = stream.get("codec_type").and_then(Value::as_str).unwrap_or("");
        if codec_type == "video" && video.as_ref().is_none_or(|video| !json::truthy(video)) {
            video = Some(stream.clone());
        }
        if codec_type == "audio" && audio.as_ref().is_none_or(|audio| !json::truthy(audio)) {
            audio = Some(stream.clone());
        }
    }
    let video = video.filter(json::truthy);
    let audio = audio.filter(json::truthy);
    if video.is_none() && audio.is_none() {
        return None;
    }
    super::stream_stats::emby_shape(video.as_ref(), audio.as_ref(), format_bit_rate.as_ref())
}

/// `get_vod_streams`.
pub async fn vod(context: &Context) -> laravel::Result<Listing> {
    let playlist = context.login.playlist.clone();
    if playlist.kind == Kind::Standard && playlist.is_network_playlist {
        return Ok(Listing::Reply(Reply::ok(json!([]))));
    }
    let custom = is_custom_context(&playlist);
    let category = requested_category(context);
    let filter = match &category {
        Some(category) => Some(channel_filter(&playlist, category, true).await?),
        None => None,
    };
    let dynamic_id = filter.as_ref().and_then(ChannelFilter::reorder);
    let numbers =
        if numbering::is_positional(&playlist) && (category.is_some() || playlist.numbering.include_vod_in_m3u) {
            let full = if playlist.numbering.include_vod_in_m3u {
                Vod::PerPlaylist
            } else {
                Vod::Only
            };
            Some(numbers_for(&playlist, full, Vod::Only, filter.as_ref(), custom).await?)
        } else {
            None
        };
    let aliases_filter_vod = playlist
        .alias
        .as_ref()
        .is_some_and(|alias| alias.is_content_filtered(ContentType::Vod));
    let dynamic_ids = match dynamic_source(&playlist) {
        Some(source) if !custom && dynamic_id.is_none() && !aliases_filter_vod => {
            dynamic_category_ids(source, true).await?
        }
        _ => HashMap::new(),
    };

    let tag_type = tag_type(&playlist);
    let ccp_id = custom_playlist_id(&playlist);
    let query = channels::query(&playlist, Vod::Only)
        .await?
        .when(custom, |query| query.add_select(custom_columns(&tag_type, ccp_id)))
        .when_some(filter.as_ref(), |query, filter| query.filter(filter.condition()))
        .when_some(dynamic_id, dynamic_channel_order);
    let mut rows = channels::prefetch(query.cursor::<OutputChannel>());

    let environment = Environment::new(context.root_url.clone(), context.settings.clone());
    let base_url = context.base_url.clone();
    let timezone = context.timezone.clone();
    let requested = category.as_ref().map(json::to_string);
    let settings_context = RatingContext::from(context);
    let streamed = Streamed::channel(move |sender| async move {
        let mut sequence = Sequence::new(&playlist.numbering);
        sender.send("[").await?;
        let mut first = true;
        while let Some(channel) = rows.next().await {
            let channel = channel?;
            let icon = stream_icon(
                &channel,
                &environment,
                &base_url,
                playlist.enable_logo_proxy,
                Some("poster"),
            );
            let category_id = if custom {
                channel_category(&channel, true)
            } else if dynamic_id.is_some() {
                requested.clone().unwrap_or_default()
            } else {
                channel_category(&channel, false)
            };
            let tmdb = channel_tmdb_id(&channel).unwrap_or(0);
            let own = own_number(&channel, custom);
            let number = match &numbers {
                Some(numbers) => numbers.get(&channel.id).cloned().unwrap_or(own),
                None => sequence.next(own),
            };
            let info = channel.info.as_ref();
            let rating = info
                .and_then(|info| info.get("rating"))
                .filter(|value| !value.is_null())
                .cloned()
                .or_else(|| channel.rating.clone().map(Value::String))
                .unwrap_or(json!(""));
            let vote_count = info.and_then(|info| info.get("vote_count"));
            let title = channel.title_custom.clone().or_else(|| channel.title.clone());
            let item = json!({
                "num": major(number.as_ref()),
                "name": title,
                "title": title,
                "year": movie_year(&channel),
                "stream_type": "movie",
                "stream_id": channel.id,
                "stream_icon": icon,
                "rating": settings_context.suppress(rating, vote_count, json!("")),
                "rating_5based": channel.rating_5based.map_or(json!(0), |rating| json!(rating)),
                "added": added(channel.source_added_at.or(channel.created_at), &timezone),
                "category_id": category_id,
                "category_ids": category_ids(&category_id, dynamic_ids.get(&channel.id)),
                "tmdb": tmdb.to_string(),
                "tmdb_id": tmdb,
                "container_extension": channel.container_extension.clone().unwrap_or_else(|| "mkv".into()),
                "custom_sid": channel.stream_id_custom.clone().unwrap_or_default(),
                "direct_source": "",
            });
            if !first {
                sender.send(",").await?;
            }
            first = false;
            sender.send(json_encode_ascii(&item)).await?;
        }
        sender.send("]").await
    });
    Ok(Listing::Stream(stream_response(streamed)))
}

/// The rating threshold, carried into a stream's task.
#[derive(Clone)]
pub struct RatingContext {
    minimum: f64,
}

impl RatingContext {
    pub fn from(context: &Context) -> Self {
        Self {
            minimum: context.settings.value("tmdb_min_vote_count").map_or(25.0, json::float),
        }
    }

    /// `TmdbRating::suppressIfLowVotes()`.
    pub fn suppress(&self, rating: Value, vote_count: Option<&Value>, suppressed: Value) -> Value {
        let Some(vote_count) = vote_count.filter(|count| !count.is_null()) else {
            return rating;
        };
        let below = match vote_count {
            Value::Number(number) => number.as_f64().unwrap_or(0.0) < self.minimum,
            Value::String(text) => match numbers::numeric(text) {
                Some(count) => count < self.minimum,
                None => text.as_str() < numbers::float_to_string(self.minimum).as_str(),
            },
            Value::Bool(bool) => f64::from(u8::from(*bool)) < self.minimum.min(1.0),
            _ => false,
        };
        if below { suppressed } else { rating }
    }
}

/// `Channel::getTmdbId()`.
pub fn channel_tmdb_id(channel: &OutputChannel) -> Option<i64> {
    let candidates = [
        channel.tmdb_id.clone().map(Value::String),
        channel.info.as_ref().and_then(|info| info.get("tmdb_id")).cloned(),
        channel.info.as_ref().and_then(|info| info.get("tmdb")).cloned(),
        channel
            .movie_data
            .as_ref()
            .and_then(|data| data.get("tmdb_id"))
            .cloned(),
        channel.movie_data.as_ref().and_then(|data| data.get("tmdb")).cloned(),
    ];
    candidates
        .into_iter()
        .flatten()
        .find(|value| !value.is_null())
        .map(|value| json::int(&value))
}

/// `VodFileNameService::resolveMovieYearAsInt()`: the first 19xx/20xx year in the channel's
/// year, else its info's or movie data's release fields.
pub fn movie_year(channel: &OutputChannel) -> Value {
    let keys = ["year", "release_year", "releasedate", "release_date"];
    let from = |values: Option<&Value>| -> String {
        let Some(Value::Object(map)) = values else {
            return String::new();
        };
        keys.iter()
            .map(|key| scalar_string(map.get(*key)))
            .find(|value| !value.is_empty())
            .unwrap_or_default()
    };
    // The `year` cast is integer, so the column reads as its `(int)`
    let own = channel
        .year
        .as_deref()
        .map(numbers::int)
        .filter(|year| *year != 0)
        .map(|year| year.to_string())
        .unwrap_or_default();
    let year = Some(own)
        .filter(|year| !year.is_empty() && year != "0")
        .or_else(|| Some(from(channel.info.as_ref())).filter(|year| !year.is_empty() && year != "0"))
        .or_else(|| Some(from(channel.movie_data.as_ref())))
        .unwrap_or_default();
    match first_year(&year) {
        Some(found) => json!(found),
        None => Value::Null,
    }
}

/// `stringValue()`: a scalar's trimmed text, else empty.
fn scalar_string(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.trim().to_owned(),
        Some(Value::Number(number)) => json::to_string(&Value::Number(number.clone())),
        Some(Value::Bool(true)) => "1".into(),
        _ => String::new(),
    }
}

/// `/(19\d{2}|20\d{2})/`.
fn first_year(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    (0..bytes.len().saturating_sub(3)).find_map(|start| {
        let window = &bytes[start..start + 4];
        let valid = window.iter().all(u8::is_ascii_digit) && (window.starts_with(b"19") || window.starts_with(b"20"));
        valid.then(|| std::str::from_utf8(window).ok()?.parse().ok()).flatten()
    })
}

/// `getNetworkLiveStreams()`.
async fn network_streams(context: &Context, playlist_id: i64) -> laravel::Result<Value> {
    let rows = db::table("networks")
        .filter(
            col("networks.network_playlist_id").eq(playlist_id)
                & col("networks.network_playlist_id").is_not_null()
                & col("enabled").eq(true),
        )
        .order_by(col("channel_number").asc())
        .get::<NetworkRow>()
        .await?;
    let mut names: Vec<String> = Vec::new();
    for row in &rows {
        let name = row.group_name();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let categories = super::categories::network_category_map(playlist_id, &names).await?;
    let mut streams = Vec::new();
    for row in &rows {
        let id = row.id;
        let category = categories.get(&row.group_name()).copied().unwrap_or(0);
        streams.push(json!({
            "num": row.channel_number.map_or(json!(id), |number| json!(number)),
            "name": row.name,
            "stream_type": "live",
            "stream_id": id,
            "stream_icon": row.logo.clone().filter(|logo| m3u::php_truthy(logo)).unwrap_or_else(|| format!("{}/placeholder.png", context.base_url)),
            "epg_channel_id": format!("network-{id}"),
            "added": added(row.created_at, &context.timezone),
            "category_id": category,
            "category_ids": [category],
            "tv_archive": 0,
            "tv_archive_duration": 0,
            "custom_sid": "",
            "thumbnail": "",
            "direct_source": "",
        }));
    }
    Ok(json!(streams))
}

/// A network as `getNetworkLiveStreams()` lists it. `created_at` is the editor's wall clock.
#[derive(db::FromRow)]
struct NetworkRow {
    id: i64,
    name: Option<String>,
    logo: Option<String>,
    channel_number: Option<i32>,
    group_name: Option<String>,
    created_at: Option<laravel::time::Timestamp>,
}

impl NetworkRow {
    /// `Network::$effective_group_name`.
    fn group_name(&self) -> String {
        self.group_name
            .clone()
            .filter(|name| m3u::php_truthy(name))
            .unwrap_or_else(|| "Networks".into())
    }
}

/// A series as `get_series` lists it.
struct SeriesRow {
    id: i64,
    name: Option<String>,
    category_id: Option<i64>,
    cover: Option<String>,
    plot: Option<String>,
    cast: Option<String>,
    director: Option<String>,
    genre: Option<String>,
    release_date: Option<String>,
    rating: Option<String>,
    backdrop_path: Option<Value>,
    youtube_trailer: Option<String>,
    metadata: Option<Value>,
    tmdb_id: Option<String>,
    last_modified: Option<laravel::time::Timestamp>,
    /// The `numeric` sort as PHP reads it (its text).
    sort_text: Option<String>,
    pivot_sort: Option<f64>,
}

impl db::FromRow for SeriesRow {
    /// A `series` row, with the custom playlist pivot's sort when the relation selected it.
    fn from_row(row: &db::AnyRow) -> laravel::Result<Self> {
        let pivot_sort = if row.column_names().contains(&"pivot_sort") {
            row.try_get::<Option<Decimal>>("pivot_sort")?
                .as_ref()
                .and_then(Decimal::to_f64)
        } else {
            None
        };
        Ok(Self {
            id: row.try_get("id")?,
            name: row.try_get("name")?,
            category_id: row.try_get("category_id")?,
            cover: row.try_get("cover")?,
            plot: row.try_get("plot")?,
            cast: row.try_get("cast")?,
            director: row.try_get("director")?,
            genre: row.try_get("genre")?,
            release_date: row.try_get("release_date")?,
            rating: row.try_get("rating")?,
            backdrop_path: row.try_get("backdrop_path")?,
            youtube_trailer: row.try_get("youtube_trailer")?,
            metadata: row.try_get("metadata")?,
            tmdb_id: row.try_get("tmdb_id")?,
            last_modified: row.try_get("last_modified")?,
            sort_text: row.try_get::<Option<Decimal>>("sort")?.map(|sort| sort.to_string()),
            pivot_sort,
        })
    }
}

/// A series filter on the listing.
enum SeriesFilter {
    Custom {
        tag_type: String,
        tag_id: i64,
        fallback_category: Option<i64>,
    },
    Categories(Vec<i64>),
    Dynamic(i64),
}

/// `get_series`.
pub async fn series(context: &Context) -> laravel::Result<Listing> {
    let playlist = context.login.playlist.clone();
    if playlist.kind == Kind::Standard && playlist.is_network_playlist {
        return Ok(Listing::Reply(Reply::ok(json!([]))));
    }
    let custom = is_custom_context(&playlist);
    let category_tag_type = format!("{}-category", tag_type(&playlist));
    let category = requested_category(context);
    let filter = match &category {
        None => None,
        Some(category) if custom => {
            let id = php_int(category);
            Some(SeriesFilter::Custom {
                tag_type: category_tag_type.clone(),
                tag_id: bigint(category)?,
                fallback_category: (id >= CUSTOM_FALLBACK_OFFSET).then_some(id - CUSTOM_FALLBACK_OFFSET),
            })
        }
        Some(category) => match dynamic_group_id(category) {
            Some(id) => Some(SeriesFilter::Dynamic(id)),
            None => Some(SeriesFilter::Categories(
                group_filter_ids("categories", category).await?,
            )),
        },
    };
    let dynamic_id = match &filter {
        Some(SeriesFilter::Dynamic(id)) => Some(*id),
        _ => None,
    };

    let tagged = |tag_type: &str| {
        db::table("tags")
            .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
            .filter(
                col("series.id").eq(col("taggables.taggable_id"))
                    & col("taggables.taggable_type").eq(SERIES_MORPH)
                    & col("type").eq(tag_type),
            )
    };
    let filter_condition = match &filter {
        Some(SeriesFilter::Custom {
            tag_type,
            tag_id,
            fallback_category,
        }) => {
            let tagged_here = db::exists(tagged(tag_type).filter(col("id").eq(*tag_id)));
            Some(match fallback_category {
                Some(category_id) => {
                    tagged_here | (!db::exists(tagged(tag_type)) & col("category_id").eq(*category_id))
                }
                None => tagged_here,
            })
        }
        Some(SeriesFilter::Categories(ids)) => Some(col("category_id").is_in(ids.clone())),
        Some(SeriesFilter::Dynamic(id)) => {
            let members = db::table("dynamic_group_items")
                .select(["item_id"])
                .filter(col("dynamic_group_id").eq(*id) & col("item_type").eq(SERIES_MORPH));
            Some(col("series.id").is_in(members))
        }
        None => None,
    };
    let listing = series_relation(&playlist, custom)
        .await?
        .filter(col("series.enabled").eq(true))
        .filter(filter_condition);
    let listing = match dynamic_id {
        Some(id) => dynamic_order(listing, "series", SERIES_MORPH, id),
        // `seriesKeysetLazy()`: by (sort, id), then the series without a sort by id (where
        // PostgreSQL puts nulls in ascending order anyway)
        None => listing
            .order_by(col("series.sort").asc())
            .order_by(col("series.id").asc()),
    };

    let aliases_filter_series = playlist
        .alias
        .as_ref()
        .is_some_and(|alias| alias.is_content_filtered(ContentType::Series));
    let dynamic_ids = match dynamic_source(&playlist) {
        Some(source) if !custom && dynamic_id.is_none() && !aliases_filter_series => {
            dynamic_category_ids(source, false).await?
        }
        _ => HashMap::new(),
    };

    let mut rows: Vec<SeriesRow> = listing.get().await?;
    let categories = series_categories(&rows).await?;
    let tags = if custom {
        series_tags(&rows, &category_tag_type).await?
    } else {
        HashMap::new()
    };
    if custom {
        sort_custom_series(&mut rows, &tags, &categories);
    }

    let environment = Environment::new(context.root_url.clone(), context.settings.clone());
    let rating = RatingContext::from(context);
    let requested = category.as_ref().map(json::to_string);
    let timezone = context.timezone.clone();
    let proxy = playlist.enable_logo_proxy;
    let base_url = context.base_url.clone();
    let streamed = Streamed::channel(move |sender| async move {
        sender.send("[").await?;
        for (index, series) in rows.iter().enumerate() {
            let category_id = if custom {
                match tags.get(&series.id) {
                    Some((tag_id, _)) => tag_id.to_string(),
                    None => series
                        .category_id
                        .filter(|id| *id != 0)
                        .map_or_else(|| "all".into(), |id| (CUSTOM_FALLBACK_OFFSET + id).to_string()),
                }
            } else if dynamic_id.is_some() {
                requested.clone().unwrap_or_default()
            } else {
                series
                    .category_id
                    .and_then(|id| categories.get(&id))
                    .and_then(|category| category.1)
                    .or(series.category_id)
                    .map_or_else(|| "all".into(), |id| id.to_string())
            };
            let item = series_item(
                series,
                index + 1,
                &category_id,
                dynamic_ids.get(&series.id),
                &environment,
                &base_url,
                &rating,
                &timezone,
                proxy,
            );
            if index > 0 {
                sender.send(",").await?;
            }
            sender.send(json_encode_ascii(&item)).await?;
        }
        sender.send("]").await
    });
    Ok(Listing::Stream(stream_response(streamed)))
}

/// One `get_series` entry.
#[allow(clippy::too_many_arguments)]
fn series_item(
    series: &SeriesRow,
    num: usize,
    category_id: &str,
    dynamic: Option<&Vec<i64>>,
    environment: &Environment,
    base_url: &str,
    rating: &RatingContext,
    timezone: &laravel::time::tz::TimeZone,
    proxy: bool,
) -> Value {
    let metadata = series.metadata.as_ref();
    let meta = |key: &str| {
        metadata
            .and_then(|metadata| metadata.get(key))
            .filter(|value| !value.is_null())
    };
    // `tmdb_id` is cast to an integer
    let tmdb = meta("tmdb_id")
        .or_else(|| meta("tmdb"))
        .cloned()
        .or_else(|| series.tmdb_id.as_deref().map(|id| json!(numbers::int(id))))
        .unwrap_or(json!(""));
    let last_modified = series
        .last_modified
        .map(|at| app_time::from_wall_clock(at, timezone).as_second().to_string())
        .or_else(|| meta("last_modified").map(|value| json::int(value).to_string()))
        .unwrap_or_default();
    let mut cover = match series.cover.as_deref().filter(|cover| m3u::php_truthy(cover)) {
        Some(cover) if php_url::is_valid(cover) => cover.to_owned(),
        Some(cover) => format!("{base_url}/{cover}"),
        None => environment.placeholder("poster"),
    };
    let mut backdrops = backdrop_paths(series.backdrop_path.as_ref());
    let mut clear_logo = meta("clearlogo").and_then(Value::as_str).map(raster_logo_url);
    if proxy {
        cover = environment.proxy_image_url(Some(&cover), "poster").unwrap_or_default();
        for value in backdrops.values_mut() {
            let path = json::to_string(value);
            *value = json!(environment.proxy_image_url(Some(&path), "backdrop"));
        }
        clear_logo = clear_logo
            .filter(|logo| m3u::php_truthy(logo))
            .and_then(|logo| environment.proxy_image_url(Some(&logo), "title_logo"));
    }
    let vote_count = meta("vote_count");
    let raw_rating = series.rating.clone().map_or(json!(0), Value::String);
    let five_based = numbers::round(series.rating.as_deref().map_or(0.0, numbers::float) / 2.0, 1);
    let tmdb_text = json::to_string(&tmdb);
    let mut item = json!({
        "num": num,
        "name": series.name,
        "series_id": series.id,
        "cover": cover,
        "plot": series.plot.clone().unwrap_or_default(),
        "cast": series.cast.clone().unwrap_or_default(),
        "director": series.director.clone().unwrap_or_default(),
        "genre": series.genre.clone().unwrap_or_default(),
        "releaseDate": release_date(series.release_date.as_deref()),
        "last_modified": last_modified,
        "rating": json::to_string(&rating.suppress(raw_rating, vote_count, json!(""))),
        "rating_5based": rating.suppress(json!(five_based), vote_count, json!(0)),
        "backdrop_path": php_list(backdrops),
        "tmdb": tmdb_text,
        "tmdb_id": if json::truthy(&tmdb) { json::int(&tmdb) } else { 0 },
        "youtube_trailer": series.youtube_trailer.clone().unwrap_or_default(),
        "episode_run_time": "0",
        "mpaa_rating": content_rating(metadata).unwrap_or_default(),
        "category_id": category_id,
        "category_ids": category_ids(category_id, dynamic),
    });
    if let Some(logo) = clear_logo.filter(|logo| m3u::php_truthy(logo)) {
        item["clearlogo"] = json!(logo);
    }
    item
}

/// `ReleaseDate::normalize($value)`: an ISO date-time's date (`null` for `0001-01-01`), any
/// other value as it is.
pub fn normalize_release_date(value: Option<&Value>) -> Option<Value> {
    match value? {
        Value::Null => None,
        Value::String(text) => match release_date(Some(text)) {
            Value::String(date) if date.is_empty() && !text.is_empty() => None,
            date => Some(date),
        },
        other => Some(other.clone()),
    }
}

/// `ReleaseDate::normalize($value) ?? ''`.
pub fn release_date(value: Option<&str>) -> Value {
    let Some(value) = value else {
        return json!("");
    };
    let bytes = value.as_bytes();
    let iso = bytes.len() >= 14
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
        && bytes[10] == b'T'
        && bytes[11..13].iter().all(u8::is_ascii_digit)
        && bytes[13] == b':';
    if !iso {
        return json!(value);
    }
    match &value[..10] {
        "0001-01-01" => json!(""),
        date => json!(date),
    }
}

/// `Series::getContentRating()`.
pub fn content_rating(metadata: Option<&Value>) -> Option<String> {
    let metadata = metadata?;
    metadata
        .get("content_rating")
        .filter(|value| !value.is_null())
        .or_else(|| metadata.get("official_rating").filter(|value| !value.is_null()))
        .filter(|value| json::filled(value))
        .map(json::to_string)
}

/// `TmdbService::rasterLogoUrl()`: a TMDB `.svg` logo as its `.png`.
pub fn raster_logo_url(url: &str) -> String {
    if !url.starts_with("https://image.tmdb.org/") {
        return url.to_owned();
    }
    match url.len().checked_sub(4) {
        Some(end) if url.is_char_boundary(end) && url[end..].eq_ignore_ascii_case(".svg") => {
            format!("{}.png", &url[..end])
        }
        _ => url.to_owned(),
    }
}

/// A series' backdrops (`array_filter()` of the array or its JSON text), keyed as PHP keeps
/// them.
fn backdrop_paths(value: Option<&Value>) -> Map<String, Value> {
    let decoded = match value {
        Some(Value::String(text)) => serde_json::from_str::<Value>(text).ok(),
        other => other.cloned(),
    };
    let mut paths = Map::new();
    match decoded {
        Some(Value::Array(items)) => {
            for (index, item) in items.into_iter().enumerate() {
                if json::truthy(&item) {
                    paths.insert(index.to_string(), item);
                }
            }
        }
        Some(Value::Object(map)) => {
            for (key, item) in map {
                if json::truthy(&item) {
                    paths.insert(key, item);
                }
            }
        }
        _ => {}
    }
    paths
}

/// A PHP array as `json_encode()` writes it: a list when its keys are `0..n` in order.
fn php_list(map: Map<String, Value>) -> Value {
    if map.keys().enumerate().all(|(index, key)| key == &index.to_string()) {
        Value::Array(map.into_iter().map(|(_, value)| value).collect())
    } else {
        Value::Object(map)
    }
}

/// The series relation (`$playlist->series()`), every series column selected (with the
/// custom playlist pivot's sort as `pivot_sort`).
pub(crate) async fn series_relation(playlist: &Playlist, custom: bool) -> laravel::Result<Builder> {
    let series = db::table("series").select(["series.*"]);
    let pivot = |query: Builder, custom_playlist_id: i64| {
        query
            .join(
                "series_custom_playlist",
                col("series.id").eq(col("series_custom_playlist.series_id")),
            )
            .filter(col("series_custom_playlist.custom_playlist_id").eq(custom_playlist_id))
    };
    let merged = |query: Builder, merged_playlist_id: i64| {
        query
            .join(
                "merged_playlist_playlist",
                col("merged_playlist_playlist.playlist_id").eq(col("series.playlist_id")),
            )
            .filter(col("merged_playlist_playlist.merged_playlist_id").eq(merged_playlist_id))
            .filter(merged_series_condition())
    };
    Ok(match (playlist.kind, playlist.alias.as_ref()) {
        (Kind::Standard, _) => {
            series.filter(col("series.playlist_id").eq(playlist.id) & col("series.playlist_id").is_not_null())
        }
        (Kind::Custom, _) => {
            pivot(series, playlist.id).add_select([col("series_custom_playlist.sort").alias("pivot_sort")])
        }
        (Kind::Merged, _) => merged(series, playlist.id),
        (Kind::Alias, Some(alias)) => {
            let scoped = if let Some(merged_playlist_id) = alias.merged_playlist_id {
                merged(series, merged_playlist_id)
            } else if let Some(custom_id) = alias.custom_playlist_id.filter(|_| custom) {
                // An alias's pivot has no `sort`, so its series sort on their own
                pivot(series, custom_id)
            } else {
                series
                    .join("playlists", col("playlists.id").eq(col("series.playlist_id")))
                    .filter(col("playlists.id").eq(alias.playlist_id.unwrap_or(0)))
            };
            scoped.filter(alias.series_condition().await?)
        }
        (Kind::Alias, None) => series.filter(db::any(Vec::<Condition>::new())),
    })
}

/// The series' categories (`category.parent`): each id's sort order (as PHP reads the
/// `numeric`, its text) and parent id.
async fn series_categories(rows: &[SeriesRow]) -> laravel::Result<HashMap<i64, (Option<String>, Option<i64>)>> {
    let ids: Vec<i64> = rows.iter().filter_map(|series| series.category_id).collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let found = db::table("categories")
        .select(["id", "parent_id", "sort_order"])
        .filter(col("id").is_in(ids))
        .get::<(i64, Option<i64>, Option<Decimal>)>()
        .await?;
    Ok(found
        .into_iter()
        .map(|(id, parent_id, sort_order)| (id, (sort_order.map(|sort| sort.to_string()), parent_id)))
        .collect())
}

/// Each series' first category tag of the type (`tags->where('type', ...)->first()`): its id
/// and order.
async fn series_tags(rows: &[SeriesRow], tag_type: &str) -> laravel::Result<HashMap<i64, (i64, Option<i64>)>> {
    let ids: Vec<i64> = rows.iter().map(|series| series.id).collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let found = db::table("tags")
        .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
        .select(["taggables.taggable_id", "tags.id", "tags.order_column"])
        .filter(
            col("taggables.taggable_type").eq(SERIES_MORPH)
                & col("tags.type").eq(tag_type)
                & col("taggables.taggable_id").is_in(ids),
        )
        .order_by(col("tags.order_column").asc())
        .get::<(i64, i64, Option<i32>)>()
        .await?;
    let mut tags: HashMap<i64, (i64, Option<i64>)> = HashMap::new();
    for (series_id, tag_id, order) in found {
        tags.entry(series_id).or_insert((tag_id, order.map(i64::from)));
    }
    Ok(tags)
}

/// A sort key as PHP holds it: an integer, a float, or a `numeric` column's text.
#[derive(Debug, Clone, PartialEq)]
enum Key {
    Int(i64),
    Float(f64),
    Text(String),
}

impl Key {
    fn number(&self) -> f64 {
        match self {
            Self::Int(value) => *value as f64,
            Self::Float(value) => *value,
            Self::Text(text) => numbers::float(text),
        }
    }

    /// `$a !== $b ? $a <=> $b : null`: strict inequality, then a numeric comparison (which may
    /// still say equal).
    fn compare(&self, other: &Self) -> Option<std::cmp::Ordering> {
        (self != other).then(|| {
            self.number()
                .partial_cmp(&other.number())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    }
}

/// PHP's `<=>` on two strings: numerically when both are numeric, else byte order.
fn php_string_cmp(left: &str, right: &str) -> std::cmp::Ordering {
    match (numbers::numeric(left), numbers::numeric(right)) {
        (Some(left), Some(right)) => left.partial_cmp(&right).unwrap_or(std::cmp::Ordering::Equal),
        _ => left.as_bytes().cmp(right.as_bytes()),
    }
}

/// A custom playlist's series order: by tag order (else category order), then pivot sort
/// (else series sort), then name.
fn sort_custom_series(
    rows: &mut [SeriesRow],
    tags: &HashMap<i64, (i64, Option<i64>)>,
    categories: &HashMap<i64, (Option<String>, Option<i64>)>,
) {
    let order_of = |series: &SeriesRow| -> Key {
        match tags.get(&series.id) {
            Some((_, order)) => Key::Int(order.unwrap_or(999_999)),
            None => series
                .category_id
                .and_then(|id| categories.get(&id))
                .and_then(|category| category.0.clone())
                .map_or(Key::Int(999_999), Key::Text),
        }
    };
    let sort_of = |series: &SeriesRow| -> Key {
        match (series.pivot_sort, &series.sort_text) {
            (Some(pivot), _) => Key::Float(pivot),
            (None, Some(sort)) => Key::Text(sort.clone()),
            (None, None) => Key::Int(999_999),
        }
    };
    rows.sort_by(|left, right| {
        if let Some(ordering) = order_of(left).compare(&order_of(right)) {
            return ordering;
        }
        if let Some(ordering) = sort_of(left).compare(&sort_of(right)) {
            return ordering;
        }
        php_string_cmp(left.name.as_deref().unwrap_or(""), right.name.as_deref().unwrap_or(""))
    });
}
