//! Browse Shows (`App\Filament\Pages\BrowseShows`): the upcoming programmes of the user's EPGs,
//! narrowed by the search and the DVR setting's channels (`EpgProgrammeChannelResolver`),
//! grouped into shows with their rule badges and airings, and the Once and Series rules made
//! from them.

use std::collections::{HashMap, HashSet};

use laravel::db::{self, Builder, Condition, Values, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel_rust_wayfinder::typescript;
use regex::Regex;
use serde::Serialize;

use crate::dvr::programmes::normalize::clean_for_search;
use crate::dvr::show_metadata::{self, EpisodeLookup, episode_key};
use crate::models::{DvrRecordingRule, DvrSetting, EpgProgramme};
use crate::playlist::output::Playlist;
use crate::support::{app_time, php_date_format};

/// A channel's title, custom title, name and custom name, in the order they're selected.
type Names = (Option<String>, Option<String>, Option<String>, Option<String>);

/// A channel's id and `Names`.
type ChannelRow = (i64, Option<String>, Option<String>, Option<String>, Option<String>);

/// A guide channel's EPG, channel id, and its name, display name and their custom ones.
type GuideRow = (
    i64,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// The shows on a page.
pub const PER_PAGE: usize = 20;

/// What the search narrows programmes by.
#[derive(Clone, Debug, Default)]
pub struct Filters {
    pub keyword: String,
    pub category: String,
    pub description_keyword: String,
    pub group_id: Option<i64>,
    pub channel_id: Option<i64>,
    pub days: i64,
}

/// The search's context: the user, their picked DVR setting (only one of theirs), its owner
/// playlist and the app's clock.
pub struct Browse {
    pub user_id: i64,
    pub setting: Option<DvrSetting>,
    pub owner: Option<Playlist>,
    pub timezone: TimeZone,
    /// The playlist viewer's Playlist Auth the rules made here belong to (`GuestBrowseShows`).
    pub playlist_auth_id: Option<i64>,
}

/// A show's card.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct ShowCard {
    pub title: String,
    pub next_air_date_human: Option<String>,
    pub is_new: bool,
    pub premiere: bool,
    pub previously_shown: bool,
    pub epg_icon: Option<String>,
    pub has_series_rule: bool,
    pub has_once_rule: bool,
    pub airing_count: usize,
    pub category: Option<String>,
}

/// An upcoming airing of a show.
#[derive(Clone, Debug, Serialize)]
pub struct Airing {
    pub id: i64,
    pub channel_name: Option<String>,
    pub start_time_human: Option<String>,
    pub end_time_human: Option<String>,
    pub duration_human: Option<String>,
    pub season: Option<i64>,
    pub episode: Option<i64>,
    pub subtitle: Option<String>,
    pub description: Option<String>,
    pub is_new: bool,
    pub premiere: bool,
}

/// A show's details: its flags, whether a series rule has it, and its airings.
#[derive(Clone, Debug, Serialize)]
pub struct ShowDetail {
    pub title: String,
    pub is_new: bool,
    pub premiere: bool,
    pub previously_shown: bool,
    pub has_series_rule: bool,
    pub airings: Vec<Airing>,
}

/// `channelLabel()`: a channel's custom title, title, custom name or name.
pub fn channel_label(
    title_custom: Option<String>,
    title: Option<String>,
    name_custom: Option<String>,
    name: Option<String>,
) -> Option<String> {
    [title_custom, title, name_custom, name]
        .into_iter()
        .flatten()
        .find(|label| !label.is_empty())
}

/// The normalized title rules and shows are matched on (`cleanForSearch()`, lower case).
fn match_title(title: &str) -> String {
    clean_for_search(title).to_lowercase()
}

/// `parseSeasonEpisode()`: the season, episode, subtitle and description, read from an
/// `S1 E2 Subtitle` first description line when the programme has none of its own.
fn season_episode(programme: &EpgProgramme) -> (Option<i64>, Option<i64>, Option<String>, Option<String>) {
    let season = programme.season.map(i64::from).filter(|season| *season != 0);
    let episode = programme.episode.map(i64::from).filter(|episode| *episode != 0);
    let subtitle = programme.subtitle.clone().filter(|subtitle| !subtitle.is_empty());
    let description = programme.description.clone();
    if subtitle.is_none()
        && season.is_none()
        && episode.is_none()
        && let Some(text) = description.as_deref().filter(|text| !text.is_empty())
    {
        let (first, rest) = text
            .split_once('\n')
            .map_or((text, None), |(first, rest)| (first, Some(rest)));
        let pattern = Regex::new(r"(?i)^S(\d+)\s+E(\d+)\s+(.+)$").expect("a valid pattern");
        if let Some(parts) = pattern.captures(first.trim()) {
            return (
                parts[1].parse().ok(),
                parts[2].parse().ok(),
                Some(parts[3].trim().to_owned()),
                Some(rest.map(str::trim).unwrap_or_default().to_owned()),
            );
        }
    }
    (
        programme.season.map(i64::from),
        programme.episode.map(i64::from),
        programme.subtitle.clone(),
        description,
    )
}

/// `formatDuration()`: `1hr 30min`, `2hr` or `45min`.
fn duration_label(start: Timestamp, end: Timestamp) -> String {
    let minutes = end.duration_since(start).as_secs() / 60;
    let (hours, remaining) = (minutes / 60, minutes % 60);
    match (hours, remaining) {
        (0, minutes) => format!("{minutes}min"),
        (hours, 0) => format!("{hours}hr"),
        (hours, minutes) => format!("{hours}hr {minutes}min"),
    }
}

impl Browse {
    /// The user's DVR setting `setting_id`, if theirs (`resolvedDvrSetting()`), with its owner.
    pub async fn new(user_id: i64, setting_id: Option<i64>, timezone: TimeZone) -> laravel::Result<Self> {
        let setting = match setting_id {
            Some(id) => {
                DvrSetting::query()
                    .filter(DvrSetting::user_id.eq(user_id) & DvrSetting::id.eq(id))
                    .first()
                    .await?
            }
            None => None,
        };
        let owner = match &setting {
            Some(setting) => crate::dvr::scheduler::Scheduler::owner(setting).await?,
            None => None,
        };
        Ok(Self {
            user_id,
            setting,
            owner,
            timezone,
            playlist_auth_id: None,
        })
    }

    fn include_disabled(&self) -> bool {
        self.setting
            .as_ref()
            .is_some_and(|setting| setting.include_disabled_channels)
    }

    /// `ownerChannelsSubquery()`: the owner's channel ids.
    async fn owner_channels(&self) -> laravel::Result<Option<Builder>> {
        match &self.owner {
            Some(owner) => Ok(Some(
                crate::playlist::output::channels::related(owner)
                    .await?
                    .select(["channels.id"]),
            )),
            None => Ok(None),
        }
    }

    /// The owner's channels, searched by title or name (the filter's and Channel pickers'
    /// `getSearchResultsUsing()`), at most `limit`, as id and label.
    pub async fn search_channels(
        &self,
        search: &str,
        enabled_only: bool,
        limit: u64,
    ) -> laravel::Result<Vec<(i64, String)>> {
        let Some(owned) = self.owner_channels().await? else {
            return Ok(Vec::new());
        };
        let mut query = db::table("channels")
            .select(["id", "title", "title_custom", "name", "name_custom"])
            .filter(col("id").is_in(owned));
        if enabled_only && !self.include_disabled() {
            query = query.filter(col("enabled").eq(true));
        }
        if !search.is_empty() {
            query = query.filter(db::any(vec![
                col("title").contains(search),
                col("title_custom").contains(search),
                col("name").contains(search),
                col("name_custom").contains(search),
            ]));
        }
        let rows: Vec<ChannelRow> = query.order_by(col("title").asc()).limit(limit).get().await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, title, title_custom, name, name_custom)| {
                channel_label(title_custom, title, name_custom, name).map(|label| (id, label))
            })
            .collect())
    }

    /// `resolveChannelName()`.
    pub async fn channel_name(channel_id: i64) -> laravel::Result<Option<String>> {
        let row: Option<Names> = db::table("channels")
            .select(["title", "title_custom", "name", "name_custom"])
            .filter(col("id").eq(channel_id))
            .first()
            .await?;
        Ok(row
            .and_then(|(title, title_custom, name, name_custom)| channel_label(title_custom, title, name_custom, name)))
    }

    /// The Group filter's options: the owner's channels' named groups, by name.
    pub async fn groups(&self) -> laravel::Result<Vec<(i64, String)>> {
        let Some(owner) = &self.owner else {
            return Ok(Vec::new());
        };
        let group_ids = crate::playlist::output::channels::related(owner)
            .await?
            .select(["channels.group_id"])
            .filter(col("channels.group_id").is_not_null());
        db::table("groups")
            .select(["id", "name"])
            .filter(col("id").is_in(group_ids))
            .filter(col("name").is_not_null() & col("name").ne(""))
            .order_by(col("name").asc())
            .get()
            .await
    }

    /// `buildBaseQuery()`: the user's EPGs' programmes starting in the window, searched, and
    /// limited to the DVR setting's channels.
    pub async fn base_query(&self, filters: &Filters) -> laravel::Result<db::Builder<EpgProgramme>> {
        let now = app_time::to_second(app_time::now(&self.timezone));
        let until = now.checked_add((filters.days.max(1) * 24).hours()).unwrap_or(now);
        let mut query = EpgProgramme::query()
            .filter(col("epg_id").is_in(db::table("epgs").select(["id"]).filter(col("user_id").eq(self.user_id))))
            .filter(EpgProgramme::start_time.ge(now))
            .filter(EpgProgramme::start_time.le(until));
        if !filters.keyword.is_empty() {
            query = query.filter(col("title").contains(filters.keyword.as_str()));
        }
        if !filters.category.is_empty() {
            query = query.filter(col("category").contains(filters.category.as_str()));
        }
        if !filters.description_keyword.is_empty() {
            let keyword = filters.description_keyword.as_str();
            query = query.filter(col("description").contains(keyword) | col("subtitle").contains(keyword));
        }
        if let Some(scope) = self.channel_scope(filters).await? {
            query = query.filter(scope);
        }
        Ok(query)
    }

    /// `scopeToFilteredChannels()` and `scopeToChannels()`: programmes on a mapped channel's
    /// own guide channel, or matching an unmapped channel's tvg-id. Without a filter and with
    /// no guide-linked channels, no limit at all.
    async fn channel_scope(&self, filters: &Filters) -> laravel::Result<Option<Condition>> {
        let Some(owned) = self.owner_channels().await? else {
            return Ok(None);
        };
        let channels = || {
            let mut channels = db::table("channels").filter(col("channels.id").is_in(owned.clone()));
            if !self.include_disabled() {
                channels = channels.filter(col("channels.enabled").eq(true));
            }
            if let Some(channel_id) = filters.channel_id {
                channels = channels.filter(col("channels.id").eq(channel_id));
            } else if let Some(group_id) = filters.group_id {
                channels = channels.filter(col("channels.group_id").eq(group_id));
            }
            channels
        };
        if filters.channel_id.is_none() && filters.group_id.is_none() {
            let guide = col("channels.epg_channel_id").is_not_null()
                | (col("channels.stream_id").is_not_null() & col("channels.stream_id").ne(""));
            if !channels().filter(guide).exists().await? {
                return Ok(None);
            }
        }
        let mapped = db::table("epg_channels")
            .select([db::raw!("1")])
            .filter(col("epg_channels.epg_id").eq(col("epg_programmes.epg_id")))
            .filter(col("epg_channels.channel_id").eq(col("epg_programmes.epg_channel_id")))
            .filter(
                col("epg_channels.id").is_in(
                    channels()
                        .filter(col("channels.epg_channel_id").is_not_null())
                        .select(["channels.epg_channel_id"]),
                ),
            );
        let unmapped = channels()
            .filter(col("channels.epg_channel_id").is_null())
            .filter(col("channels.stream_id").is_not_null() & col("channels.stream_id").ne(""))
            .select(["channels.stream_id"]);
        Ok(Some(
            db::exists(mapped) | col("epg_programmes.epg_channel_id").is_in(unmapped),
        ))
    }

    /// `loadPage()`: the page's shows, ordered by their first airing, and how many there are.
    pub async fn page(&self, filters: &Filters, page: usize) -> laravel::Result<(Vec<ShowCard>, usize)> {
        let titles: Vec<String> = self
            .base_query(filters)
            .await?
            .group_by(["title"])
            .order_by(db::raw!("min(start_time)"))
            .pluck(EpgProgramme::title)
            .await?;
        let total = titles.len();
        let titles: Vec<String> = titles
            .into_iter()
            .skip((page.max(1) - 1) * PER_PAGE)
            .take(PER_PAGE)
            .collect();
        if titles.is_empty() {
            return Ok((Vec::new(), total));
        }
        let programmes = self
            .base_query(filters)
            .await?
            .filter(EpgProgramme::title.is_in(titles.clone()))
            .order_by(EpgProgramme::start_time.asc())
            .get()
            .await?;
        Ok((self.cards(&titles, programmes).await?, total))
    }

    /// The setting's Series rules' match titles and Once rules' programme ids.
    async fn rules(&self) -> laravel::Result<(HashSet<String>, HashSet<String>)> {
        let Some(setting) = &self.setting else {
            return Ok((HashSet::new(), HashSet::new()));
        };
        let rules = DvrRecordingRule::query()
            .filter(DvrRecordingRule::user_id.eq(self.user_id))
            .filter(DvrRecordingRule::dvr_setting_id.eq(setting.id))
            .filter(DvrRecordingRule::r#type.is_in(vec!["series", "once"]))
            .get()
            .await?;
        let series = rules
            .iter()
            .filter(|rule| rule.r#type == "series")
            .filter_map(|rule| rule.series_title.as_deref().map(match_title))
            .collect();
        let once = rules
            .iter()
            .filter(|rule| rule.r#type == "once")
            .filter_map(|rule| rule.programme_id.clone())
            .collect();
        Ok((series, once))
    }

    /// Whether a series rule of the setting has this title (`cleanForSearch()`-matched).
    pub async fn has_series_rule(&self, title: &str) -> laravel::Result<bool> {
        Ok(self.rules().await?.0.contains(&match_title(title)))
    }

    /// TVmaze's "new" answers for the programmes' episodes.
    async fn tvmaze_new(programmes: &[EpgProgramme]) -> HashMap<String, bool> {
        let lookups: Vec<EpisodeLookup> = programmes
            .iter()
            .filter_map(|programme| {
                let (season, episode, _, _) = season_episode(programme);
                Some(EpisodeLookup {
                    title: programme.title.clone(),
                    season: season?,
                    episode: episode?,
                })
            })
            .collect();
        show_metadata::resolve_episode_is_new(&lookups, 14).await
    }

    fn new_from_tvmaze(answers: &HashMap<String, bool>, programme: &EpgProgramme) -> bool {
        let (season, episode, _, _) = season_episode(programme);
        match (season, episode) {
            (Some(season), Some(episode)) => answers
                .get(&episode_key(&programme.title, season, episode))
                .copied()
                .unwrap_or(false),
            _ => false,
        }
    }

    /// The editor's wall-clock time, shown with `format`.
    fn shown(&self, at: Timestamp, format: &str) -> String {
        // The column holds the app timezone's wall clock, which reads back as UTC
        let at = app_time::from_wall_clock(at, &self.timezone);
        php_date_format::format(&at.to_zoned_datetime(self.timezone.clone()), format)
    }

    /// `buildCardData()`.
    async fn cards(&self, titles: &[String], programmes: Vec<EpgProgramme>) -> laravel::Result<Vec<ShowCard>> {
        let (series_rules, once_rules) = self.rules().await?;
        let answers = Self::tvmaze_new(&programmes).await;
        let mut cards = Vec::new();
        for title in titles {
            let airings: Vec<&EpgProgramme> = programmes
                .iter()
                .filter(|programme| programme.title == *title)
                .collect();
            let Some(first) = airings.first() else {
                continue;
            };
            cards.push(ShowCard {
                title: title.clone(),
                next_air_date_human: Some(self.shown(first.start_time, "D M j, g:ia")),
                is_new: airings
                    .iter()
                    .any(|programme| programme.is_new || Self::new_from_tvmaze(&answers, programme)),
                premiere: airings.iter().any(|programme| programme.premiere),
                previously_shown: airings.iter().all(|programme| programme.previously_shown),
                epg_icon: first.icon.clone(),
                has_series_rule: series_rules.contains(&match_title(title)),
                has_once_rule: airings
                    .iter()
                    .any(|programme| once_rules.contains(&programme.id.to_string())),
                airing_count: airings.len(),
                category: first.category.clone(),
            });
        }
        Ok(cards)
    }

    /// `channelNames()`: the guide channels' display names, by EPG and channel id.
    async fn guide_names(programmes: &[EpgProgramme]) -> laravel::Result<HashMap<(i64, String), String>> {
        let epg_ids: Vec<i64> = programmes
            .iter()
            .map(|programme| programme.epg_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let channel_ids: Vec<String> = programmes
            .iter()
            .filter(|programme| !programme.epg_channel_id.is_empty())
            .map(|programme| programme.epg_channel_id.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        if channel_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<GuideRow> = db::table("epg_channels")
            .select([
                "epg_id",
                "channel_id",
                "name",
                "display_name",
                "name_custom",
                "display_name_custom",
            ])
            .filter(col("epg_id").is_in(epg_ids))
            .filter(col("channel_id").is_in(channel_ids))
            .get()
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(
                |(epg_id, channel_id, name, display_name, name_custom, display_name_custom)| {
                    [name_custom, display_name_custom, display_name, name]
                        .into_iter()
                        .flatten()
                        .find(|label| !label.is_empty())
                        .map(|label| ((epg_id, channel_id), label))
                },
            )
            .collect())
    }

    /// `buildShowDetail()`: the show's airings, or none when it has no upcoming one.
    pub async fn detail(&self, filters: &Filters, title: &str) -> laravel::Result<Option<ShowDetail>> {
        let programmes = self
            .base_query(filters)
            .await?
            .filter(EpgProgramme::title.eq(title))
            .order_by(EpgProgramme::start_time.asc())
            .get()
            .await?;
        if programmes.is_empty() {
            return Ok(None);
        }
        let names = Self::guide_names(&programmes).await?;
        let answers = Self::tvmaze_new(&programmes).await;
        let mut airings: Vec<Airing> = programmes
            .iter()
            .map(|programme| {
                let (season, episode, subtitle, description) = season_episode(programme);
                Airing {
                    id: programme.id,
                    channel_name: names
                        .get(&(programme.epg_id, programme.epg_channel_id.clone()))
                        .cloned()
                        .or_else(|| Some(programme.epg_channel_id.clone())),
                    start_time_human: Some(self.shown(programme.start_time, "D M j, g:ia")),
                    end_time_human: programme.end_time.map(|end| self.shown(end, "g:ia")),
                    duration_human: programme.end_time.map(|end| duration_label(programme.start_time, end)),
                    season,
                    episode,
                    subtitle,
                    description,
                    is_new: programme.is_new || Self::new_from_tvmaze(&answers, programme),
                    premiere: programme.premiere,
                }
            })
            .collect();
        // An airing at the same time as a new one is the same new episode on another channel
        let new_slots: HashSet<Option<String>> = airings
            .iter()
            .filter(|airing| airing.is_new)
            .map(|airing| airing.start_time_human.clone())
            .collect();
        for airing in &mut airings {
            airing.is_new = airing.is_new || new_slots.contains(&airing.start_time_human);
        }
        Ok(Some(ShowDetail {
            title: title.to_owned(),
            is_new: programmes.iter().any(|programme| programme.is_new),
            premiere: programmes.iter().any(|programme| programme.premiere),
            previously_shown: programmes.iter().all(|programme| programme.previously_shown),
            has_series_rule: self.has_series_rule(title).await?,
            airings,
        }))
    }

    /// `channelForProgramme()`: the owner's channel carrying the programme, mapped first, then
    /// by tvg-id, enabled first, as id and label.
    pub async fn channel_for_programme(
        &self,
        programme: &EpgProgramme,
    ) -> laravel::Result<Option<(i64, Option<String>)>> {
        let Some(owned) = self.owner_channels().await? else {
            return Ok(None);
        };
        if programme.epg_channel_id.is_empty() {
            return Ok(None);
        }
        let mapped = db::table("epg_channels")
            .select(["id"])
            .filter(col("epg_id").eq(programme.epg_id) & col("channel_id").eq(programme.epg_channel_id.clone()));
        for condition in [
            col("epg_channel_id").is_in(mapped),
            col("stream_id").eq(programme.epg_channel_id.clone()),
        ] {
            let row: Option<ChannelRow> = db::table("channels")
                .select(["id", "title", "title_custom", "name", "name_custom"])
                .filter(col("id").is_in(owned.clone()))
                .filter(condition)
                .order_by(col("enabled").desc())
                .first()
                .await?;
            if let Some((id, title, title_custom, name, name_custom)) = row {
                return Ok(Some((id, channel_label(title_custom, title, name_custom, name))));
            }
        }
        Ok(None)
    }

    /// `resolveSourceChannel()`: the channel the show's first airing is on.
    pub async fn source_channel(
        &self,
        filters: &Filters,
        title: &str,
    ) -> laravel::Result<Option<(i64, Option<String>)>> {
        let Some(programme) = self
            .base_query(filters)
            .await?
            .filter(EpgProgramme::title.eq(title))
            .order_by(EpgProgramme::start_time.asc())
            .first()
            .await?
        else {
            return Ok(None);
        };
        self.channel_for_programme(&programme).await
    }

    /// `findOwnedProgramme()`: a programme of the user's EPGs.
    pub async fn owned_programme(&self, programme_id: i64) -> laravel::Result<Option<EpgProgramme>> {
        EpgProgramme::query()
            .filter(col("epg_id").is_in(db::table("epgs").select(["id"]).filter(col("user_id").eq(self.user_id))))
            .filter(EpgProgramme::id.eq(programme_id))
            .first()
            .await
    }

    /// The first upcoming airing of a title.
    pub async fn next_airing(&self, filters: &Filters, title: &str) -> laravel::Result<Option<EpgProgramme>> {
        self.base_query(filters)
            .await?
            .filter(EpgProgramme::title.eq(title))
            .order_by(EpgProgramme::start_time.asc())
            .first()
            .await
    }
}

/// What making a rule came to.
#[derive(Debug, PartialEq, Eq)]
pub enum Recorded {
    Created(String),
    NoSetting,
    NotFound,
    Exists(String),
}

/// A Series rule's options (`createSeriesRule()`'s `$options`).
#[derive(Clone, Debug, Default)]
pub struct SeriesOptions {
    pub series_mode: String,
    pub new_only: bool,
    pub channel_id: Option<i64>,
    pub source_channel_id: Option<i64>,
    pub priority: i16,
    pub start_early_seconds: Option<i32>,
    pub end_late_seconds: Option<i32>,
    pub keep_last: Option<i16>,
}

async fn create_rule(values: Values) -> laravel::Result<()> {
    let settings = crate::support::settings::GeneralSettings::load().await?;
    let clock = crate::dvr::actions::Clock {
        now: app_time::instant(),
        timezone: settings.timezone(),
        settings: &settings,
    };
    crate::dvr::actions::create_rule(&clock, values).await?;
    crate::jobs::DvrSchedulerTick::queue().await
}

impl Browse {
    /// `recordOnce()`: a Once rule for the programme, on the owner's channel carrying it.
    pub async fn record_once(&self, programme_id: i64) -> laravel::Result<Recorded> {
        let Some(setting) = &self.setting else {
            return Ok(Recorded::NoSetting);
        };
        let Some(programme) = self.owned_programme(programme_id).await? else {
            return Ok(Recorded::NotFound);
        };
        let exists = DvrRecordingRule::query()
            .filter(DvrRecordingRule::user_id.eq(self.user_id))
            .filter(DvrRecordingRule::dvr_setting_id.eq(setting.id))
            .filter(DvrRecordingRule::r#type.eq("once"))
            .filter(DvrRecordingRule::programme_id.eq(programme_id.to_string()))
            .exists()
            .await?;
        if exists {
            return Ok(Recorded::Exists(programme.title));
        }
        let channel_id = self.channel_for_programme(&programme).await?.map(|(id, _)| id);
        create_rule(
            Values::new()
                .set("user_id", self.user_id)
                .set("playlist_auth_id", self.playlist_auth_id)
                .set("dvr_setting_id", setting.id)
                .set("type", "once")
                .set("programme_id", programme_id.to_string())
                .set("series_title", programme.title.clone())
                .set("channel_id", channel_id)
                .set("enabled", true)
                .set("priority", 50_i16),
        )
        .await?;
        Ok(Recorded::Created(programme.title))
    }

    /// `createSeriesRule()`: a Series rule for the title, unless one has it already.
    pub async fn record_series(&self, title: &str, options: SeriesOptions) -> laravel::Result<Recorded> {
        let Some(setting) = &self.setting else {
            return Ok(Recorded::NoSetting);
        };
        if self.has_series_rule(title).await? {
            return Ok(Recorded::Exists(title.to_owned()));
        }
        if let Some(id) = options.channel_id {
            let owned = self.owner_channels().await?.or_abort(404)?;
            let found = db::table("channels")
                .filter(col("id").eq(id) & col("id").is_in(owned))
                .exists()
                .await?;
            laravel::abort_if(!found, 404)?;
        }
        // The model's `saving` hook: the normalized title and series key
        let normalized = crate::xtream::normalize_series_title(title);
        create_rule(
            Values::new()
                .set("user_id", self.user_id)
                .set("playlist_auth_id", self.playlist_auth_id)
                .set("dvr_setting_id", setting.id)
                .set("type", "series")
                .set("series_title", title)
                .set("enabled", true)
                .set("series_mode", options.series_mode)
                .set("new_only", options.new_only)
                .set("channel_id", options.channel_id)
                .set("source_channel_id", options.source_channel_id)
                .set("priority", options.priority)
                .set("start_early_seconds", options.start_early_seconds)
                .set("end_late_seconds", options.end_late_seconds)
                .set("keep_last", options.keep_last)
                .set("normalized_title", (!normalized.is_empty()).then_some(normalized))
                .set("series_key", crate::dvr::scheduler::series_key(setting.id, title)),
        )
        .await?;
        Ok(Recorded::Created(title.to_owned()))
    }

    /// `recordSeriesDefaults()`: the setting's default mode and retention, on the show's source
    /// channel.
    pub async fn record_series_defaults(&self, filters: &Filters, title: &str) -> laravel::Result<Recorded> {
        let Some(setting) = &self.setting else {
            return Ok(Recorded::NoSetting);
        };
        let mode = setting
            .default_series_mode
            .clone()
            .unwrap_or_else(|| "unique_se".to_owned());
        let source = self.source_channel(filters, title).await?.map(|(id, _)| id);
        self.record_series(
            title,
            SeriesOptions {
                new_only: mode == "new_flag",
                series_mode: mode,
                keep_last: setting.default_series_keep_last,
                priority: 50,
                source_channel_id: source,
                ..SeriesOptions::default()
            },
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_read_as_hours_and_minutes() {
        let start: Timestamp = "2026-12-12T10:00:00Z".parse().unwrap();
        let at = |minutes: i64| start.checked_add(minutes.minutes()).unwrap();
        assert_eq!(duration_label(start, at(45)), "45min");
        assert_eq!(duration_label(start, at(120)), "2hr");
        assert_eq!(duration_label(start, at(90)), "1hr 30min");
    }
}
