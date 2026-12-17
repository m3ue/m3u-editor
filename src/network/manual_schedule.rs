//! The Schedule Builder of a manual network (`ManualScheduleBuilder`): a day's programmes kept
//! as a list in `sort_order`, timed from the start of the day in the browser's timezone, with
//! pinned programmes held at their own start.
//!
//! The panel stored the builder's times as UTC wall-clock readings while the generator, the
//! guide and the broadcast read `network_programmes` in the editor's timezone, so a builder
//! schedule ran shifted whenever the app timezone wasn't UTC. These read and write the
//! editor's wall clock throughout, as the generator does.

use std::collections::HashMap;

use laravel::db::{self, col};
use laravel::model::{row, update};
use laravel::prelude::*;
use laravel::time::civil::{self, DateTime};
use laravel::time::tz::TimeZone;
use laravel::time::{Span, Timestamp, ZonedDateTime};
use serde::Serialize;
use serde_json::Value;

use crate::models::{Channel, Episode, NetworkProgramme, Series};
use crate::support::{app_time, json as php_json};

pub const CHANNEL_CLASS: &str = "App\\Models\\Channel";
pub const EPISODE_CLASS: &str = "App\\Models\\Episode";

/// The length of an item whose duration isn't known.
const DEFAULT_DURATION: i64 = 1800;
/// Movies and episodes per page of the whole library (`getMediaPool()`).
const POOL_PAGE: u64 = 50;

/// The network the builder edits.
#[derive(Clone, Debug)]
pub struct Builder {
    pub network_id: i64,
    pub user_id: i64,
    pub gap_seconds: i64,
    pub schedule_window_days: i64,
    pub media_playlist_id: Option<i64>,
    /// The editor's timezone, which the `timestamp(0)` columns are in.
    pub zone: TimeZone,
}

/// A day of the browser's calendar as the editor's wall clock bounds it (`startOfDay()` to
/// `endOfDay()`, to the second as the columns hold them).
#[derive(Clone, Debug)]
pub struct Day {
    pub date: civil::Date,
    pub browser: TimeZone,
    pub start: DateTime,
    pub end: DateTime,
}

/// `resolveTimezone()`: the browser's timezone, else UTC.
pub fn browser_zone(name: &str) -> TimeZone {
    TimeZone::get(name).unwrap_or(TimeZone::UTC)
}

impl Builder {
    /// The day `date` (`Y-m-d`) in `browser`, or `None` when the date isn't one.
    pub fn day(&self, date: &str, browser: &TimeZone) -> Option<Day> {
        let date: civil::Date = date.parse().ok()?;
        let local = date
            .to_datetime(civil::Time::midnight())
            .to_zoned_datetime(browser.clone())
            .ok()?;
        let next = local.checked_add(Span::new().days(1)).ok()?;
        let end = next.checked_sub(Span::new().seconds(1)).ok()?;
        Some(Day {
            date,
            browser: browser.clone(),
            start: local.with_time_zone(self.zone.clone()).datetime(),
            end: end.with_time_zone(self.zone.clone()).datetime(),
        })
    }

    fn zoned(&self, at: DateTime) -> laravel::Result<ZonedDateTime> {
        Ok(at.to_zoned_datetime(self.zone.clone())?)
    }

    /// `$at->copy()->addSeconds($seconds)` on a stored wall-clock time.
    fn add_seconds(&self, at: DateTime, seconds: i64) -> laravel::Result<DateTime> {
        Ok(self.zoned(at)?.checked_add(Span::new().seconds(seconds))?.datetime())
    }

    /// `addDays()` on a stored wall-clock time: the same reading `days` days on.
    fn add_days(&self, at: DateTime, days: i64) -> laravel::Result<DateTime> {
        Ok(self.zoned(at)?.checked_add(Span::new().days(days))?.datetime())
    }

    fn stamp(&self) -> Timestamp {
        app_time::to_second(app_time::now(&self.zone))
    }

    fn now(&self) -> DateTime {
        app_time::column(app_time::instant(), &self.zone)
    }

    /// The day's programmes in list order.
    async fn programmes(&self, day: &Day) -> laravel::Result<Vec<NetworkProgramme>> {
        NetworkProgramme::query()
            .filter(
                NetworkProgramme::network_id.eq(self.network_id)
                    & NetworkProgramme::start_time.ge(day.start)
                    & NetworkProgramme::start_time.lt(day.end),
            )
            .order_by(NetworkProgramme::sort_order.asc())
            .get()
            .await
    }

    async fn programme(&self, id: i64) -> laravel::Result<Option<NetworkProgramme>> {
        NetworkProgramme::query()
            .filter(NetworkProgramme::id.eq(id) & NetworkProgramme::network_id.eq(self.network_id))
            .first()
            .await
    }

    /// `recalculateTimes()`: walks the day in `sort_order`, each programme starting at the
    /// previous one's end plus the gap (the first at the start of the day), or at its pin.
    pub async fn recalculate(&self, day: &Day) -> laravel::Result<()> {
        let programmes = self.programmes(day).await?;
        let stamp = self.stamp();
        let mut cursor = day.start;
        for (index, programme) in programmes.iter().enumerate() {
            let start = match programme.pinned_start_time {
                Some(pinned) => pinned,
                None if index == 0 => cursor,
                None => self.add_seconds(cursor, self.gap_seconds)?,
            };
            let end = self.add_seconds(start, i64::from(programme.duration_seconds))?;
            update!(NetworkProgramme::query().filter(NetworkProgramme::id.eq(programme.id)) {
                start_time: start,
                end_time: end,
                updated_at: Some(stamp),
            })
            .await?;
            cursor = end;
        }
        Ok(())
    }

    /// `$network->update(['schedule_generated_at' => Carbon::now()])`.
    async fn touch(&self) -> laravel::Result<()> {
        db::table("networks")
            .filter(col("id").eq(self.network_id))
            .update(
                db::Values::new()
                    .set("schedule_generated_at", self.now())
                    .set("updated_at", self.now()),
            )
            .await?;
        Ok(())
    }

    /// `getScheduleForDate()`.
    pub async fn schedule(&self, day: &Day) -> laravel::Result<Vec<Programme>> {
        self.programmes(day)
            .await?
            .into_iter()
            .map(|programme| self.format(programme, &day.browser))
            .collect()
    }

    /// `formatProgrammeResponse()`: the programme with its times in the browser's timezone.
    fn format(&self, programme: NetworkProgramme, browser: &TimeZone) -> laravel::Result<Programme> {
        let start = self.zoned(programme.start_time)?;
        let end = self.zoned(programme.end_time)?;
        let (local_start, local_end) = (
            start.with_time_zone(browser.clone()),
            end.with_time_zone(browser.clone()),
        );
        let pinned = match programme.pinned_start_time {
            Some(pinned) => Some(
                self.zoned(pinned)?
                    .with_time_zone(browser.clone())
                    .strftime("%H:%M")
                    .to_string(),
            ),
            None => None,
        };
        Ok(Programme {
            id: programme.id,
            title: programme.title,
            description: programme.description,
            image: programme.image,
            start_time: iso8601(&start),
            end_time: iso8601(&end),
            duration_seconds: i64::from(programme.duration_seconds),
            contentable_type: programme.contentable_type,
            contentable_id: programme.contentable_id,
            sort_order: i64::from(programme.sort_order),
            is_pinned: pinned.is_some(),
            pinned_start_time: pinned,
            start_hour: i64::from(local_start.hour()),
            start_minute: i64::from(local_start.minute()),
            end_hour: i64::from(local_end.hour()),
            end_minute: i64::from(local_end.minute()),
        })
    }

    /// `reorderProgrammes()`: the programmes renumbered in the order given.
    pub async fn reorder(&self, day: &Day, ids: &[i64]) -> laravel::Result<()> {
        for (index, id) in ids.iter().enumerate() {
            update!(NetworkProgramme::query().filter(
                NetworkProgramme::id.eq(*id) & NetworkProgramme::network_id.eq(self.network_id)
            ) {
                sort_order: index as i32,
            })
            .await?;
        }
        self.recalculate(day).await?;
        self.touch().await
    }

    /// `pinProgrammeTime()`: pins the programme to `time` (`H:i` in the browser's timezone) on
    /// the day, or unpins it. False when the programme isn't the network's.
    pub async fn pin(&self, day: &Day, id: i64, time: Option<&str>) -> laravel::Result<bool> {
        let Some(programme) = self.programme(id).await? else {
            return Ok(false);
        };
        let stamp = self.stamp();
        match time.filter(|time| !time.is_empty()) {
            Some(time) => {
                let time: civil::Time = time.parse().ok().or_abort(422)?;
                let pinned = day
                    .date
                    .to_datetime(time)
                    .to_zoned_datetime(day.browser.clone())?
                    .with_time_zone(self.zone.clone())
                    .datetime();
                let end = self.add_seconds(pinned, i64::from(programme.duration_seconds))?;
                update!(NetworkProgramme::query().filter(NetworkProgramme::id.eq(id)) {
                    pinned_start_time: Some(pinned),
                    start_time: pinned,
                    end_time: end,
                    updated_at: Some(stamp),
                })
                .await?;
            }
            None => {
                update!(NetworkProgramme::query().filter(NetworkProgramme::id.eq(id)) {
                    pinned_start_time: None,
                    updated_at: Some(stamp),
                })
                .await?;
            }
        }
        self.recalculate(day).await?;
        self.touch().await?;
        Ok(true)
    }

    /// `addProgramme()` (at the end of the day) and `insertAfterProgramme()` (after `after`).
    pub async fn add(&self, day: &Day, item: &Contentable, after: Option<i64>) -> laravel::Result<Added> {
        let sort_order = match after {
            Some(after) => {
                let Some(after) = self.programme(after).await? else {
                    return Ok(Added::ProgrammeMissing);
                };
                let sort_order = after.sort_order + 1;
                // Shift the later programmes down a place
                NetworkProgramme::query()
                    .filter(
                        NetworkProgramme::network_id.eq(self.network_id)
                            & NetworkProgramme::start_time.ge(day.start)
                            & NetworkProgramme::start_time.lt(day.end)
                            & NetworkProgramme::sort_order.ge(sort_order),
                    )
                    .increment(NetworkProgramme::sort_order, 1)
                    .updated_at(Some(self.stamp()))
                    .await?;
                sort_order
            }
            None => {
                let last = self
                    .programmes(day)
                    .await?
                    .iter()
                    .map(|programme| programme.sort_order)
                    .max();
                last.map_or(0, |last| last + 1)
            }
        };
        self.ensure_content(item).await?;
        let pool = item.pool_item();
        let stamp = self.stamp();
        // A temporary start at the start of the day, which the recalculation replaces
        NetworkProgramme::insert(vec![row!(NetworkProgramme {
            network_id: self.network_id,
            title: pool.title,
            description: item.description(),
            image: pool.image,
            start_time: day.start,
            end_time: self.add_seconds(day.start, pool.duration_seconds)?,
            duration_seconds: pool.duration_seconds as i32,
            contentable_type: pool.contentable_type,
            contentable_id: pool.contentable_id,
            sort_order: sort_order,
            created_at: Some(stamp),
            updated_at: Some(stamp),
        })])
        .await?;
        self.recalculate(day).await?;
        self.touch().await?;
        Ok(Added::Done)
    }

    /// Keeps the item in the network's content (`max('sort_order') ?? 0`, plus one).
    async fn ensure_content(&self, item: &Contentable) -> laravel::Result<()> {
        let (class, id) = (item.class(), item.id());
        let present = db::table("network_content")
            .filter(
                col("network_id").eq(self.network_id)
                    & col("contentable_type").eq(class)
                    & col("contentable_id").eq(id),
            )
            .exists()
            .await?;
        if present {
            return Ok(());
        }
        let max: i32 = db::table("network_content")
            .filter(col("network_id").eq(self.network_id))
            .order_by(col("sort_order").desc())
            .value::<i32>("sort_order")
            .await?
            .unwrap_or(0);
        let now = self.now();
        db::table("network_content")
            .insert(
                db::Values::new()
                    .set("network_id", self.network_id)
                    .set("contentable_type", class)
                    .set("contentable_id", id)
                    .set("sort_order", max + 1)
                    .set("weight", 1)
                    .set("created_at", now)
                    .set("updated_at", now),
            )
            .await?;
        Ok(())
    }

    /// `removeProgramme()`: false when it isn't the network's.
    pub async fn remove(&self, day: &Day, id: i64) -> laravel::Result<bool> {
        if self.programme(id).await?.is_none() {
            return Ok(false);
        }
        NetworkProgramme::query()
            .filter(NetworkProgramme::id.eq(id))
            .delete()
            .await?;
        self.recalculate(day).await?;
        Ok(true)
    }

    /// `clearDay()`: the number of programmes removed.
    pub async fn clear(&self, day: &Day) -> laravel::Result<u64> {
        NetworkProgramme::query()
            .filter(
                NetworkProgramme::network_id.eq(self.network_id)
                    & NetworkProgramme::start_time.ge(day.start)
                    & NetworkProgramme::start_time.lt(day.end),
            )
            .delete()
            .await
    }

    /// `copyDaySchedule()`: replaces the target day with a copy of the source day, its times
    /// and pins moved by the days between them. The number copied, `None` when the source day
    /// is empty.
    pub async fn copy(&self, source: &Day, target: &Day) -> laravel::Result<Option<usize>> {
        let programmes = self.programmes(source).await?;
        if programmes.is_empty() {
            return Ok(None);
        }
        let days = (target.date - source.date).get_days() as i64;
        self.clear(target).await?;
        let copied = programmes.len();
        let stamp = self.stamp();
        for programme in programmes {
            let pinned = match programme.pinned_start_time {
                Some(pinned) => Some(self.add_days(pinned, days)?),
                None => None,
            };
            self.insert_copy(
                &programme,
                self.add_days(programme.start_time, days)?,
                self.add_days(programme.end_time, days)?,
                pinned,
                stamp,
            )
            .await?;
        }
        self.touch().await?;
        Ok(Some(copied))
    }

    async fn insert_copy(
        &self,
        programme: &NetworkProgramme,
        start: DateTime,
        end: DateTime,
        pinned: Option<DateTime>,
        stamp: Timestamp,
    ) -> laravel::Result<()> {
        NetworkProgramme::insert(vec![row!(NetworkProgramme {
            network_id: self.network_id,
            title: programme.title.clone(),
            description: programme.description.clone(),
            image: programme.image.clone(),
            start_time: start,
            end_time: end,
            duration_seconds: programme.duration_seconds,
            contentable_type: programme.contentable_type.clone(),
            contentable_id: programme.contentable_id,
            sort_order: programme.sort_order,
            pinned_start_time: pinned,
            created_at: Some(stamp),
            updated_at: Some(stamp),
        })])
        .await?;
        Ok(())
    }

    /// `applyWeeklyTemplate()`: the first week from today repeated across the schedule window,
    /// replacing what follows it.
    pub async fn apply_weekly_template(&self) -> laravel::Result<Template> {
        if self.schedule_window_days <= 7 {
            return Ok(Template::OneWeek);
        }
        let today = self.zoned(self.now())?.start_of_day()?;
        let template_start = today.datetime();
        let template_end = self.add_days(template_start, 7)?;
        // In start order, not `sort_order`, which restarts each day
        let programmes = NetworkProgramme::query()
            .filter(
                NetworkProgramme::network_id.eq(self.network_id)
                    & NetworkProgramme::start_time.ge(template_start)
                    & NetworkProgramme::start_time.lt(template_end),
            )
            .order_by(NetworkProgramme::start_time.asc())
            .order_by(NetworkProgramme::sort_order.asc())
            .get()
            .await?;
        if programmes.is_empty() {
            return Ok(Template::Empty);
        }
        NetworkProgramme::query()
            .filter(NetworkProgramme::network_id.eq(self.network_id) & NetworkProgramme::start_time.ge(template_end))
            .delete()
            .await?;
        let weeks = (self.schedule_window_days - 7 + 6) / 7;
        let window_end = self.add_days(template_start, self.schedule_window_days)?;
        let stamp = self.stamp();
        let mut created = 0;
        for week in 1..=weeks {
            for programme in &programmes {
                let start = self.add_days(programme.start_time, week * 7)?;
                if start > window_end {
                    break;
                }
                let end = self.add_days(programme.end_time, week * 7)?;
                let pinned = match programme.pinned_start_time {
                    Some(pinned) => Some(self.add_days(pinned, week * 7)?),
                    None => None,
                };
                self.insert_copy(programme, start, end, pinned, stamp).await?;
                created += 1;
            }
        }
        self.touch().await?;
        Ok(Template::Applied(created))
    }

    /// `getNowPlaying()`.
    pub async fn now_playing(&self) -> laravel::Result<NowPlaying> {
        let now = self.now();
        let current = NetworkProgramme::query()
            .filter(
                NetworkProgramme::network_id.eq(self.network_id)
                    & NetworkProgramme::start_time.le(now)
                    & NetworkProgramme::end_time.gt(now),
            )
            .order_by(NetworkProgramme::start_time.asc())
            .first()
            .await?;
        if let Some(programme) = current {
            return Ok(NowPlaying {
                status: "playing".to_owned(),
                title: Some(programme.title),
                end_time: Some(iso8601(&self.zoned(programme.end_time)?)),
                next_title: None,
                next_start: None,
            });
        }
        let next = NetworkProgramme::query()
            .filter(NetworkProgramme::network_id.eq(self.network_id) & NetworkProgramme::start_time.gt(now))
            .order_by(NetworkProgramme::start_time.asc())
            .first()
            .await?;
        Ok(match next {
            Some(programme) => NowPlaying {
                status: "gap".to_owned(),
                title: None,
                end_time: None,
                next_title: Some(programme.title),
                next_start: Some(iso8601(&self.zoned(programme.start_time)?)),
            },
            None => NowPlaying {
                status: "empty".to_owned(),
                title: None,
                end_time: None,
                next_title: None,
                next_start: None,
            },
        })
    }

    /// The user's movie or episode to schedule (`Episode::find()`/`Channel::find()`, kept to
    /// the user's own, where the panel took any id).
    pub async fn find_contentable(&self, class: &str, id: i64) -> laravel::Result<Option<Contentable>> {
        if class == EPISODE_CLASS {
            let Some(episode) = Episode::query()
                .filter(Episode::id.eq(id) & Episode::user_id.eq(self.user_id))
                .first()
                .await?
            else {
                return Ok(None);
            };
            let series = series_names(episode.series_id.into_iter().collect()).await?;
            let name = episode.series_id.and_then(|id| series.get(&id).cloned());
            return Ok(Some(Contentable::Episode(Box::new(episode), name)));
        }
        Ok(Channel::query()
            .filter(Channel::id.eq(id) & Channel::user_id.eq(self.user_id))
            .first()
            .await?
            .map(|channel| Contentable::Movie(Box::new(channel))))
    }

    /// `getMediaPool()`: the network's content, or with `all` a page of its media server's
    /// movies and episodes (`search`ed by title, or an episode's series name).
    pub async fn media_pool(&self, all: bool, search: &str, page: u64) -> laravel::Result<MediaPool> {
        if !all {
            let content = db::table("network_content")
                .filter(col("network_id").eq(self.network_id))
                .select(["contentable_type", "contentable_id"])
                .order_by(col("sort_order").asc())
                .get::<(String, i64)>()
                .await?;
            let found = contentables(&content).await?;
            return Ok(MediaPool {
                items: content
                    .iter()
                    .filter_map(|(class, id)| found.get(&(class.clone(), *id)))
                    .map(Contentable::pool_item)
                    .collect(),
                has_more: false,
            });
        }
        let Some(playlist_id) = self.media_playlist_id else {
            return Ok(MediaPool {
                items: Vec::new(),
                has_more: false,
            });
        };
        let search = search.trim().to_lowercase();
        let offset = page.saturating_sub(1) * POOL_PAGE;
        let pattern = format!("%{search}%");
        let mut movies = Channel::query().filter(
            Channel::playlist_id.eq(playlist_id)
                & Channel::movie_data.is_not_null()
                & Channel::is_aio_failover_clone.eq(false),
        );
        if !search.is_empty() {
            movies = movies.filter(col("title").like(pattern.as_str()));
        }
        let movies = movies
            .order_by(Channel::title.asc())
            .offset(offset)
            .limit(POOL_PAGE)
            .get()
            .await?;
        let series_ids: Vec<i64> = db::table("series")
            .filter(col("playlist_id").eq(playlist_id))
            .pluck("id")
            .await?;
        let mut episodes =
            Episode::query().filter(Episode::series_id.is_in(series_ids) & Episode::is_aio_failover_clone.eq(false));
        if !search.is_empty() {
            let matching_series: Vec<i64> = db::table("series")
                .filter(col("playlist_id").eq(playlist_id) & col("name").like(pattern.as_str()))
                .pluck("id")
                .await?;
            episodes = episodes.filter(col("title").like(pattern.as_str()) | Episode::series_id.is_in(matching_series));
        }
        let episodes = episodes
            .order_by(Episode::title.asc())
            .offset(offset)
            .limit(POOL_PAGE)
            .get()
            .await?;
        let has_more = movies.len() as u64 == POOL_PAGE || episodes.len() as u64 == POOL_PAGE;
        let series = series_names(episodes.iter().filter_map(|episode| episode.series_id).collect()).await?;
        let mut items: Vec<PoolItem> = movies
            .into_iter()
            .map(|channel| Contentable::Movie(Box::new(channel)).pool_item())
            .collect();
        items.extend(episodes.into_iter().map(|episode| {
            let name = episode.series_id.and_then(|id| series.get(&id).cloned());
            Contentable::Episode(Box::new(episode), name).pool_item()
        }));
        // `sortBy('title')`, stable
        items.sort_by(|left, right| left.title.cmp(&right.title));
        Ok(MediaPool { items, has_more })
    }
}

/// `toIso8601String()`.
fn iso8601(at: &ZonedDateTime) -> String {
    at.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string()
}

pub enum Added {
    Done,
    ProgrammeMissing,
}

pub enum Template {
    OneWeek,
    Empty,
    Applied(usize),
}

/// A programme as the builder lists it.
#[derive(Serialize, Clone, Debug)]
pub struct Programme {
    pub id: i64,
    pub title: String,
    pub description: Option<String>,
    pub image: Option<String>,
    pub start_time: String,
    pub end_time: String,
    pub duration_seconds: i64,
    pub contentable_type: String,
    pub contentable_id: i64,
    pub sort_order: i64,
    pub pinned_start_time: Option<String>,
    pub is_pinned: bool,
    pub start_hour: i64,
    pub start_minute: i64,
    pub end_hour: i64,
    pub end_minute: i64,
}

/// A movie or episode of the media pool (`formatMediaItem()`).
#[derive(Serialize, Clone, Debug)]
pub struct PoolItem {
    pub id: i64,
    /// `movie` or `episode`.
    pub r#type: String,
    pub contentable_type: String,
    pub contentable_id: i64,
    pub title: String,
    pub duration_seconds: i64,
    pub duration_display: String,
    pub image: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct MediaPool {
    pub items: Vec<PoolItem>,
    pub has_more: bool,
}

/// The status pill: `playing`, `gap` (nothing on, with what's next) or `empty`.
#[derive(Serialize, Clone, Debug)]
pub struct NowPlaying {
    pub status: String,
    pub title: Option<String>,
    pub end_time: Option<String>,
    pub next_title: Option<String>,
    pub next_start: Option<String>,
}

/// A movie (a VOD channel) or an episode with its series' name.
pub enum Contentable {
    Movie(Box<Channel>),
    Episode(Box<Episode>, Option<String>),
}

impl Contentable {
    fn class(&self) -> &'static str {
        match self {
            Contentable::Movie(_) => CHANNEL_CLASS,
            Contentable::Episode(..) => EPISODE_CLASS,
        }
    }

    fn id(&self) -> i64 {
        match self {
            Contentable::Movie(channel) => channel.id,
            Contentable::Episode(episode, _) => episode.id,
        }
    }

    /// `formatMediaItem()`.
    pub fn pool_item(&self) -> PoolItem {
        let (title, mut duration, image) = match self {
            Contentable::Episode(episode, series) => {
                let title = match series {
                    Some(series) => format!(
                        "{series} S{}E{}",
                        episode.season.unwrap_or(1),
                        episode.episode_num.unwrap_or(1)
                    ),
                    None => episode.title.clone().unwrap_or_default(),
                };
                let info = episode.info.as_ref();
                let mut duration = int_at(info, &["duration_secs"]);
                if duration <= 0 {
                    duration = crate::network::schedule::parse_duration(at(info, &["duration"]));
                }
                let image = episode
                    .cover
                    .clone()
                    .or_else(|| string_at(info, &["movie_image"]))
                    .or_else(|| string_at(info, &["cover_big"]));
                (title, duration, image)
            }
            Contentable::Movie(channel) => {
                let title = channel
                    .name
                    .clone()
                    .or_else(|| channel.title.clone())
                    .unwrap_or_else(|| "Unknown".to_owned());
                let (info, movie_data) = (channel.info.as_ref(), channel.movie_data.as_ref());
                let mut duration = int_at(info, &["duration_secs"]);
                if duration <= 0 {
                    duration = crate::network::schedule::parse_duration(at(info, &["duration"]));
                }
                if duration <= 0 {
                    duration = int_at(movie_data, &["info", "duration_secs"]);
                }
                if duration <= 0 {
                    duration = crate::network::schedule::parse_duration(at(movie_data, &["info", "duration"]));
                }
                let image = channel
                    .logo
                    .clone()
                    .or_else(|| channel.logo_internal.clone())
                    .or_else(|| string_at(movie_data, &["info", "cover_big"]))
                    .or_else(|| string_at(movie_data, &["info", "movie_image"]));
                (title, duration, image)
            }
        };
        if duration <= 0 {
            duration = DEFAULT_DURATION;
        }
        let is_episode = matches!(self, Contentable::Episode(..));
        PoolItem {
            id: self.id(),
            r#type: if is_episode { "episode" } else { "movie" }.to_owned(),
            contentable_type: self.class().to_owned(),
            contentable_id: self.id(),
            title,
            duration_seconds: duration,
            duration_display: format_duration(duration),
            image,
        }
    }

    /// The programme's description: an episode's `info.plot` or plot, a movie's
    /// `movie_data.info.plot`.
    fn description(&self) -> Option<String> {
        match self {
            Contentable::Episode(episode, _) => {
                string_at(episode.info.as_ref(), &["plot"]).or_else(|| episode.plot.clone())
            }
            Contentable::Movie(channel) => string_at(channel.movie_data.as_ref(), &["info", "plot"]),
        }
    }
}

/// The value at `path`, when it's there and not null.
fn at<'a>(value: Option<&'a Value>, path: &[&str]) -> Option<&'a Value> {
    path.iter()
        .try_fold(value?, |value, key| value.get(*key))
        .filter(|value| !value.is_null())
}

/// `(int) ($value[...] ?? 0)`.
fn int_at(value: Option<&Value>, path: &[&str]) -> i64 {
    at(value, path).map(php_json::int).unwrap_or(0)
}

fn string_at(value: Option<&Value>, path: &[&str]) -> Option<String> {
    at(value, path).map(|value| match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    })
}

/// `formatDuration()`: `1h 5m`, or `45m` under an hour.
pub fn format_duration(seconds: i64) -> String {
    let (hours, minutes) = (seconds / 3600, seconds % 3600 / 60);
    if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m")
    }
}

/// The network content's movies and episodes, by class and id (failover clones stay hidden,
/// as the models' scope hides them).
async fn contentables(items: &[(String, i64)]) -> laravel::Result<HashMap<(String, i64), Contentable>> {
    let ids = |class: &str| -> Vec<i64> {
        items
            .iter()
            .filter(|(item_class, _)| item_class == class)
            .map(|(_, id)| *id)
            .collect()
    };
    let mut found = HashMap::new();
    let movie_ids = ids(CHANNEL_CLASS);
    if !movie_ids.is_empty() {
        for channel in Channel::query()
            .filter(Channel::id.is_in(movie_ids) & Channel::is_aio_failover_clone.eq(false))
            .get()
            .await?
        {
            found.insert(
                (CHANNEL_CLASS.to_owned(), channel.id),
                Contentable::Movie(Box::new(channel)),
            );
        }
    }
    let episode_ids = ids(EPISODE_CLASS);
    if !episode_ids.is_empty() {
        let episodes = Episode::query()
            .filter(Episode::id.is_in(episode_ids) & Episode::is_aio_failover_clone.eq(false))
            .get()
            .await?;
        let series = series_names(episodes.iter().filter_map(|episode| episode.series_id).collect()).await?;
        for episode in episodes {
            let name = episode.series_id.and_then(|id| series.get(&id).cloned());
            found.insert(
                (EPISODE_CLASS.to_owned(), episode.id),
                Contentable::Episode(Box::new(episode), name),
            );
        }
    }
    Ok(found)
}

async fn series_names(ids: Vec<i64>) -> laravel::Result<HashMap<i64, String>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(Series::query()
        .filter(Series::id.is_in(ids))
        .get()
        .await?
        .into_iter()
        .map(|series| (series.id, series.name.unwrap_or_default()))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn builder(zone: &str) -> Builder {
        Builder {
            network_id: 1,
            user_id: 1,
            gap_seconds: 0,
            schedule_window_days: 7,
            media_playlist_id: None,
            zone: TimeZone::get(zone).unwrap(),
        }
    }

    #[test]
    fn bounds_a_browser_day_in_the_editor_wall_clock() {
        let day = builder("UTC")
            .day("2026-12-12", &TimeZone::get("America/Denver").unwrap())
            .unwrap();
        assert_eq!(day.start.to_string(), "2026-12-12T07:00:00");
        assert_eq!(day.end.to_string(), "2026-12-13T06:59:59");

        let same = builder("America/Denver")
            .day("2026-12-12", &TimeZone::get("America/Denver").unwrap())
            .unwrap();
        assert_eq!(same.start.to_string(), "2026-12-12T00:00:00");
        assert!(builder("UTC").day("not a date", &TimeZone::UTC).is_none());
    }

    #[test]
    fn formats_durations() {
        assert_eq!(format_duration(1800), "30m");
        assert_eq!(format_duration(5400), "1h 30m");
        assert_eq!(format_duration(0), "0m");
    }
}
