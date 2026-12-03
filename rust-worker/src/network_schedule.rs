//! `NetworkScheduleService::generateSchedule()`: a network's programme schedule for its
//! window (sequential or a weighted, week-seeded shuffle, pinned items pre-placed at their
//! day and time, the airing programme kept), written as the PHP service writes it. The
//! editor sends the notifications and any broadcast restart.
//!
//! Times stay in the editor's timezone with PHP's microseconds while generating, and are
//! written and bound truncated to the second, as Eloquent formats a Carbon value.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use laravel::db;
use laravel::model::{row, update};
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use laravel::time::{RoundMode, SignedDuration, Span, Timestamp, Unit, ZonedDateTime, ZonedDateTimeRound};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::models::{Channel, Episode, Network, NetworkContent, NetworkProgramme, Series};
use crate::php;

/// `$minimumDurationSeconds`: the fallback for content without a usable duration.
const MINIMUM_DURATION_SECONDS: i64 = 1800;

const CHANNEL_CLASS: &str = "App\\Models\\Channel";
const EPISODE_CLASS: &str = "App\\Models\\Episode";

/// What the editor queued.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub network_id: i64,
    #[serde(default)]
    pub force_reset: bool,
    /// The moment to generate from (RFC 3339), standing in for `Carbon::now()`. Only the
    /// parity harness sends it; the worker otherwise reads its own clock.
    #[serde(default)]
    pub now: Option<String>,
}

/// A network content item's resolved `contentable`.
enum Content {
    Channel(Box<Channel>),
    Episode(Box<Episode>, Option<Box<Series>>),
}

impl Content {
    fn class(&self) -> &'static str {
        match self {
            Content::Channel(_) => CHANNEL_CLASS,
            Content::Episode(..) => EPISODE_CLASS,
        }
    }

    fn id(&self) -> i64 {
        match self {
            Content::Channel(channel) => channel.id,
            Content::Episode(episode, _) => episode.id,
        }
    }

    fn is(&self, class: &str, id: i64) -> bool {
        self.class() == class && self.id() == id
    }
}

/// A `network_content` row with its contentable (`None` when it no longer exists, or is a
/// failover clone the models' scope hides).
struct Item {
    row: NetworkContent,
    content: Option<Arc<Content>>,
}

impl Item {
    fn is_pinned(&self) -> bool {
        self.row.pin_day_of_week.is_some() && self.row.pin_time_of_day.is_some()
    }
}

/// The rotation as PHP keys it: `$contentItems[$contentIndex]` reads by key, and a key can
/// be missing where a contentable was filtered out.
struct Rotation(Vec<(usize, Arc<Content>)>);

impl Rotation {
    fn count(&self) -> usize {
        self.0.len()
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn get(&self, key: usize) -> laravel::Result<&Arc<Content>> {
        self.0
            .iter()
            .find(|(item_key, _)| *item_key == key)
            .map(|(_, content)| content)
            .ok_or_else(|| laravel::Error::msg(format!("Undefined array key {key}")))
    }

    /// `findContentIndex()`.
    fn index_of(&self, class: &str, id: i64) -> Option<usize> {
        self.0
            .iter()
            .find(|(_, content)| content.is(class, id))
            .map(|(key, _)| *key)
    }
}

/// `generateSchedule()`: how many programmes start from now on.
pub async fn generate(options: &Options, timezone: &TimeZone) -> laravel::Result<u64> {
    let Some(network) = Network::query()
        .filter(Network::id.eq(options.network_id))
        .first()
        .await?
    else {
        return Ok(0);
    };

    // Manual schedules are managed by the Schedule Builder UI, not auto-generated
    if network.schedule_type == "manual" {
        tracing::info!(
            network_id = network.id,
            "skipping auto-generation for manual schedule network"
        );
        return Ok(0);
    }

    let now = match &options.now {
        Some(now) => now
            .parse::<Timestamp>()
            .map_err(|error| laravel::Error::msg(error.to_string()))?,
        None => Timestamp::now(),
    };
    // Carbon keeps microseconds
    let now = now.to_zoned_datetime(timezone.clone()).round(
        ZonedDateTimeRound::new()
            .smallest(Unit::Microsecond)
            .mode(RoundMode::Trunc),
    )?;
    let start_from = now.clone();
    let end_at = start_from.checked_add(Span::new().days(i64::from(network.schedule_window_days)))?;
    let stamp = to_db(&now);

    let all = load_content(network.id).await?;
    let content_items = ordered_content(&network, &all, options.force_reset, &now)?;

    if content_items.is_empty() && !all.iter().any(Item::is_pinned) {
        tracing::warn!(network_id = network.id, "no content found for network");
        return Ok(0);
    }

    let (starting_index, currently_airing) = if options.force_reset {
        (0, None)
    } else {
        (
            starting_content_index(&network, &content_items, &start_from).await?,
            airing_at(network.id, &start_from).await?,
        )
    };

    let pinned: Vec<&Item> = all.iter().filter(|item| item.is_pinned()).collect();

    db::transaction(async |_| {
        let programmes = NetworkProgramme::query().filter(NetworkProgramme::network_id.eq(network.id));
        if options.force_reset {
            // Wipe all programmes, past and future, and start completely fresh
            programmes.delete().await?;
        } else {
            // Clear future programmes (keep past for history)
            programmes
                .filter(NetworkProgramme::start_time.gt(to_db(&start_from)))
                .delete()
                .await?;
        }

        pre_place_pinned(
            &network,
            &pinned,
            &start_from,
            &end_at,
            currently_airing.as_ref(),
            timezone,
            stamp,
        )
        .await?;

        let pinned_programmes: Vec<ZonedDateTime> = NetworkProgramme::query()
            .filter(
                NetworkProgramme::network_id.eq(network.id)
                    & NetworkProgramme::pinned_start_time.is_not_null()
                    & NetworkProgramme::start_time.gt(to_db(&start_from)),
            )
            .order_by(NetworkProgramme::start_time.asc())
            .get()
            .await?
            .iter()
            .map(|programme| from_db(programme.start_time, timezone))
            .collect::<laravel::Result<_>>()?;

        let count = content_items.count();
        let (mut current_time, mut content_index) = match &currently_airing {
            // Start from the airing programme's end, with the item after it
            Some(airing) => {
                let mut index = starting_index;
                if let Some(found) = content_items.index_of(&airing.contentable_type, airing.contentable_id) {
                    index = found + 1;
                    if index >= count {
                        index = if network.loop_content { 0 } else { count };
                    }
                }
                (from_db(airing.end_time, timezone)?, index)
            }
            None => (start_from.clone(), starting_index),
        };

        // Pinned content only, or the rotation already ran out with Loop Content off
        if count == 0 || (!network.loop_content && content_index >= count) {
            touch_network(network.id, stamp).await?;
            return Ok(());
        }

        while is_before(&current_time, &end_at) {
            // A programme already starting at this time is kept: continue after it
            let existing = NetworkProgramme::query()
                .filter(
                    NetworkProgramme::network_id.eq(network.id) & NetworkProgramme::start_time.eq(to_db(&current_time)),
                )
                .order_by(NetworkProgramme::start_time.asc())
                .first()
                .await?;
            if let Some(existing) = existing {
                current_time = from_db(existing.end_time, timezone)?;
                if let Some(found) = content_items.index_of(&existing.contentable_type, existing.contentable_id) {
                    content_index = found + 1;
                    if content_index >= count {
                        if network.loop_content {
                            content_index = 0;
                        } else {
                            break;
                        }
                    }
                }
                continue;
            }

            let content = content_items.get(content_index)?;
            let duration = content_duration(content);

            // Placing this item would overrun the next pinned programme: skip to the pin
            let next_pinned = pinned_programmes.iter().find(|start| is_before(&current_time, start));
            if let Some(next_pinned) = next_pinned
                && is_before(
                    next_pinned,
                    &current_time.checked_add(SignedDuration::from_secs(duration))?,
                )
            {
                current_time = next_pinned.clone();
                continue;
            }

            let end_time = current_time.checked_add(SignedDuration::from_secs(duration))?;
            create_programme(network.id, content, &current_time, &end_time, duration, None, stamp).await?;
            current_time = end_time;

            content_index += 1;
            if content_index >= count {
                if network.loop_content {
                    content_index = 0;
                } else {
                    break;
                }
            }
        }

        touch_network(network.id, stamp).await
    })
    .await?;

    let generated = NetworkProgramme::query()
        .filter(NetworkProgramme::network_id.eq(network.id) & NetworkProgramme::start_time.ge(to_db(&start_from)))
        .count()
        .await?;
    tracing::info!(
        network_id = network.id,
        programmes = generated,
        "schedule generated for network"
    );

    Ok(generated)
}

/// `$network->networkContent()->with('contentable')->get()`: its rows by `sort_order` (as
/// the relation orders them), each with its channel or episode (and the episode's series).
async fn load_content(network_id: i64) -> laravel::Result<Vec<Item>> {
    let rows = NetworkContent::query()
        .filter(NetworkContent::network_id.eq(network_id))
        .order_by(NetworkContent::sort_order.asc())
        .get()
        .await?;

    let ids = |class: &str| -> Vec<i64> {
        rows.iter()
            .filter(|row| row.contentable_type == class)
            .map(|row| row.contentable_id)
            .collect()
    };
    let channel_ids = ids(CHANNEL_CLASS);
    let episode_ids = ids(EPISODE_CLASS);

    let mut contents: HashMap<(&str, i64), Arc<Content>> = HashMap::new();
    if !channel_ids.is_empty() {
        for channel in Channel::query()
            .filter(Channel::id.is_in(channel_ids) & Channel::is_aio_failover_clone.eq(false))
            .get()
            .await?
        {
            contents.insert(
                (CHANNEL_CLASS, channel.id),
                Arc::new(Content::Channel(Box::new(channel))),
            );
        }
    }
    if !episode_ids.is_empty() {
        let episodes = Episode::query()
            .filter(Episode::id.is_in(episode_ids) & Episode::is_aio_failover_clone.eq(false))
            .get()
            .await?;
        let series_ids: HashSet<i64> = episodes.iter().filter_map(|episode| episode.series_id).collect();
        let mut series: HashMap<i64, Series> = HashMap::new();
        if !series_ids.is_empty() {
            for one in Series::query().filter(Series::id.is_in(series_ids)).get().await? {
                series.insert(one.id, one);
            }
        }
        for episode in episodes {
            let parent = episode.series_id.and_then(|id| series.get(&id).cloned()).map(Box::new);
            contents.insert(
                (EPISODE_CLASS, episode.id),
                Arc::new(Content::Episode(Box::new(episode), parent)),
            );
        }
    }

    Ok(rows
        .into_iter()
        .map(|row| {
            let content = contents
                .get(&(row.contentable_type.as_str(), row.contentable_id))
                .cloned();
            Item { row, content }
        })
        .collect())
}

/// `getOrderedContent()`: the rotation, pinned items left out.
fn ordered_content(
    network: &Network,
    all: &[Item],
    force_reset: bool,
    now: &ZonedDateTime,
) -> laravel::Result<Rotation> {
    let mut unpinned: Vec<&Item> = all.iter().filter(|item| !item.is_pinned()).collect();
    if unpinned.is_empty() {
        return Ok(Rotation(Vec::new()));
    }

    Ok(match network.schedule_type.as_str() {
        "shuffle" => shuffle_content(&unpinned, network, force_reset, now),
        "manual" => Rotation(Vec::new()),
        // sortBy('sort_order') (stable), pluck('contentable') (reindexed), filter() (keys kept)
        _ => {
            unpinned.sort_by_key(|item| item.row.sort_order);
            Rotation(
                unpinned
                    .iter()
                    .enumerate()
                    .filter_map(|(key, item)| item.content.clone().map(|content| (key, content)))
                    .collect(),
            )
        }
    })
}

/// `shuffleContent()`: chains kept together as one unit, units repeated by weight, then a
/// shuffle seeded by the network and ISO week (or the current second on a forced reset).
fn shuffle_content(items: &[&Item], network: &Network, force_reset: bool, now: &ZonedDateTime) -> Rotation {
    let mut ordered: Vec<&Item> = items.iter().copied().filter(|item| item.content.is_some()).collect();
    ordered.sort_by_key(|item| (item.row.sort_order, item.row.id));

    let mut seen_chains = HashSet::new();
    let mut units: Vec<(i64, Vec<Arc<Content>>)> = Vec::new();
    for item in &ordered {
        let contents = |members: Vec<&&Item>| -> Vec<Arc<Content>> {
            members.iter().filter_map(|member| member.content.clone()).collect()
        };
        match item.row.chain_id {
            Some(chain_id) => {
                if !seen_chains.insert(chain_id) {
                    continue;
                }
                let members: Vec<&&Item> = ordered
                    .iter()
                    .filter(|other| other.row.chain_id == Some(chain_id))
                    .collect();
                // The lead (lowest sort_order) carries the chain's weight
                units.push((i64::from(members[0].row.weight).max(1), contents(members)));
            }
            None => units.push((i64::from(item.row.weight).max(1), contents(vec![item]))),
        }
    }

    let mut weighted: Vec<Vec<Arc<Content>>> = Vec::new();
    for (weight, contents) in units {
        for _ in 0..weight {
            weighted.push(contents.clone());
        }
    }

    let seed = if force_reset {
        crc32(format!("{}-reset-{}", network.id, now.timestamp().as_second()).as_bytes())
    } else {
        let week = now.date().iso_week_date();
        crc32(format!("{}-{}{:02}", network.id, week.year(), week.week()).as_bytes())
    };
    let mut random = MersenneTwister::new(seed);
    for i in (1..weighted.len()).rev() {
        let j = random.range(i as u32) as usize;
        weighted.swap(i, j);
    }

    Rotation(weighted.into_iter().flatten().enumerate().collect())
}

/// `determineStartingContentIndex()`: the airing programme's item, else the item after the
/// last programme to end, else the first.
async fn starting_content_index(
    network: &Network,
    items: &Rotation,
    start_from: &ZonedDateTime,
) -> laravel::Result<usize> {
    let count = items.count();
    if count == 0 {
        return Ok(0);
    }

    if let Some(current) = airing_at(network.id, start_from).await?
        && let Some(found) = items.index_of(&current.contentable_type, current.contentable_id)
    {
        return Ok(found);
    }

    // The relation's own orderBy('start_time') comes first, as PHP's query orders it
    let last = NetworkProgramme::query()
        .filter(NetworkProgramme::network_id.eq(network.id) & NetworkProgramme::end_time.le(to_db(start_from)))
        .order_by(NetworkProgramme::start_time.asc())
        .order_by(NetworkProgramme::end_time.desc())
        .first()
        .await?;
    if let Some(last) = last
        && let Some(found) = items.index_of(&last.contentable_type, last.contentable_id)
    {
        let next = found + 1;
        if next >= count {
            return Ok(0);
        }
        return Ok(next);
    }

    Ok(0)
}

/// The programme airing at `at`.
async fn airing_at(network_id: i64, at: &ZonedDateTime) -> laravel::Result<Option<NetworkProgramme>> {
    NetworkProgramme::query()
        .filter(
            NetworkProgramme::network_id.eq(network_id)
                & NetworkProgramme::start_time.le(to_db(at))
                & NetworkProgramme::end_time.gt(to_db(at)),
        )
        .order_by(NetworkProgramme::start_time.asc())
        .first()
        .await
}

/// `prePlacePinnedOccurrences()`: each pinned item at its weekday and time across the
/// window, the lower `sort_order` winning a collision (and the airing programme never
/// overlapped).
async fn pre_place_pinned(
    network: &Network,
    pinned: &[&Item],
    start_from: &ZonedDateTime,
    end_at: &ZonedDateTime,
    protected_current: Option<&NetworkProgramme>,
    timezone: &TimeZone,
    stamp: DateTime,
) -> laravel::Result<()> {
    if pinned.is_empty() {
        return Ok(());
    }

    let mut sorted = pinned.to_vec();
    sorted.sort_by_key(|item| item.row.sort_order);

    let mut occupied: Vec<(ZonedDateTime, ZonedDateTime)> = Vec::new();
    if let Some(current) = protected_current {
        occupied.push((
            from_db(current.start_time, timezone)?,
            from_db(current.end_time, timezone)?,
        ));
    }

    let mut day = start_from.start_of_day()?;
    while is_before(&day, end_at) {
        for item in &sorted {
            let day_name = item.row.pin_day_of_week.as_deref().unwrap_or_default().to_lowercase();
            let target = match day_name.as_str() {
                "sunday" => 0,
                "monday" => 1,
                "tuesday" => 2,
                "wednesday" => 3,
                "thursday" => 4,
                "friday" => 5,
                "saturday" => 6,
                _ => continue,
            };
            if day.weekday().to_sunday_zero_offset() != target {
                continue;
            }

            let time = item.row.pin_time_of_day.as_deref().unwrap_or_default();
            let mut parts = time.split(':');
            let hour = php::int(parts.next().unwrap_or_default());
            let minute = php::int(
                parts
                    .next()
                    .ok_or_else(|| laravel::Error::msg("Undefined array key 1"))?,
            );
            // setTime($hour, $minute, 0): wall-clock, overflowing into the next day as PHP's does
            let occurrence_start = day
                .date()
                .to_datetime(laravel::time::civil::Time::midnight())
                .checked_add(Span::new().hours(hour).minutes(minute))?
                .to_zoned_datetime(timezone.clone())?;

            if !is_before(start_from, &occurrence_start) || !is_before(&occurrence_start, end_at) {
                continue;
            }
            let Some(content) = &item.content else {
                continue;
            };

            let duration = content_duration(content);
            let occurrence_end = occurrence_start.checked_add(SignedDuration::from_secs(duration))?;

            let collision = occupied
                .iter()
                .any(|(start, end)| is_before(&occurrence_start, end) && is_before(start, &occurrence_end));
            if collision {
                tracing::warn!(
                    network_id = network.id,
                    content_id = content.id(),
                    pin_start = %to_db(&occurrence_start),
                    "pinned content collision skipped"
                );
                continue;
            }

            create_programme(
                network.id,
                content,
                &occurrence_start,
                &occurrence_end,
                duration,
                Some(to_db(&occurrence_start)),
                stamp,
            )
            .await?;
            occupied.push((occurrence_start, occurrence_end));
        }

        day = day.checked_add(Span::new().days(1))?;
    }

    Ok(())
}

/// `NetworkProgramme::create()`.
async fn create_programme(
    network_id: i64,
    content: &Content,
    start: &ZonedDateTime,
    end: &ZonedDateTime,
    duration: i64,
    pinned_start_time: Option<DateTime>,
    stamp: DateTime,
) -> laravel::Result<()> {
    NetworkProgramme::insert(vec![row!(NetworkProgramme {
        network_id: network_id,
        title: content_title(content)?,
        description: content_description(content)?,
        image: content_image(content)?,
        start_time: to_db(start),
        end_time: to_db(end),
        duration_seconds: duration as i32,
        contentable_type: content.class().to_string(),
        contentable_id: content.id(),
        pinned_start_time: pinned_start_time,
        created_at: Some(model_stamp(stamp)),
        updated_at: Some(model_stamp(stamp)),
    })])
    .await?;
    Ok(())
}

/// `$network->update(['schedule_generated_at' => Carbon::now()])`.
async fn touch_network(network_id: i64, stamp: DateTime) -> laravel::Result<()> {
    update!(Network::query().filter(Network::id.eq(network_id)) {
        schedule_generated_at: Some(stamp),
        updated_at: Some(model_stamp(stamp)),
    })
    .await?;
    Ok(())
}

/// A Carbon value as Eloquent writes and binds it: the wall-clock time to the second.
fn to_db(at: &ZonedDateTime) -> DateTime {
    at.datetime()
        .with()
        .subsec_nanosecond(0)
        .build()
        .unwrap_or_else(|_| at.datetime())
}

/// A wall-clock time for a model's `created_at`/`updated_at`, which take a `Timestamp`
/// whose UTC reading is the editor's wall-clock time (as `php_time::now()` gives).
fn model_stamp(at: DateTime) -> Timestamp {
    at.to_zoned_datetime(TimeZone::UTC)
        .map_or_else(|_| Timestamp::now(), |utc| utc.timestamp())
}

/// A stored wall-clock time as the Carbon Eloquent reads it.
fn from_db(at: DateTime, timezone: &TimeZone) -> laravel::Result<ZonedDateTime> {
    Ok(at.to_zoned_datetime(timezone.clone())?)
}

/// Carbon's `lt()`: the earlier instant.
fn is_before(left: &ZonedDateTime, right: &ZonedDateTime) -> bool {
    left.timestamp() < right.timestamp()
}

/// `getContentDuration()`, in seconds.
fn content_duration(content: &Content) -> i64 {
    let positive = |seconds: i64| if seconds > 0 { seconds } else { MINIMUM_DURATION_SECONDS };
    match content {
        Content::Episode(episode, _) => {
            let info = episode.info.as_ref();
            if let Some(seconds) = value_at(info, &["duration_secs"]).filter(|value| is_numeric(value)) {
                return positive(to_int(seconds));
            }
            positive(parse_duration(value_at(info, &["duration"])))
        }
        Content::Channel(channel) => {
            let info = channel.info.as_ref();
            if let Some(seconds) = value_at(info, &["duration_secs"]).filter(|value| is_numeric(value)) {
                return positive(to_int(seconds));
            }
            let parsed = parse_duration(value_at(info, &["duration"]));
            if parsed > 0 {
                return parsed;
            }
            let movie_data = channel.movie_data.as_ref();
            if let Some(seconds) = value_at(movie_data, &["info", "duration_secs"])
                && truthy(seconds)
                && is_numeric(seconds)
            {
                return positive(to_int(seconds));
            }
            positive(parse_duration(value_at(movie_data, &["info", "duration"])))
        }
    }
}

static HOURS_MINUTES_SECONDS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d+):(\d+):(\d+)\n?$").unwrap());
static MINUTES_SECONDS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d+):(\d+)\n?$").unwrap());

/// `parseDuration()`: a number of seconds, or `HH:MM:SS` / `MM:SS`.
fn parse_duration(duration: Option<&Value>) -> i64 {
    let Some(duration) = duration else {
        return 0;
    };
    if is_numeric(duration) {
        return to_int(duration);
    }
    let Value::String(text) = duration else {
        return 0;
    };
    let part = |captures: &regex::Captures, index: usize| php::int(&captures[index]);
    if let Some(captures) = HOURS_MINUTES_SECONDS.captures(text) {
        return part(&captures, 1) * 3600 + part(&captures, 2) * 60 + part(&captures, 3);
    }
    if let Some(captures) = MINUTES_SECONDS.captures(text) {
        return part(&captures, 1) * 60 + part(&captures, 2);
    }
    0
}

/// `getContentTitle()`.
fn content_title(content: &Content) -> laravel::Result<String> {
    match content {
        Content::Episode(episode, series) => match series {
            Some(series) => Ok(format!(
                "{} S{}E{}",
                series.name.as_deref().unwrap_or_default(),
                episode.season.unwrap_or(1),
                episode.episode_num.unwrap_or(1)
            )),
            None => episode.title.clone().ok_or_else(|| {
                laravel::Error::msg("getContentTitle(): Return value must be of type string, null returned")
            }),
        },
        Content::Channel(channel) => {
            // VOD: the metadata title over the display name (which may be a group name)
            if channel.is_vod.unwrap_or(false) {
                let info = channel.info.as_ref();
                let movie_data = channel.movie_data.as_ref();
                let title = value_at(info, &["o_name"])
                    .or_else(|| value_at(info, &["name"]))
                    .or_else(|| value_at(movie_data, &["info", "o_name"]))
                    .or_else(|| value_at(movie_data, &["info", "name"]));
                if let Some(title) = title.filter(|title| truthy(title)) {
                    return string_of(title);
                }
            }
            Ok(channel
                .name
                .clone()
                .or_else(|| channel.title.clone())
                .unwrap_or_else(|| "Unknown".into()))
        }
    }
}

/// `getContentDescription()`.
fn content_description(content: &Content) -> laravel::Result<Option<String>> {
    let value = match content {
        Content::Episode(episode, _) => value_at(episode.info.as_ref(), &["plot"])
            .cloned()
            .or_else(|| episode.plot.clone().map(Value::String)),
        Content::Channel(channel) => {
            let info = channel.info.as_ref();
            let movie_data = channel.movie_data.as_ref();
            value_at(info, &["plot"])
                .or_else(|| value_at(info, &["description"]))
                .or_else(|| value_at(movie_data, &["info", "plot"]))
                .or_else(|| value_at(movie_data, &["info", "description"]))
                .cloned()
        }
    };
    value.as_ref().map(string_of).transpose()
}

/// `getContentImage()`: for VOD, the poster over the channel logo.
fn content_image(content: &Content) -> laravel::Result<Option<String>> {
    let column = |value: &Option<String>| value.clone().map(Value::String);
    let value = match content {
        Content::Episode(episode, series) => {
            let info = episode.info.as_ref();
            let image = column(&episode.cover)
                .or_else(|| value_at(info, &["movie_image"]).cloned())
                .or_else(|| value_at(info, &["cover_big"]).cloned())
                .or_else(|| value_at(info, &["stream_icon"]).cloned());
            // empty(): the series cover stands in
            match series {
                Some(series) if !image.as_ref().is_some_and(truthy) => column(&series.cover),
                _ => image,
            }
        }
        Content::Channel(channel) => {
            let info = channel.info.as_ref();
            let movie_data = channel.movie_data.as_ref();
            let poster = || {
                value_at(info, &["cover_big"])
                    .or_else(|| value_at(info, &["movie_image"]))
                    .or_else(|| value_at(movie_data, &["info", "cover_big"]))
                    .or_else(|| value_at(movie_data, &["info", "movie_image"]))
                    .cloned()
            };
            let logo = || column(&channel.logo).or_else(|| column(&channel.logo_internal));
            if channel.is_vod.unwrap_or(false) {
                poster().or_else(logo)
            } else {
                logo()
                    .or_else(|| value_at(movie_data, &["info", "cover_big"]).cloned())
                    .or_else(|| value_at(movie_data, &["info", "movie_image"]).cloned())
                    .or_else(|| value_at(info, &["cover_big"]).cloned())
                    .or_else(|| value_at(info, &["movie_image"]).cloned())
            }
        }
    };
    value.as_ref().map(string_of).transpose()
}

/// `$array['a']['b'] ?? null` on a decoded JSON column: the value when it is set.
fn value_at<'a>(value: Option<&'a Value>, path: &[&str]) -> Option<&'a Value> {
    let mut current = value?;
    for key in path {
        current = current.as_object()?.get(*key)?;
    }
    (!current.is_null()).then_some(current)
}

/// A value returned where PHP declares `string`: scalars coerce, arrays are a TypeError.
fn string_of(value: &Value) -> laravel::Result<String> {
    match value {
        Value::Array(_) | Value::Object(_) => Err(laravel::Error::msg(
            "Return value must be of type ?string, array returned",
        )),
        other => Ok(php::to_string(other)),
    }
}

/// PHP's `is_numeric()`.
fn is_numeric(value: &Value) -> bool {
    match value {
        Value::Number(_) => true,
        Value::String(text) => php::numeric(text).is_some(),
        _ => false,
    }
}

/// PHP's `(int)` of a numeric value.
fn to_int(value: &Value) -> i64 {
    match value {
        Value::Number(number) => number.as_i64().unwrap_or_else(|| number.as_f64().unwrap_or(0.0) as i64),
        Value::String(text) => php::int(text),
        Value::Bool(flag) => i64::from(*flag),
        _ => 0,
    }
}

/// PHP truthiness of a decoded JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !php::falsy(text),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    }
}

/// PHP's `crc32()`.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// PHP's seeded Mt19937 (`mt_srand($seed)`), for `mt_rand(0, $max)`.
struct MersenneTwister {
    state: [u32; 624],
    index: usize,
}

impl MersenneTwister {
    fn new(seed: u32) -> Self {
        let mut state = [0u32; 624];
        state[0] = seed;
        for i in 1..624 {
            state[i] = 1_812_433_253u32
                .wrapping_mul(state[i - 1] ^ (state[i - 1] >> 30))
                .wrapping_add(i as u32);
        }
        Self { state, index: 624 }
    }

    fn reload(&mut self) {
        for i in 0..624 {
            let mixed = (self.state[i] & 0x8000_0000) | (self.state[(i + 1) % 624] & 0x7FFF_FFFF);
            let mut next = self.state[(i + 397) % 624] ^ (mixed >> 1);
            if self.state[(i + 1) % 624] & 1 == 1 {
                next ^= 0x9908_B0DF;
            }
            self.state[i] = next;
        }
        self.index = 0;
    }

    fn next(&mut self) -> u32 {
        if self.index >= 624 {
            self.reload();
        }
        let mut value = self.state[self.index];
        self.index += 1;
        value ^= value >> 11;
        value ^= (value << 7) & 0x9D2C_5680;
        value ^= (value << 15) & 0xEFC6_0000;
        value ^ (value >> 18)
    }

    /// `mt_rand(0, $max)`: PHP's unbiased 32-bit range (rejecting the modulo's tail).
    fn range(&mut self, max: u32) -> u32 {
        let result = self.next();
        if max == u32::MAX {
            return result;
        }
        let size = max + 1;
        if size & (size - 1) == 0 {
            return result & (size - 1);
        }
        let limit = u32::MAX - (u32::MAX % size) - 1;
        let mut result = result;
        while result > limit {
            result = self.next();
        }
        result % size
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn matches_php_crc32() {
        assert_eq!(crc32(b"5-202649"), 1_880_954_619);
        assert_eq!(crc32(b"12-reset-1764800000"), 47_270_270);
    }

    #[test]
    fn matches_php_mt_rand() {
        // mt_srand(crc32("5-202649")); mt_rand(0, $i) for $i = 20..1
        let mut random = MersenneTwister::new(1_880_954_619);
        let drawn: Vec<u32> = (1..=20).rev().map(|i| random.range(i)).collect();
        assert_eq!(drawn, [20, 15, 0, 14, 9, 10, 3, 8, 12, 8, 5, 9, 8, 6, 1, 5, 0, 0, 2, 0]);

        // mt_srand(3); mt_rand(0, 4294967294), mt_rand(0, 6), mt_rand(0, 2147483647)
        let mut random = MersenneTwister::new(3);
        assert_eq!(random.range(4_294_967_294), 2_365_658_986);
        assert_eq!(random.range(6), 3);
        assert_eq!(random.range(2_147_483_647), 893_988_089);
    }

    #[test]
    fn parses_durations_as_php() {
        assert_eq!(parse_duration(Some(&json!("01:02:03"))), 3723);
        assert_eq!(parse_duration(Some(&json!("45:10"))), 2710);
        assert_eq!(parse_duration(Some(&json!(" 90.7"))), 90);
        assert_eq!(parse_duration(Some(&json!("1e3"))), 1000);
        assert_eq!(parse_duration(Some(&json!("90 min"))), 0);
        assert_eq!(parse_duration(Some(&json!(true))), 0);
        assert_eq!(parse_duration(None), 0);
    }
}
