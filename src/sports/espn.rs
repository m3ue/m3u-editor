//! ESPN's public site API (`EspnSportsService`): scoreboards one ESPN day at a time, team
//! lists and game summaries, cached in the editor's cache under the editor's keys and in its
//! shapes, so both apps share every answer.

use laravel::http::client;
use laravel::prelude::*;
use laravel::stream::{self, StreamExt};
use laravel::time::Timestamp;
use serde_json::{Map, Value, json};

use super::catalog::{self, League, hex, text};
use super::espn_details;
use super::value::{array, get, is_array, items, parse_instant, path, start_of_day, ymd, zulu};
use crate::support::hash::md5;
use crate::support::php_cache::{self, CacheLock};
use crate::support::settings::GeneralSettings;

pub const DEFAULT_API_URL: &str = "https://site.api.espn.com/apis/site/v2/sports";
const CONCURRENCY: usize = 6;
const REQUEST_TIMEOUT_SECONDS: i64 = 15;
const BULK_SOCCER_MIN_LEAGUES: usize = 3;
const MATCHING_STALE_MINUTES: i64 = 30;
const FETCH_LOCK_SECONDS: u64 = 120;
const FETCH_LOCK_WAIT_SECONDS: u64 = 10;
const FETCH_LOCK_WAIT_JOB_SECONDS: u64 = 60;
const PAUSE_MINUTES: i64 = 10;
const PAUSE_MIN_FAILURES: usize = 3;
const LIVE_DETAILS_CACHE_SECONDS: i64 = 30;
const SEASON_CACHE_HOURS: i64 = 24;
const MAX_RANGE_DAYS: i64 = 14;
const DAY: i64 = 86_400;

/// A request's outcome as `Http::pool()` leaves it: a response, or the failure.
pub enum Answer {
    Response { status: u16, body: Vec<u8> },
    Failed(String),
}

impl Answer {
    pub fn successful(&self) -> bool {
        matches!(self, Self::Response { status, .. } if (200..300).contains(status))
    }

    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Response { status, .. } => Some(*status),
            Self::Failed(_) => None,
        }
    }

    /// `json_decode($response->body(), true)`.
    pub fn json(&self) -> Value {
        match self {
            Self::Response { body, .. } => serde_json::from_slice(body)
                .map(crate::support::json::decoded_as_array)
                .unwrap_or(Value::Null),
            Self::Failed(_) => Value::Null,
        }
    }

    pub fn reason(&self) -> String {
        match self {
            Self::Response { status, .. } => format!("HTTP {status}"),
            Self::Failed(message) => message.clone(),
        }
    }
}

/// `Http::timeout(15)->acceptJson()->get($url, $query)`.
pub async fn fetch(url: String, query: Vec<(String, String)>) -> Answer {
    fetch_with(url, query, Vec::new()).await
}

/// [`fetch`] with extra headers.
pub async fn fetch_with(url: String, query: Vec<(String, String)>, headers: Vec<(String, String)>) -> Answer {
    let mut request = client::get(url)
        .accept_json()
        .query(query)
        .timeout(REQUEST_TIMEOUT_SECONDS.seconds());
    for (name, value) in &headers {
        request = request.header(name, value);
    }
    match request.send().await {
        Ok(response) => Answer::Response {
            status: response.status().as_u16(),
            body: response.bytes().to_vec(),
        },
        Err(client::Error::Status(response)) => Answer::Response {
            status: response.status().as_u16(),
            body: response.bytes().to_vec(),
        },
        Err(error) => Answer::Failed(error.to_string()),
    }
}

/// A connection test's failure: the status a request answered with, or why it failed (an
/// exception's message).
pub fn test_failure(answer: &Answer) -> String {
    match answer {
        Answer::Response { status, .. } => {
            laravel::lang::get!("The API answered with HTTP :status.", status = status.to_string())
        }
        Answer::Failed(message) => message.clone(),
    }
}

/// Requests sent at once (`Http::pool()`), answered in order.
pub async fn pool(requests: Vec<(String, Vec<(String, String)>)>) -> Vec<Answer> {
    stream::iter(requests)
        .map(|(url, query)| fetch(url, query))
        .buffered(CONCURRENCY)
        .collect()
        .await
}

pub struct Espn {
    pub enabled: bool,
    api_url: String,
    now: Timestamp,
    fetch_lock_wait: u64,
}

/// A league-day (or, without a league, an all-leagues soccer day) to fetch.
struct Miss {
    key: String,
    league: Option<&'static League>,
    day: Timestamp,
}

impl Espn {
    pub fn new(settings: &GeneralSettings, now: Timestamp) -> Self {
        let configured = settings.string("sports_espn_api_url").unwrap_or_default();
        let configured = crate::support::strings::trim(&configured);
        let api_url = if configured.is_empty() {
            DEFAULT_API_URL
        } else {
            configured
        };
        Self {
            enabled: settings.bool("sports_espn_enabled", false),
            api_url: api_url.trim_end_matches('/').to_owned(),
            now,
            fetch_lock_wait: FETCH_LOCK_WAIT_SECONDS,
        }
    }

    /// Background refreshes can wait longer for another worker's ESPN fetch to finish.
    pub fn set_background_fetch_wait(&mut self) {
        self.fetch_lock_wait = FETCH_LOCK_WAIT_JOB_SECONDS;
    }

    fn prefix(&self) -> String {
        format!("sports:espn:v4:{}", md5(&self.api_url))
    }

    fn cache_key(&self, league: &League, day: Timestamp) -> String {
        format!("{}:{}:{}", self.prefix(), league.id(), ymd(day))
    }

    fn all_soccer_key(&self, day: Timestamp) -> String {
        format!("{}:soccer-all:{}", self.prefix(), ymd(day))
    }

    fn season_key(&self, league: &League) -> String {
        format!("{}:season:{}", self.prefix(), league.id())
    }

    fn teams_key(&self, league_id: &str) -> String {
        format!("{}:teams:{league_id}", self.prefix())
    }

    fn pause_key(&self) -> String {
        format!("{}:paused", self.prefix())
    }

    fn lock_key(&self) -> String {
        format!("{}:fetching", self.prefix())
    }

    fn seconds_until(&self, at: Timestamp) -> i64 {
        at.as_second() - self.now.as_second()
    }

    /// `rawFixtures()`: every fixture of the leagues starting in `[from, to)`, soonest first.
    pub async fn raw_fixtures(
        &self,
        league_ids: &[String],
        from: Timestamp,
        to: Timestamp,
        live_scores: bool,
    ) -> Vec<Value> {
        self.collect(league_ids, from, to, live_scores, true).await.0
    }

    /// `cachedFixtures()`: from the cache alone, and whether it held every league-day.
    pub async fn cached_fixtures(&self, league_ids: &[String], from: Timestamp, to: Timestamp) -> (Vec<Value>, bool) {
        let (fixtures, missing) = self.collect(league_ids, from, to, false, false).await;
        (fixtures, missing == 0)
    }

    async fn collect(
        &self,
        league_ids: &[String],
        from: Timestamp,
        to: Timestamp,
        live_scores: bool,
        fetch_missing: bool,
    ) -> (Vec<Value>, usize) {
        let to = if to.as_second() > from.as_second() + MAX_RANGE_DAYS * DAY {
            Timestamp::from_second(from.as_second() + MAX_RANGE_DAYS * DAY).unwrap_or(to)
        } else {
            to
        };
        if to.as_second() <= from.as_second() {
            return (Vec::new(), 0);
        }
        let mut unique: Vec<&String> = Vec::new();
        for id in league_ids {
            if !unique.contains(&id) {
                unique.push(id);
            }
        }
        let leagues: Vec<&'static League> = unique.into_iter().filter_map(|id| catalog::espn_league(id)).collect();
        let (scoreboards, missing) = self
            .scoreboards(&leagues, &days(from, to), live_scores, fetch_missing, false)
            .await;
        (in_window(scoreboards, from, to), missing)
    }

    /// `forgetFixtures()`: the cached scoreboards of the leagues' days in `[from, to)` (and the
    /// all-soccer ones), so the next fetch reads them from ESPN.
    pub async fn forget_fixtures(&self, league_ids: &[String], from: Timestamp, to: Timestamp) {
        let mut leagues: Vec<&'static League> = Vec::new();
        for league in league_ids.iter().filter_map(|id| catalog::espn_league(id)) {
            if !leagues.iter().any(|known| std::ptr::eq(*known, league)) {
                leagues.push(league);
            }
        }
        let mut keys = Vec::new();
        for day in days(from, to) {
            keys.push(self.all_soccer_key(day));
            keys.extend(leagues.iter().map(|league| self.cache_key(league, day)));
        }
        php_cache::forget_many(&keys).await;
    }

    /// `scoreboards()`: each league-day's fixtures, cached where fresh, fetched otherwise.
    async fn scoreboards(
        &self,
        leagues: &[&'static League],
        days: &[Timestamp],
        live_scores: bool,
        fetch_missing: bool,
        holds_lock: bool,
    ) -> (Vec<Vec<Value>>, usize) {
        let soccer_ids: Vec<String> = leagues
            .iter()
            .filter(|league| league.sport == "soccer")
            .map(|league| league.id())
            .collect();
        let bulk_soccer = !live_scores && soccer_ids.len() > BULK_SOCCER_MIN_LEAGUES;
        let per_league: Vec<&'static League> = leagues
            .iter()
            .copied()
            .filter(|league| !bulk_soccer || league.sport != "soccer")
            .collect();

        let mut keys: Vec<String> = Vec::new();
        for league in &per_league {
            keys.push(self.season_key(league));
            for day in days {
                keys.push(self.cache_key(league, *day));
            }
        }
        if bulk_soccer {
            keys.extend(days.iter().map(|day| self.all_soccer_key(*day)));
        }
        let cache: std::collections::HashMap<String, Value> = keys
            .iter()
            .cloned()
            .zip(php_cache::many(&keys).await)
            .filter_map(|(key, value)| Some((key, value?)))
            .collect();

        let mut results: Vec<Vec<Value>> = Vec::new();
        let mut soccer_days: Vec<Value> = Vec::new();
        let mut misses: Vec<Miss> = Vec::new();
        for league in &per_league {
            let season = cache.get(&self.season_key(league));
            for day in days {
                if is_out_of_season(season, *day) {
                    continue;
                }
                let key = self.cache_key(league, *day);
                let cached = cache.get(&key);
                let fixtures = get(cached, "fixtures").filter(|fixtures| is_array(Some(fixtures)));
                let fresh = get(cached, "fresh_until").map_or(0, crate::support::json::int) >= self.now.as_second();
                match fixtures {
                    Some(fixtures) if !live_scores || fresh => {
                        results.push(items(Some(fixtures)).into_iter().cloned().collect())
                    }
                    _ => misses.push(Miss {
                        key,
                        league: Some(league),
                        day: *day,
                    }),
                }
            }
        }
        if bulk_soccer {
            for day in days {
                let key = self.all_soccer_key(*day);
                match cache.get(&key).filter(|cached| is_array(Some(cached))) {
                    Some(cached) => soccer_days.push(cached.clone()),
                    None => misses.push(Miss {
                        key,
                        league: None,
                        day: *day,
                    }),
                }
            }
        }

        if !fetch_missing {
            let missing = misses.len();
            return (with_soccer_days(results, &soccer_days, &soccer_ids), missing);
        }

        // A wide matching fetch goes one at a time; a second waits, then reads the cache
        if !misses.is_empty() && !live_scores && !holds_lock {
            let Some(lock) = CacheLock::block(&self.lock_key(), FETCH_LOCK_SECONDS, self.fetch_lock_wait).await else {
                let missing = misses.len();
                tracing::warn!(
                    missing,
                    wait_seconds = self.fetch_lock_wait,
                    "ESPN scoreboard fetch lock timed out; returning cached results"
                );
                return (with_soccer_days(results, &soccer_days, &soccer_ids), missing);
            };
            let fetched = Box::pin(self.scoreboards(leagues, days, live_scores, fetch_missing, true)).await;
            lock.release().await;
            return fetched;
        }

        // A league whose season isn't known yet is asked for one day first
        let mut first: Vec<(String, Miss)> = Vec::new();
        let mut later: Vec<Miss> = Vec::new();
        for miss in misses {
            let group = miss.league.map_or_else(|| miss.key.clone(), |league| league.id());
            let season_known = miss
                .league
                .is_some_and(|league| is_array(cache.get(&self.season_key(league))));
            match first.iter_mut().find(|(existing, _)| *existing == group) {
                Some((_, existing)) if miss.league.is_none() => *existing = miss,
                None if miss.league.is_none() || !season_known => first.push((group, miss)),
                _ => later.push(miss),
            }
        }
        let first: Vec<Miss> = first.into_iter().map(|(_, miss)| miss).collect();
        let (fetched, fetched_days) = self.fetch_scoreboards(first).await;
        results.extend(fetched);
        soccer_days.extend(fetched_days);
        if !later.is_empty() {
            let season_keys: Vec<String> = later
                .iter()
                .filter_map(|miss| miss.league.map(|league| self.season_key(league)))
                .collect();
            let seasons: std::collections::HashMap<String, Value> = season_keys
                .iter()
                .cloned()
                .zip(php_cache::many(&season_keys).await)
                .filter_map(|(key, value)| Some((key, value?)))
                .collect();
            let later: Vec<Miss> = later
                .into_iter()
                .filter(|miss| {
                    let season = miss.league.and_then(|league| seasons.get(&self.season_key(league)));
                    !is_out_of_season(season, miss.day)
                })
                .collect();
            let (fetched, fetched_days) = self.fetch_scoreboards(later).await;
            results.extend(fetched);
            soccer_days.extend(fetched_days);
        }
        (with_soccer_days(results, &soccer_days, &soccer_ids), 0)
    }

    /// `fetchScoreboards()`: the misses in parallel batches, each cached.
    async fn fetch_scoreboards(&self, misses: Vec<Miss>) -> (Vec<Vec<Value>>, Vec<Value>) {
        let mut results = Vec::new();
        let mut soccer_days = Vec::new();
        let mut misses = misses.into_iter().peekable();
        while misses.peek().is_some() {
            let batch: Vec<Miss> = misses.by_ref().take(CONCURRENCY).collect();
            if self.is_paused().await {
                results.extend(batch.iter().map(|_| Vec::new()));
                continue;
            }
            let requests = batch
                .iter()
                .map(|miss| match miss.league {
                    None => (
                        format!("{}/soccer/all/scoreboard", self.api_url),
                        vec![
                            ("dates".to_owned(), ymd(miss.day)),
                            ("limit".to_owned(), "1000".to_owned()),
                        ],
                    ),
                    Some(league) => (self.scoreboard_url(league), scoreboard_query(league, miss.day)),
                })
                .collect();
            let answers = pool(requests).await;
            self.pause_if_refused(&answers).await;
            for (miss, answer) in batch.iter().zip(answers) {
                let league_id = miss
                    .league
                    .map_or_else(|| "soccer/all".to_owned(), |league| league.id());
                let Some(json) = read_scoreboard(&answer, &league_id, miss.day) else {
                    let negative = match miss.league {
                        None => json!([]),
                        Some(_) => json!({ "fixtures": [], "fresh_until": self.now.as_second() + 60 }),
                    };
                    php_cache::put(&miss.key, &negative, 60).await;
                    results.push(Vec::new());
                    continue;
                };
                match miss.league {
                    None => {
                        let by_league = parse_all_soccer_scoreboard(&json);
                        let all: Vec<Value> = by_league
                            .values()
                            .flat_map(|fixtures| items(Some(fixtures)).into_iter().cloned())
                            .collect();
                        let ttl = self
                            .seconds_until(self.ttl(&all, miss.day))
                            .max(MATCHING_STALE_MINUTES * 60);
                        let by_league = Value::Object(by_league);
                        php_cache::put(&miss.key, &by_league, ttl).await;
                        soccer_days.push(by_league);
                    }
                    Some(league) => {
                        self.remember_season(league, &json).await;
                        let fixtures = parse_scoreboard(&json, &league.id());
                        let fresh_until = self.ttl(&fixtures, miss.day);
                        let ttl = self.seconds_until(fresh_until).max(MATCHING_STALE_MINUTES * 60);
                        php_cache::put(
                            &miss.key,
                            &json!({ "fixtures": fixtures, "fresh_until": fresh_until.as_second() }),
                            ttl,
                        )
                        .await;
                        results.push(fixtures);
                    }
                }
            }
        }
        (results, soccer_days)
    }

    /// `testConnection()`: today's games in the catalog's first league (the NFL), from `api_url`
    /// when one is given, else the configured one.
    pub async fn test_connection(&self, api_url: Option<&str>) -> Result<usize, String> {
        let league = &catalog::ESPN[0];
        let base = match api_url.map(crate::support::strings::trim).filter(|url| !url.is_empty()) {
            Some(url) => url.trim_end_matches('/').to_owned(),
            None => self.api_url.clone(),
        };
        let url = format!("{base}/{}/{}/scoreboard", league.sport, league.slug);
        let answer = fetch(url, scoreboard_query(league, self.now)).await;
        if !answer.successful() {
            return Err(test_failure(&answer));
        }
        match answer.json().get("events") {
            Some(Value::Array(events)) => Ok(events.len()),
            Some(Value::Object(events)) => Ok(events.len()),
            _ => Err(laravel::lang::get!("The API answered, but not with a scoreboard.")),
        }
    }

    fn scoreboard_url(&self, league: &League) -> String {
        format!("{}/{}/{}/scoreboard", self.api_url, league.sport, league.slug)
    }

    fn teams_url(&self, league: &League) -> String {
        format!("{}/{}/{}/teams", self.api_url, league.sport, league.slug)
    }

    async fn is_paused(&self) -> bool {
        php_cache::has(&self.pause_key()).await
    }

    /// `pauseIfRefused()`: a refused (403/429) or mostly failed batch pauses requests.
    async fn pause_if_refused(&self, answers: &[Answer]) {
        let outcomes: Vec<_> = answers
            .iter()
            .map(|answer| (answer.successful(), answer.status()))
            .collect();
        if let Some(failed) = pause_for(&outcomes) {
            php_cache::put(&self.pause_key(), &json!(true), PAUSE_MINUTES * 60).await;
            tracing::warn!(
                minutes = PAUSE_MINUTES,
                failed,
                of = answers.len(),
                "ESPN requests paused"
            );
        }
    }

    /// `rememberSeason()`: the scoreboard's season window, for a day.
    async fn remember_season(&self, league: &League, json: &Value) {
        let window = |key: &str| {
            text(path(Some(json), &["leagues", "0", key]))
                .as_deref()
                .and_then(parse_instant)
        };
        if let (Some(start), Some(end)) = (window("calendarStartDate"), window("calendarEndDate"))
            && end.as_second() > start.as_second()
        {
            php_cache::put(
                &self.season_key(league),
                &json!([zulu(start), zulu(end)]),
                SEASON_CACHE_HOURS * 3600,
            )
            .await;
        }
    }

    /// `ttl()`: a minute while a game is on or about to start, hours once the day is long over.
    fn ttl(&self, fixtures: &[Value], day: Timestamp) -> Timestamp {
        let now = self.now.as_second();
        let at = |seconds: i64| Timestamp::from_second(now + seconds).unwrap_or(self.now);
        for fixture in fixtures {
            let state = get(Some(fixture), "state").and_then(Value::as_str);
            let starts_soon = state == Some("scheduled")
                && get(Some(fixture), "start")
                    .and_then(Value::as_str)
                    .and_then(parse_instant)
                    .is_some_and(|start| start.as_second() < now + 1800);
            if state == Some("live") || starts_soon {
                return at(60);
            }
        }
        if day.as_second() + 2 * DAY < now {
            return at(6 * 3600);
        }
        if fixtures.is_empty() || day.as_second() - DAY > now {
            at(3600)
        } else {
            at(600)
        }
    }

    /// `fixtureDetails()`: one game's summary, cached by how soon it can change (crests
    /// as ESPN serves them).
    pub async fn fixture_details(&self, league_id: &str, fixture_id: &str) -> Option<Value> {
        let league = catalog::espn_league(league_id)?;
        if !self.enabled {
            return None;
        }
        let key = format!("{}:details:{league_id}:{fixture_id}", self.prefix());
        if let Some(cached) = php_cache::get(&key).await {
            return (cached != Value::Bool(false)).then_some(cached);
        }
        if self.is_paused().await {
            return None;
        }
        let answer = fetch(
            format!("{}/{}/{}/summary", self.api_url, league.sport, league.slug),
            vec![("event".to_owned(), fixture_id.to_owned())],
        )
        .await;
        self.pause_if_refused(std::slice::from_ref(&answer)).await;
        let details = answer
            .successful()
            .then(|| parse_fixture_details(&answer.json(), league_id))
            .flatten();
        let Some(details) = details else {
            tracing::warn!(
                league = league_id,
                fixture = fixture_id,
                reason = answer.reason(),
                "ESPN game details fetch failed"
            );
            php_cache::put(&key, &json!(false), 60).await;
            return None;
        };
        let expiry = details_expiry(&details["fixture"], LIVE_DETAILS_CACHE_SECONDS, self.now);
        php_cache::put(&key, &details, expiry).await;
        Some(details)
    }

    /// `teams()`: every team of the league, from the week-long cache or ESPN.
    pub async fn teams(&self, league_id: &str) -> Vec<Value> {
        let Some(league) = catalog::espn_league(league_id) else {
            return Vec::new();
        };
        let key = self.teams_key(league_id);
        if let Some(Value::Array(teams)) = php_cache::get(&key).await {
            return teams;
        }
        if let Some(Value::Object(teams)) = php_cache::get(&key).await {
            return teams.into_iter().map(|(_, team)| team).collect();
        }
        if self.is_paused().await {
            return Vec::new();
        }
        let answer = fetch(self.teams_url(league), vec![("limit".to_owned(), "1000".to_owned())]).await;
        self.store_teams(&key, league_id, &answer).await
    }

    /// `teamsByLeague()`: the cached lists, and the missing ones fetched (one fetch at a time).
    pub async fn teams_by_league(&self, league_ids: &[String], fetch_missing: bool) -> Vec<(String, Vec<Value>)> {
        self.teams_by_league_locked(league_ids, fetch_missing, false).await
    }

    async fn teams_by_league_locked(
        &self,
        league_ids: &[String],
        fetch_missing: bool,
        holds_lock: bool,
    ) -> Vec<(String, Vec<Value>)> {
        let mut leagues: Vec<&'static League> = Vec::new();
        for id in league_ids {
            if let Some(league) = catalog::espn_league(id)
                && !leagues.iter().any(|known| known.id() == league.id())
            {
                leagues.push(league);
            }
        }
        let keys: Vec<String> = leagues.iter().map(|league| self.teams_key(&league.id())).collect();
        let cached = php_cache::many(&keys).await;
        let mut teams: Vec<(String, Vec<Value>)> = Vec::new();
        let mut misses: Vec<(String, &'static League)> = Vec::new();
        for ((key, league), value) in keys.into_iter().zip(&leagues).zip(cached) {
            match value.filter(|value| is_array(Some(value))) {
                Some(value) => teams.push((league.id(), items(Some(&value)).into_iter().cloned().collect())),
                None => misses.push((key, league)),
            }
        }
        if !fetch_missing {
            return teams;
        }
        if !misses.is_empty() && !holds_lock {
            let Some(lock) = CacheLock::block(&self.lock_key(), FETCH_LOCK_SECONDS, self.fetch_lock_wait).await else {
                tracing::warn!(
                    missing = misses.len(),
                    wait_seconds = self.fetch_lock_wait,
                    "ESPN teams fetch lock timed out; returning cached results"
                );
                return teams;
            };
            let fetched = Box::pin(self.teams_by_league_locked(league_ids, fetch_missing, true)).await;
            lock.release().await;
            return fetched;
        }
        for batch in misses.chunks(CONCURRENCY) {
            if self.is_paused().await {
                break;
            }
            let requests = batch
                .iter()
                .map(|(_, league)| (self.teams_url(league), vec![("limit".to_owned(), "1000".to_owned())]))
                .collect();
            let answers = pool(requests).await;
            self.pause_if_refused(&answers).await;
            for ((key, league), answer) in batch.iter().zip(answers) {
                let stored = self.store_teams(key, &league.id(), &answer).await;
                teams.push((league.id(), stored));
            }
        }
        teams
    }

    /// `storeTeams()`: a week for a list (or a 404, which won't change), five minutes after a failure.
    async fn store_teams(&self, key: &str, league_id: &str, answer: &Answer) -> Vec<Value> {
        if answer.status() == Some(404) {
            php_cache::put(key, &json!([]), 7 * DAY).await;
            return Vec::new();
        }
        if !answer.successful() {
            tracing::warn!(league = league_id, reason = answer.reason(), "ESPN teams fetch failed");
            php_cache::put(key, &json!([]), 300).await;
            return Vec::new();
        }
        let teams = parse_teams(&answer.json());
        php_cache::put(key, &Value::Array(teams.clone()), 7 * DAY).await;
        teams
    }
}

/// `days()`: the ESPN days covering `[from, to)`, a day either side.
fn days(from: Timestamp, to: Timestamp) -> Vec<Timestamp> {
    let mut days = Vec::new();
    let mut day = start_of_day(Timestamp::from_second(from.as_second() - DAY).unwrap_or(from)).as_second();
    while day <= to.as_second() + DAY {
        if let Ok(at) = Timestamp::from_second(day) {
            days.push(at);
        }
        day += DAY;
    }
    days
}

/// Each league-day's fixtures that start in `[from, to)`, one per game, soonest first.
fn in_window(scoreboards: Vec<Vec<Value>>, from: Timestamp, to: Timestamp) -> Vec<Value> {
    let mut fixtures: Vec<(String, Value)> = Vec::new();
    for fixture in scoreboards.into_iter().flatten() {
        let Some(start) = get(Some(&fixture), "start")
            .and_then(Value::as_str)
            .and_then(parse_instant)
        else {
            continue;
        };
        if start.as_second() < from.as_second() || start.as_second() >= to.as_second() {
            continue;
        }
        let key = format!(
            "{}:{}",
            crate::support::json::to_string(&fixture["league_id"]),
            crate::support::json::to_string(&fixture["id"])
        );
        match fixtures.iter_mut().find(|(existing, _)| *existing == key) {
            Some((_, existing)) => *existing = fixture,
            None => fixtures.push((key, fixture)),
        }
    }
    let mut fixtures: Vec<Value> = fixtures.into_iter().map(|(_, fixture)| fixture).collect();
    fixtures.sort_by(|a, b| start_text(a).cmp(start_text(b)));
    fixtures
}

pub fn start_text(fixture: &Value) -> &str {
    fixture.get("start").and_then(Value::as_str).unwrap_or("")
}

/// `withSoccerDays()`: the requested soccer leagues' fixtures from all-leagues days.
fn with_soccer_days(mut results: Vec<Vec<Value>>, soccer_days: &[Value], soccer_ids: &[String]) -> Vec<Vec<Value>> {
    for by_league in soccer_days {
        for league_id in soccer_ids {
            results.push(items(get(Some(by_league), league_id)).into_iter().cloned().collect());
        }
    }
    results
}

/// `isOutOfSeason()`: more than a day outside the league's last known season window.
fn is_out_of_season(season: Option<&Value>, day: Timestamp) -> bool {
    let Some(Value::Array(window)) = season else {
        return false;
    };
    if window.len() != 2 {
        return false;
    }
    let bound = |value: &Value| value.as_str().and_then(parse_instant);
    match (bound(&window[0]), bound(&window[1])) {
        (Some(start), Some(end)) => {
            day.as_second() + DAY < start.as_second() || day.as_second() - DAY > end.as_second()
        }
        _ => false,
    }
}

fn scoreboard_query(league: &League, day: Timestamp) -> Vec<(String, String)> {
    let mut query = vec![("dates".to_owned(), ymd(day)), ("limit".to_owned(), "500".to_owned())];
    for (key, value) in league.query.iter().flatten() {
        let value = crate::support::json::to_string(value);
        match query.iter_mut().find(|(existing, _)| existing == key) {
            Some((_, existing)) => *existing = value,
            None => query.push((key.clone(), value)),
        }
    }
    query
}

/// `readScoreboard()`: the decoded body, or `None` (logged) for a failed request.
fn read_scoreboard(answer: &Answer, league_id: &str, day: Timestamp) -> Option<Value> {
    if !answer.successful() {
        tracing::warn!(
            league = league_id,
            day = ymd(day),
            reason = answer.reason(),
            "ESPN scoreboard fetch failed"
        );
        return None;
    }
    let json = answer.json();
    Some(if is_array(Some(&json)) { json } else { json!([]) })
}

/// `detailsExpiry()`: seconds a game's details stay good, by how soon they can change.
pub fn details_expiry(fixture: &Value, live_seconds: i64, now: Timestamp) -> i64 {
    let start = get(Some(fixture), "start")
        .and_then(Value::as_str)
        .and_then(parse_instant)
        .map_or(now.as_second(), |start| start.as_second());
    let now = now.as_second();
    match get(Some(fixture), "state").and_then(Value::as_str) {
        Some("live") => live_seconds,
        Some("scheduled") => {
            if start < now + 1800 {
                live_seconds
            } else {
                900
            }
        }
        Some("finished") => {
            if start + 2 * DAY < now {
                6 * 3600
            } else {
                600
            }
        }
        _ => 3600,
    }
}

/// `parseAllSoccerScoreboard()`: the all-leagues soccer scoreboard's fixtures by league.
pub fn parse_all_soccer_scoreboard(json: &Value) -> Map<String, Value> {
    let mut by_league = Map::new();
    let Some(events) = array(get(Some(json), "events")) else {
        return by_league;
    };
    for event in items(Some(events)) {
        if !is_array(Some(event)) {
            continue;
        }
        let uid = crate::support::json::to_string(get(Some(event), "uid").unwrap_or(&Value::Null));
        let Some(espn_id) = uid
            .split("~l:")
            .nth(1)
            .and_then(|rest| rest.split_once('~'))
            .map(|(id, _)| id)
            .filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
        else {
            continue;
        };
        let Some(league) = catalog::ESPN
            .iter()
            .rev()
            .find(|league| league.sport == "soccer" && league.espn_id.as_deref() == Some(espn_id))
        else {
            continue;
        };
        let league_id = league.id();
        if let Some(mut fixture) = parse_event(event, &league_id) {
            fixture.insert("league_logo".into(), json!(league.logo));
            if let Value::Array(list) = by_league.entry(league_id).or_insert_with(|| json!([])) {
                list.push(Value::Object(fixture));
            }
        }
    }
    by_league
}

/// `parseScoreboard()`: a scoreboard's fixtures, skipping events it can't date.
pub fn parse_scoreboard(json: &Value, league_id: &str) -> Vec<Value> {
    let Some(events) = array(get(Some(json), "events")) else {
        return Vec::new();
    };
    let league_logo = league_logo(path(Some(json), &["leagues", "0", "logos"]))
        .or_else(|| catalog::espn_league(league_id).and_then(|league| league.logo.clone()));
    items(Some(events))
        .into_iter()
        .filter(|event| is_array(Some(event)))
        .filter_map(|event| parse_event(event, league_id))
        .map(|mut fixture| {
            fixture.insert("league_logo".into(), json!(league_logo));
            Value::Object(fixture)
        })
        .collect()
}

/// `leagueLogo()`: the dark-background logo where listed, else the first.
fn league_logo(logos: Option<&Value>) -> Option<String> {
    let logos = array(logos)?;
    for logo in items(Some(logos)) {
        if is_array(Some(logo))
            && items(get(Some(logo), "rel"))
                .into_iter()
                .any(|rel| rel.as_str() == Some("dark"))
        {
            return text(get(Some(logo), "href"));
        }
    }
    text(path(Some(logos), &["0", "href"]))
}

/// `parseEvent()`.
pub fn parse_event(event: &Value, league_id: &str) -> Option<Map<String, Value>> {
    let id = text(get(Some(event), "id"));
    let competition = array(path(Some(event), &["competitions", "0"]));
    let start = text(get(Some(event), "date"))
        .or_else(|| text(get(competition, "date")))
        .as_deref()
        .and_then(parse_instant);
    let (id, start) = (id?, start?);

    let (mut home, mut away) = (Value::Null, Value::Null);
    for competitor in items(get(competition, "competitors")) {
        if !is_array(Some(competitor)) {
            continue;
        }
        let Some(side) = parse_competitor(competitor) else {
            continue;
        };
        if get(Some(competitor), "homeAway").and_then(Value::as_str) == Some("away") {
            away = side;
        } else {
            home = side;
        }
    }

    let mut broadcasts: Vec<String> = Vec::new();
    for broadcast in items(get(competition, "broadcasts")) {
        let names = if is_array(Some(broadcast)) {
            items(get(Some(broadcast), "names"))
        } else {
            Vec::new()
        };
        for name in names {
            if let Some(name) = text(Some(name))
                && !broadcasts.contains(&name)
            {
                broadcasts.push(name);
            }
        }
    }

    let status = get(Some(event), "status").or_else(|| get(competition, "status"));
    let kind = array(get(status, "type"));

    let mut fixture = Map::new();
    fixture.insert("id".into(), json!(id));
    fixture.insert("league_id".into(), json!(league_id));
    fixture.insert("start".into(), json!(zulu(start)));
    fixture.insert("state".into(), json!(state(kind)));
    fixture.insert(
        "status_detail".into(),
        json!(text(get(kind, "shortDetail")).unwrap_or_default()),
    );
    fixture.insert("name".into(), json!(text(get(Some(event), "name"))));
    fixture.insert("broadcasts".into(), json!(broadcasts));
    fixture.insert("venue".into(), json!(text(path(competition, &["venue", "fullName"]))));
    fixture.insert("home".into(), home);
    fixture.insert("away".into(), away);
    Some(fixture)
}

/// `parseFixtureDetails()`: the summary's game and its sections, or `None` without one.
pub fn parse_fixture_details(json: &Value, league_id: &str) -> Option<Value> {
    let header = array(get(Some(json), "header"))?;
    let fixture = parse_event(header, league_id)?;
    let mut details = Map::new();
    details.insert("fixture".into(), Value::Object(fixture));
    for (key, value) in espn_details::parse(json) {
        details.insert(key, value);
    }
    Some(Value::Object(details))
}

/// `state()`: stoppages are postponed whatever ESPN's coarse state says.
fn state(kind: Option<&Value>) -> &'static str {
    let name = crate::support::json::to_string(get(kind, "name").unwrap_or(&Value::Null)).to_uppercase();
    if ["POSTPONED", "CANCELED", "CANCELLED", "SUSPENDED", "ABANDONED"]
        .iter()
        .any(|stoppage| name.contains(stoppage))
    {
        return "postponed";
    }
    match get(kind, "state").and_then(Value::as_str) {
        Some("in") => "live",
        Some("post") => "finished",
        _ => "scheduled",
    }
}

fn parse_competitor(competitor: &Value) -> Option<Value> {
    let team = array(get(Some(competitor), "team")).and_then(parse_team)?;
    let score = match get(Some(competitor), "score") {
        Some(score @ (Value::Array(_) | Value::Object(_))) => text(get(Some(score), "displayValue")),
        other => text(other),
    };
    Some(json!({
        "score": score,
        "winner": get(Some(competitor), "winner") == Some(&Value::Bool(true)),
        "team": team,
    }))
}

/// `parseTeam()`.
pub fn parse_team(team: &Value) -> Option<Value> {
    let id = text(get(Some(team), "id"))?;
    let display = text(get(Some(team), "displayName"))
        .or_else(|| text(get(Some(team), "name")))
        .unwrap_or_else(|| id.clone());
    Some(json!({
        "id": id,
        "display_name": display,
        "short_name": text(get(Some(team), "shortDisplayName")).unwrap_or_else(|| display.clone()),
        "nickname": text(get(Some(team), "name")).unwrap_or_else(|| display.clone()),
        "abbreviation": text(get(Some(team), "abbreviation")).unwrap_or_default(),
        "location": text(get(Some(team), "location")),
        "logo": text(get(Some(team), "logo")).or_else(|| text(path(Some(team), &["logos", "0", "href"]))),
        "color": hex(get(Some(team), "color")),
        "alternate_color": hex(get(Some(team), "alternateColor")),
    }))
}

/// `parseTeams()`: a `/teams` answer's teams, by name (`strcasecmp`).
pub fn parse_teams(json: &Value) -> Vec<Value> {
    let Some(wrappers) = array(path(Some(json), &["sports", "0", "leagues", "0", "teams"])) else {
        return Vec::new();
    };
    let mut teams: Vec<Value> = items(Some(wrappers))
        .into_iter()
        .filter_map(|wrapper| array(get(Some(wrapper), "team")).and_then(parse_team))
        .collect();
    teams.sort_by(|a, b| strcasecmp(&a["display_name"], &b["display_name"]));
    teams
}

/// PHP's `strcasecmp()`: ASCII case folded, byte order.
pub fn strcasecmp(a: &Value, b: &Value) -> std::cmp::Ordering {
    let fold = |value: &Value| crate::support::json::to_string(value).to_ascii_lowercase();
    fold(a).cmp(&fold(b))
}

/// Whether a batch's answers (each `(successful, status)`) pause ESPN requests, and if so how
/// many failed. A refusal (403 or 429) always does, and so does most of a batch failing with
/// ESPN down or slow (a 5xx, or no answer). Any other 4xx is about that one request (a league
/// or day ESPN doesn't serve), so it pauses nothing: one bad league must not stop the scores
/// of every other.
fn pause_for(outcomes: &[(bool, Option<u16>)]) -> Option<usize> {
    let mut failed = 0;
    let mut refused = false;
    for (successful, status) in outcomes {
        if *successful {
            continue;
        }
        match status {
            Some(403 | 429) => {
                failed += 1;
                refused = true;
            }
            Some(400..=499) => {}
            _ => failed += 1,
        }
    }
    (refused || (failed >= PAUSE_MIN_FAILURES && failed * 2 >= outcomes.len())).then_some(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_refusals_and_outages_pause_requests() {
        let ok = (true, Some(200));
        // One league ESPN answers 400 for, on every day of a batch
        assert_eq!(pause_for(&[(false, Some(400)); 6]), None);
        assert_eq!(
            pause_for(&[(false, Some(404)), (false, Some(422)), (false, Some(400))]),
            None
        );
        assert_eq!(pause_for(&[ok, (false, Some(429))]), Some(1));
        assert_eq!(pause_for(&[ok, (false, Some(403))]), Some(1));
        assert_eq!(
            pause_for(&[(false, Some(503)), (false, None), (false, Some(500)), ok]),
            Some(3)
        );
        assert_eq!(
            pause_for(&[(false, Some(503)), (false, None), ok, ok, ok, ok, ok]),
            None
        );
    }

    #[test]
    fn maps_a_scoreboard_event() {
        let json = json!({
            "leagues": [{"logos": [{"href": "light.png", "rel": ["full"]}, {"href": "dark.png", "rel": ["full", "dark"]}]}],
            "events": [{
                "id": "401",
                "date": "2026-12-01T18:00Z",
                "name": "Away at Home",
                "status": {"type": {"state": "in", "shortDetail": "Q2 4:12", "name": "STATUS_IN_PROGRESS"}},
                "competitions": [{
                    "venue": {"fullName": "Arena"},
                    "broadcasts": [{"names": ["ESPN", "ESPN"]}, {"names": "ABC"}],
                    "competitors": [
                        {"homeAway": "home", "score": "14", "winner": false, "team": {"id": "1", "displayName": "Home Team", "color": "#AA00ff"}},
                        {"homeAway": "away", "score": {"displayValue": "7"}, "team": {"id": "2", "name": "Away"}},
                    ],
                }],
            }, {"id": "no-date"}],
        });
        let fixtures = parse_scoreboard(&json, "football/nfl");
        assert_eq!(fixtures.len(), 1);
        let fixture = &fixtures[0];
        assert_eq!(fixture["start"], json!("2026-12-01T18:00:00Z"));
        assert_eq!(fixture["state"], json!("live"));
        assert_eq!(fixture["broadcasts"], json!(["ESPN", "ABC"]));
        assert_eq!(fixture["home"]["team"]["color"], json!("aa00ff"));
        assert_eq!(fixture["away"]["score"], json!("7"));
        assert_eq!(fixture["away"]["team"]["display_name"], json!("Away"));
        assert_eq!(fixture["league_logo"], json!("dark.png"));
    }
}
