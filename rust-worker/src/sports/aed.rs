//! The "Sports" step of an AED profile (`SportsAedResolver::match()`): the game a channel
//! title names in the profile's leagues, as an event with its real kickoff, a clean title and
//! the league crest. Games come from the cache alone, so an EPG request never waits on a
//! provider; what isn't cached is left to the editor's background refresh.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use laravel::time::tz::TimeZone;
use laravel::time::{Span, Timestamp, ZonedDateTime};
use serde_json::json;

use super::Sports;
use super::catalog::is_home_first;
use super::matching::{Game, Games, best_game, prepare};
use crate::epg::aed::{AedEvent, AedProfile, date_and_time, replace_each};
use crate::playlist::output::m3u::Environment;
use crate::support::callbacks;
use crate::support::settings::GeneralSettings;

/// `WINDOW_PAST_HOURS`: how far back the window reaches, so games under way still match.
pub const WINDOW_PAST_HOURS: i64 = 12;

/// `SPORT_DURATION_MINUTES`: typical running time per sport.
fn sport_duration(sport: &str) -> Option<i64> {
    Some(match sport {
        "football" => 210,
        "basketball" => 150,
        "hockey" => 165,
        "baseball" => 180,
        "soccer" | "rugby" | "rugby-league" | "volleyball" | "field-hockey" => 120,
        "australian-football" => 180,
        "lacrosse" => 150,
        "water-polo" | "handball" | "netball" | "gaelic" => 90,
        "cricket" => 240,
        _ => return None,
    })
}

/// One EPG build's sports resolver: prepared game sets are kept for the build.
pub struct SportsAed {
    sports: Sports,
    environment: Environment,
    now: Timestamp,
    prepared: Mutex<HashMap<String, Arc<Games>>>,
}

impl SportsAed {
    pub fn new(settings: &GeneralSettings, now: Timestamp, timezone: TimeZone, environment: Environment) -> Self {
        Self {
            sports: Sports::new(settings, now, timezone),
            environment,
            now,
            prepared: Mutex::new(HashMap::new()),
        }
    }

    /// `appliesTo()`, for a profile that matches sports.
    pub fn applies(&self) -> bool {
        self.sports.is_enabled()
    }

    /// `match()`: the event for the game the title names, if any. `title_time` is a time the
    /// profile's patterns read from the title.
    pub async fn event(
        &self,
        profile: &AedProfile,
        channel_title: &str,
        title_time: Option<&ZonedDateTime>,
        days: i64,
    ) -> laravel::Result<Option<AedEvent>> {
        let set = self.profile_games(profile, days).await?;
        let reference = title_time.map_or(self.now, ZonedDateTime::timestamp);
        let Some(game) = best_game(&set, channel_title, reference, title_time.is_some()) else {
            return Ok(None);
        };
        Ok(Some(self.event_for(profile, channel_title, game)))
    }

    /// `profileFixtureSet()`: the profile's leagues' games in its window, from the cache; a
    /// refresh is queued for whatever isn't cached yet.
    async fn profile_games(&self, profile: &AedProfile, days: i64) -> laravel::Result<Arc<Games>> {
        let mut league_ids: Vec<String> = crate::playlist::output::items(profile.sports_league_ids.as_ref())
            .iter()
            .map(crate::support::json::to_string)
            .collect();
        if league_ids.is_empty() {
            league_ids = self
                .sports
                .leagues()
                .iter()
                .map(|league| crate::support::json::to_string(&league["id"]))
                .collect();
        }
        league_ids.sort();
        let days = days.clamp(1, super::MAX_RANGE_DAYS - 1);
        let key = format!("{}|{days}", league_ids.join(","));
        if let Some(prepared) = self.prepared.lock().ok().and_then(|cache| cache.get(&key).cloned()) {
            return Ok(prepared);
        }

        let now = self.now.as_second();
        let at = |seconds: i64| Timestamp::from_second(seconds).unwrap_or(self.now);
        let (fixtures, complete) = self
            .sports
            .cached_fixtures(&league_ids, at(now - WINDOW_PAST_HOURS * 3600), at(now + days * 86_400))
            .await;
        let mut playing: Vec<String> = Vec::new();
        for fixture in &fixtures {
            let league_id = crate::support::json::to_string(&fixture["league_id"]);
            if !playing.contains(&league_id) {
                playing.push(league_id);
            }
        }
        let teams = self.sports.teams_by_league(&playing, false).await;
        if !complete || teams.len() < playing.len() {
            callbacks::push(
                "default",
                "App\\Jobs\\RustWorker\\SportsAedRefreshNeeded@handle",
                json!({ "profile_id": profile.id }),
            )
            .await?;
        }
        let prepared = Arc::new(prepare(&self.sports, &fixtures, &teams));
        if let Ok(mut cache) = self.prepared.lock() {
            cache.insert(key, prepared.clone());
        }
        Ok(prepared)
    }

    /// `event()`: the game as an AED event in the profile's time zone and title format.
    fn event_for(&self, profile: &AedProfile, channel_title: &str, game: &Game) -> AedEvent {
        let league = self.sports.find_league(&game.league_id);
        let league_name = league.map_or_else(|| game.league_id.clone(), |league| league.name.clone());
        let zone_name = if profile.output_timezone.is_empty() {
            "UTC"
        } else {
            profile.output_timezone.as_str()
        };
        let zone = TimeZone::get(zone_name).unwrap_or(TimeZone::UTC);
        let start = Timestamp::from_second(game.start_ts)
            .unwrap_or(self.now)
            .to_zoned_datetime(zone);
        let duration = profile
            .sports_event_duration_minutes
            .map(i64::from)
            .or_else(|| sport_duration(&game.sport))
            .unwrap_or_else(|| i64::from(profile.event_duration_minutes));
        let format = profile
            .sports_title_format
            .clone()
            .filter(|format| !crate::support::strings::falsy(format))
            .unwrap_or_else(|| {
                if league.is_some_and(|league| is_home_first(&league.sport)) {
                    "{home} vs {away}".into()
                } else {
                    "{away} at {home}".into()
                }
            });
        let (date, time) = date_and_time(Some(&start));
        let title = replace_each(
            &format,
            &[
                ("{home}", &game.home_name),
                ("{away}", &game.away_name),
                ("{league}", &league_name),
                ("{venue}", game.venue.as_deref().unwrap_or("")),
                ("{event}", game.name.as_deref().unwrap_or("")),
                ("{channel}", channel_title),
                ("{date}", &date),
                ("{time}", &time),
            ],
        );
        let description = [
            Some(league_name.clone()),
            game.venue.clone(),
            Some(game.broadcasts.join(", ")),
        ]
        .into_iter()
        .flatten()
        .filter(|part| !crate::support::strings::falsy(part))
        .collect::<Vec<_>>()
        .join(" | ");
        let end = start
            .checked_add(Span::new().minutes(duration))
            .unwrap_or_else(|_| start.clone());
        AedEvent {
            title: crate::support::strings::trim(&title).to_owned(),
            description: (!description.is_empty()).then_some(description),
            start: Some(start),
            end: Some(end),
            duration_minutes: duration,
            icon: game
                .league_logo
                .as_deref()
                .filter(|logo| !crate::support::strings::falsy(logo))
                .map(|logo| super::proxied_logo(logo, &self.environment)),
            category: Some(
                profile
                    .category
                    .clone()
                    .filter(|category| !crate::support::strings::falsy(category))
                    .unwrap_or_else(|| "Sports".into()),
            ),
        }
    }
}
