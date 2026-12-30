//! Auto Event Detection (`AedExtractorService`): the event a channel title names (its teams,
//! date and time, read with the profile's patterns), and the programmes that fill a guide
//! window around it.

use laravel::db::{self, col};
use laravel::time::tz::TimeZone;
use laravel::time::{Span, Timestamp, ZonedDateTime};

use crate::support::pcre::Pattern;
use crate::support::{php_date_format, strings};

/// The editor's `aed_profiles` row, as extraction reads it.
#[derive(Debug, Clone, db::FromRow)]
pub struct AedProfile {
    pub id: i64,
    pub user_id: i64,
    pub title_regex: Option<String>,
    pub time_regex: Option<String>,
    pub time_format: Option<String>,
    pub source_timezone: String,
    pub date_regex: Option<String>,
    pub date_format: Option<String>,
    pub team_delimiter: Option<String>,
    pub logo_url: Option<String>,
    pub event_duration_minutes: i16,
    pub output_timezone: String,
    pub title_format: String,
    pub description_format: Option<String>,
    pub no_event_format: Option<String>,
    pub pre_event_format: Option<String>,
    pub post_event_format: Option<String>,
    pub category: Option<String>,
    pub r#override: bool,
    pub dummy_epg_days: Option<i16>,
    pub sports_matching: bool,
    pub sports_league_ids: Option<serde_json::Value>,
    pub sports_event_duration_minutes: Option<i16>,
    pub sports_title_format: Option<String>,
}

impl AedProfile {
    /// The user's profiles among `ids`.
    pub async fn find_for_user(ids: Vec<i64>, user_id: i64) -> laravel::Result<Vec<Self>> {
        Self::find_many(ids, Some(user_id)).await
    }

    /// `AedProfile::whereIn('id', $ids)->get()`: the profiles among `ids`, the user's only
    /// when one is given.
    pub async fn find_many(ids: Vec<i64>, user_id: Option<i64>) -> laravel::Result<Vec<Self>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut filter = col("id").is_in(ids);
        if let Some(user_id) = user_id {
            filter &= col("user_id").eq(user_id);
        }
        db::table("aed_profiles")
            .filter(filter)
            .select([
                "id",
                "user_id",
                "title_regex",
                "time_regex",
                "time_format",
                "source_timezone",
                "date_regex",
                "date_format",
                "team_delimiter",
                "logo_url",
                "event_duration_minutes",
                "output_timezone",
                "title_format",
                "description_format",
                "no_event_format",
                "pre_event_format",
                "post_event_format",
                "category",
                "override",
                "dummy_epg_days",
                "sports_matching",
                "sports_league_ids",
                "sports_event_duration_minutes",
                "sports_title_format",
            ])
            .get()
            .await
    }
}

/// `AedEvent`.
#[derive(Debug, Clone)]
pub struct AedEvent {
    pub title: String,
    pub description: Option<String>,
    pub start: Option<ZonedDateTime>,
    pub end: Option<ZonedDateTime>,
    pub duration_minutes: i64,
    /// The event's own icon (a league crest), else the profile's.
    pub icon: Option<String>,
    /// The event's own category, else the profile's.
    pub category: Option<String>,
}

impl AedEvent {
    pub fn has_time(&self) -> bool {
        self.start.is_some() && self.end.is_some()
    }
}

/// One programme `programmes()` makes.
#[derive(Debug, Clone)]
pub struct AedProgramme {
    pub start: ZonedDateTime,
    pub stop: ZonedDateTime,
    pub title: String,
    pub desc: Option<String>,
    pub icon: Option<String>,
    pub category: Option<String>,
}

/// PHP's `empty()` of a string column.
fn filled(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|value| truthy(value))
}

/// A string PHP reads as true.
fn truthy(value: &str) -> bool {
    !value.is_empty() && value != "0"
}

/// `preg_match('/'.$regex.'/u', $subject, $matches)`: the groups PHP's `$matches` holds (a
/// group that didn't take part is `""`, or left out when no later group did), `None` when
/// it doesn't match, and an error for an invalid pattern (PHP's warning, which the editor's
/// error handler throws).
fn try_matches(regex: &str, subject: &str) -> Result<Option<Vec<String>>, ()> {
    let pattern = Pattern::compile(&format!("/{regex}/u")).map_err(|_| ())?;
    let Some(captures) = pattern.regex().captures(subject.as_bytes()).ok().flatten() else {
        return Ok(None);
    };
    let mut groups: Vec<Option<String>> = (0..captures.len())
        .map(|index| {
            captures
                .get(index)
                .map(|group| String::from_utf8_lossy(group.as_bytes()).into_owned())
        })
        .collect();
    while groups.last().is_some_and(Option::is_none) {
        groups.pop();
    }
    Ok(Some(groups.into_iter().map(Option::unwrap_or_default).collect()))
}

/// `try_matches()` where an invalid pattern counts as no match.
fn matches(regex: &str, subject: &str) -> Option<Vec<String>> {
    try_matches(regex, subject).ok().flatten()
}

/// The first group, else the whole match (`$matches[1] ?? $matches[0]`).
fn first_or_whole(groups: &[String]) -> &str {
    groups.get(1).or_else(|| groups.first()).map_or("", String::as_str)
}

/// The extractor for one guide build, at `now`.
pub struct Extractor {
    now: Timestamp,
    /// The sports resolver, for profiles that match sports.
    sports: Option<crate::sports::aed::SportsAed>,
}

impl Extractor {
    pub fn new(now: Timestamp) -> Self {
        Self { now, sports: None }
    }

    /// With the sports resolver this build's sports-matching profiles use.
    pub fn with_sports(mut self, sports: crate::sports::aed::SportsAed) -> Self {
        self.sports = Some(sports);
        self
    }

    /// `resolve()`: the game the title names when the profile matches sports, else the
    /// pattern extraction, else the no-event fallback.
    pub async fn resolve(
        &self,
        profile: &AedProfile,
        channel_title: &str,
        days: i64,
    ) -> laravel::Result<Option<AedEvent>> {
        if profile.sports_matching
            && let Some(sports) = self.sports.as_ref().filter(|sports| sports.applies())
            && let Some(event) = sports
                .event(
                    profile,
                    channel_title,
                    self.start_time(profile, channel_title).as_ref(),
                    days,
                )
                .await?
        {
            return Ok(Some(event));
        }
        Ok(self
            .extract(profile, channel_title)
            .or_else(|| fallback(profile, channel_title)))
    }

    /// `extract()`: the event the title regex finds, timed when the time patterns read one.
    pub fn extract(&self, profile: &AedProfile, channel_title: &str) -> Option<AedEvent> {
        let event_title = extract_title(profile, channel_title)?;
        let start = self.start_time(profile, channel_title);
        let delimiter = profile.team_delimiter.as_deref();
        let minutes = i64::from(profile.event_duration_minutes);
        Some(AedEvent {
            title: format_title(
                &profile.title_format,
                &event_title,
                channel_title,
                start.as_ref(),
                delimiter,
            ),
            description: filled(&profile.description_format)
                .map(|format| format_title(format, &event_title, channel_title, start.as_ref(), delimiter)),
            end: start
                .as_ref()
                .and_then(|start| start.checked_add(Span::new().minutes(minutes)).ok()),
            start,
            duration_minutes: minutes,
            icon: None,
            category: None,
        })
    }

    /// `programmes()`: what the channel shows between the window's ends: padding before the
    /// event, the event, then padding after it; or, without a time, the event in event-long
    /// slots. `None` when the profile resolves no event.
    pub async fn programmes(
        &self,
        profile: &AedProfile,
        channel_title: &str,
        window_start: &ZonedDateTime,
        window_end: &ZonedDateTime,
        days: i64,
    ) -> laravel::Result<Option<Vec<AedProgramme>>> {
        let Some(event) = self.resolve(profile, channel_title, days).await? else {
            return Ok(None);
        };
        let icon = event
            .icon
            .clone()
            .or_else(|| profile.logo_url.clone().filter(|url| !url.is_empty()));
        let category = event
            .category
            .clone()
            .or_else(|| profile.category.clone().filter(|category| !category.is_empty()));
        let slot = Span::new().minutes(event.duration_minutes.max(1));
        let programme =
            |start: &ZonedDateTime, stop: &ZonedDateTime, title: String, desc: Option<String>| AedProgramme {
                start: start.clone(),
                stop: stop.clone(),
                title,
                desc,
                icon: icon.clone(),
                category: category.clone(),
            };
        let add = |at: &ZonedDateTime| {
            at.checked_add(slot)
                .map_err(|error| laravel::Error::msg(error.to_string()))
        };
        let mut programmes = Vec::new();

        let (Some(start), Some(end)) = (event.start.clone().filter(|_| event.has_time()), event.end.clone()) else {
            let mut cursor = window_start.clone();
            while cursor < *window_end {
                let slot_end = add(&cursor)?;
                programmes.push(programme(
                    &cursor,
                    &slot_end,
                    event.title.clone(),
                    event.description.clone(),
                ));
                cursor = slot_end;
            }
            return Ok(Some(programmes));
        };

        // Padding up to the event, capped at the window's end so a far-off event can't make
        // months of it
        let pre_event_end = if start < *window_end {
            start.clone()
        } else {
            window_end.clone()
        };
        let mut cursor = window_start.clone();
        while cursor < pre_event_end {
            let slot_end = add(&cursor)?.min(pre_event_end.clone());
            if let Some(title) = pre_event_title(profile, channel_title, &event, &cursor) {
                programmes.push(programme(&cursor, &slot_end, title.clone(), Some(title)));
            }
            cursor = slot_end;
        }

        if start < *window_end {
            programmes.push(programme(
                &start,
                &end,
                event.title.clone(),
                Some(event.description.clone().unwrap_or_else(|| event.title.clone())),
            ));
        }

        if let Some(title) = post_event_title(profile, channel_title, &event) {
            // From the slot the window starts in, or an event long before it would pad all the
            // time between them
            let slot_seconds = event.duration_minutes.max(1) * 60;
            let since = window_start.timestamp().as_second() - end.timestamp().as_second();
            let mut cursor = slot
                .checked_mul((since / slot_seconds).max(0))
                .and_then(|passed| end.checked_add(passed))
                .map_err(|error| laravel::Error::msg(error.to_string()))?;
            while cursor < *window_end {
                let slot_end = add(&cursor)?.min(window_end.clone());
                programmes.push(programme(&cursor, &slot_end, title.clone(), Some(title.clone())));
                cursor = slot_end;
            }
        }
        Ok(Some(programmes))
    }

    /// `extractStartTime()`: the time (and date) the profile's patterns read from the title,
    /// in the output timezone. Without a year, the nearest of last year, this year and next.
    pub fn start_time(&self, profile: &AedProfile, channel_title: &str) -> Option<ZonedDateTime> {
        let time_regex = filled(&profile.time_regex)?;
        let time_format = filled(&profile.time_format)?;
        let time_groups = matches(time_regex, channel_title)?;
        let time_string = strings::trim(first_or_whole(&time_groups)).to_owned();

        let mut date_string = String::new();
        if let (Some(date_regex), Some(_)) = (filled(&profile.date_regex), filled(&profile.date_format))
            && let Some(date_groups) = try_matches(date_regex, channel_title).ok()?
        {
            date_string = strings::trim(first_or_whole(&date_groups)).to_owned();
        }

        let source = TimeZone::get(non_empty(&profile.source_timezone)).ok()?;
        let output = TimeZone::get(non_empty(&profile.output_timezone)).ok()?;

        let has_date = truthy(&date_string);
        let combined = if !has_date {
            time_string.clone()
        } else {
            format!("{date_string} {time_string}")
        };
        let date_formats: Vec<Option<String>> = if !has_date {
            vec![None]
        } else {
            profile
                .date_format
                .as_deref()
                .unwrap_or_default()
                .split('|')
                .map(|format| Some(strings::trim(format).to_owned()))
                .collect()
        };
        let time_formats: Vec<String> = time_format
            .split('|')
            .map(|format| strings::trim(format).to_owned())
            .collect();

        let mut found = None;
        'formats: for date_format in &date_formats {
            for time_format in &time_formats {
                let format = match date_format.as_deref().filter(|format| truthy(format)) {
                    Some(date_format) => format!("{date_format} {time_format}"),
                    None => time_format.clone(),
                };
                if let Some(parsed) = php_date_format::create_from_format(&format, &combined, &source, self.now) {
                    found = Some((parsed, date_format.clone()));
                    break 'formats;
                }
            }
        }
        let (parsed, matched_date_format) = found?;
        let start = parsed.with_time_zone(output.clone());

        if !has_date || !matched_date_format.unwrap_or_default().contains('Y') {
            let today = self.now.to_zoned_datetime(output).date();
            let candidates = [add_years(&start, -1)?, start.clone(), add_years(&start, 1)?];
            return candidates
                .into_iter()
                .min_by_key(|candidate| (candidate.date() - today).get_days().unsigned_abs());
        }
        Some(start)
    }
}

/// A `NOT NULL` timezone column, `?: 'UTC'`.
fn non_empty(timezone: &str) -> &str {
    if truthy(timezone) { timezone } else { "UTC" }
}

/// Carbon's `addYears()`: Feb 29 overflows into Mar 1 in a common year.
fn add_years(at: &ZonedDateTime, years: i64) -> Option<ZonedDateTime> {
    let date = at.date();
    let year = i64::from(date.year()) + years;
    let target = laravel::time::civil::Date::new(i16::try_from(year).ok()?, date.month(), 1).ok()?;
    let local = target
        .checked_add(Span::new().days(i64::from(date.day()) - 1))
        .ok()?
        .to_datetime(at.time());
    local.to_zoned_datetime(at.time_zone().clone()).ok()
}

/// `fallback()`: the no-event title, when the profile has one.
fn fallback(profile: &AedProfile, channel_title: &str) -> Option<AedEvent> {
    let format = filled(&profile.no_event_format)?;
    Some(AedEvent {
        title: format.replace("{channel}", channel_title),
        description: None,
        start: None,
        end: None,
        duration_minutes: i64::from(profile.event_duration_minutes),
        icon: None,
        category: None,
    })
}

/// `M j, Y` and `g:i A` of an event start.
pub(crate) fn date_and_time(start: Option<&ZonedDateTime>) -> (String, String) {
    start.map_or_else(Default::default, |start| {
        (
            start.strftime("%b %-d, %Y").to_string(),
            start.strftime("%-I:%M %p").to_string(),
        )
    })
}

/// `str_replace()` with arrays: each search in turn, over what the previous ones left.
pub(crate) fn replace_each(template: &str, pairs: &[(&str, &str)]) -> String {
    pairs.iter().fold(template.to_owned(), |text, (search, replace)| {
        text.replace(search, replace)
    })
}

/// `preEventTitle()`.
pub fn pre_event_title(
    profile: &AedProfile,
    channel_title: &str,
    event: &AedEvent,
    slot_start: &ZonedDateTime,
) -> Option<String> {
    let format = filled(&profile.pre_event_format)?;
    let time_until = event
        .start
        .as_ref()
        .map_or_else(String::new, |start| format_time_until(slot_start, start));
    let (date, time) = date_and_time(event.start.as_ref());
    Some(replace_each(
        format,
        &[
            ("{time_until}", &time_until),
            ("{title}", &event.title),
            ("{channel}", channel_title),
            ("{date}", &date),
            ("{time}", &time),
        ],
    ))
}

/// `postEventTitle()`.
pub fn post_event_title(profile: &AedProfile, channel_title: &str, event: &AedEvent) -> Option<String> {
    let format = filled(&profile.post_event_format)?;
    let (date, time) = date_and_time(event.start.as_ref());
    Some(replace_each(
        format,
        &[
            ("{title}", &event.title),
            ("{channel}", channel_title),
            ("{date}", &date),
            ("{time}", &time),
        ],
    ))
}

/// `formatTimeUntil()`: `2h 30m`, `3 hours`, `1 hour` or `45 mins`.
fn format_time_until(from: &ZonedDateTime, to: &ZonedDateTime) -> String {
    let microseconds = to.timestamp().as_microsecond() - from.timestamp().as_microsecond();
    let total_minutes = (microseconds / 60_000_000).max(0);
    let (hours, minutes) = (total_minutes / 60, total_minutes % 60);
    if hours > 0 && minutes > 0 {
        format!("{hours}h {minutes}m")
    } else if hours == 1 {
        "1 hour".into()
    } else if hours > 0 {
        format!("{hours} hours")
    } else {
        format!("{minutes} mins")
    }
}

/// `extractTitle()`: the title regex's first group (both teams when it has two and the
/// profile a delimiter), or the whole title without a regex.
fn extract_title(profile: &AedProfile, channel_title: &str) -> Option<String> {
    let Some(regex) = filled(&profile.title_regex) else {
        return Some(channel_title.to_owned());
    };
    let groups = matches(regex, channel_title)?;
    if let Some(delimiter) = filled(&profile.team_delimiter)
        && let Some(second) = groups.get(2).filter(|second| !second.is_empty())
    {
        return Some(format!(
            "{}{delimiter}{}",
            strings::trim(&groups[1]),
            strings::trim(second)
        ));
    }
    Some(strings::trim(first_or_whole(&groups)).to_owned())
}

/// `formatTitle()`: `{title}`, `{team1}`, `{team2}`, `{channel}`, `{date}` and `{time}`.
fn format_title(
    template: &str,
    event_title: &str,
    channel_title: &str,
    start: Option<&ZonedDateTime>,
    delimiter: Option<&str>,
) -> String {
    let (mut team1, mut team2) = (event_title.to_owned(), String::new());
    if let Some(delimiter) = delimiter.filter(|delimiter| truthy(delimiter))
        && event_title.contains(delimiter)
    {
        let (first, second) = event_title.split_once(delimiter).unwrap_or((event_title, ""));
        team1 = strings::trim(first).to_owned();
        team2 = strings::trim(second).to_owned();
    }
    let (date, time) = date_and_time(start);
    replace_each(
        template,
        &[
            ("{title}", event_title),
            ("{team1}", &team1),
            ("{team2}", &team2),
            ("{channel}", channel_title),
            ("{date}", &date),
            ("{time}", &time),
        ],
    )
}
