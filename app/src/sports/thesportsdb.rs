//! TheSportsDB (`TheSportsDbService`): whole days of games (cached by league), team lists,
//! game details and the livescore feed, with a per-minute request budget. Cached in the
//! editor's cache under the editor's keys and in its shapes.

use std::collections::HashMap;
use std::sync::LazyLock;

use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value, json};

use super::catalog::{self, League, hex, text};
use super::espn::{Answer, details_expiry, fetch_with, pool, start_text, strcasecmp};
use super::value::{array, get, is_array, items, parse_instant, path, start_of_day, ymd, zulu};
use crate::support::php_cache::{self, CacheLock};
use crate::support::settings::GeneralSettings;

pub const API_V1_URL: &str = "https://www.thesportsdb.com/api/v1/json";
pub const API_V2_URL: &str = "https://www.thesportsdb.com/api/v2/json";
pub const FREE_KEY: &str = "123";
const CONCURRENCY: usize = 4;
const REQUESTS_PER_MINUTE: i64 = 45;
const TEAM_REQUESTS_PER_MINUTE: i64 = 35;
const MATCHING_STALE_MINUTES: i64 = 30;
const FETCH_LOCK_SECONDS: u64 = 120;
const PAUSE_MINUTES: i64 = 5;
const PAUSE_MIN_FAILURES: usize = 3;
const LIVE_SCORES_CACHE_MINUTES: i64 = 2;
const LIVE_WINDOW_HOURS: i64 = 8;
const DAY_EVENT_LIMIT: usize = 1500;
const MAX_RANGE_DAYS: i64 = 14;
const DAY: i64 = 86_400;

const TEAM_SPORTS: [&str; 14] = [
    "Soccer",
    "Basketball",
    "Ice Hockey",
    "Rugby",
    "Cricket",
    "Volleyball",
    "Baseball",
    "American Football",
    "Handball",
    "Field Hockey",
    "Netball",
    "Lacrosse",
    "Australian Football",
    "Gaelic",
];
const FINISHED_STATUSES: [&str; 10] = [
    "FT",
    "AET",
    "AOT",
    "AP",
    "PEN",
    "FT_PEN",
    "AWD",
    "WO",
    "FINAL",
    "MATCH FINISHED",
];
const STOPPED_STATUSES: [&str; 10] = [
    "PST",
    "POST",
    "POSTPONED",
    "CANC",
    "CANCELLED",
    "CANCELED",
    "ABD",
    "ABANDONED",
    "SUSP",
    "SUSPENDED",
];
const SCHEDULED_STATUSES: [&str; 5] = ["", "NS", "TBD", "NOT STARTED", "SCHEDULED"];

/// Catalog leagues by TheSportsDB's own id (the last one listed wins, as PHP indexes them).
static BY_TSDB_ID: LazyLock<HashMap<String, &'static League>> = LazyLock::new(|| {
    catalog::THE_SPORTS_DB
        .iter()
        .filter_map(|league| Some((league.tsdb_id.clone()?, league)))
        .collect()
});

/// `TheSportsDbService::isUsableKey()`.
pub fn is_usable_key(key: &str) -> bool {
    let key = key.trim();
    !key.is_empty() && key != FREE_KEY
}

pub struct TheSportsDb {
    pub enabled: bool,
    api_key: String,
    now: Timestamp,
    timezone: TimeZone,
}

impl TheSportsDb {
    pub fn new(settings: &GeneralSettings, now: Timestamp, timezone: TimeZone) -> Self {
        let api_key =
            crate::support::strings::trim(&settings.string("sports_tsdb_api_key").unwrap_or_default()).to_owned();
        Self {
            enabled: settings.bool("sports_tsdb_enabled", false) && is_usable_key(&api_key),
            api_key,
            now,
            timezone,
        }
    }

    /// `testConnection()`: the NHL's teams, listed with `api_key` when one is given, else the
    /// configured one. The v2 API only answers paid keys, so this also tells a free one apart.
    pub async fn test_connection(&self, api_key: Option<&str>) -> Result<usize, String> {
        let api_key = match api_key.map(crate::support::strings::trim).filter(|key| !key.is_empty()) {
            Some(key) => key.to_owned(),
            None => self.api_key.clone(),
        };
        if !is_usable_key(&api_key) {
            return Err(crate::support::lang::trans(
                "A paid TheSportsDB API key is required.",
                &[],
            ));
        }
        let answer = fetch_with(
            format!("{API_V2_URL}/list/teams/4380"),
            Vec::new(),
            vec![("X-API-KEY".to_owned(), api_key)],
        )
        .await;
        if matches!(answer.status(), Some(400 | 401 | 403)) {
            return Err(crate::support::lang::trans(
                "TheSportsDB refused this API key. A paid key is required.",
                &[],
            ));
        }
        if !answer.successful() {
            return Err(super::espn::test_failure(&answer));
        }
        match answer.json().get("list") {
            Some(Value::Array(teams)) => Ok(teams.len()),
            Some(Value::Object(teams)) => Ok(teams.len()),
            _ => Err(crate::support::lang::trans(
                "The API answered, but not with a list of teams.",
                &[],
            )),
        }
    }

    fn key(suffix: &str) -> String {
        format!("sports:tsdb:v1:{suffix}")
    }

    fn day_key(day: Timestamp) -> String {
        Self::key(&format!("day:{}", ymd(day)))
    }

    fn league_day_key(league_id: &str, day: Timestamp) -> String {
        Self::key(&format!("league:{league_id}:{}", ymd(day)))
    }

    fn teams_key(league_id: &str) -> String {
        Self::key(&format!("teams:{league_id}"))
    }

    fn v1_url(&self, endpoint: &str) -> String {
        format!(
            "{API_V1_URL}/{}/{endpoint}",
            crate::support::url::rawurlencode(&self.api_key)
        )
    }

    fn at(&self, seconds: i64) -> Timestamp {
        Timestamp::from_second(self.now.as_second() + seconds).unwrap_or(self.now)
    }

    /// `rawFixtures()`.
    pub async fn raw_fixtures(
        &self,
        league_ids: &[String],
        from: Timestamp,
        to: Timestamp,
        live_scores: bool,
    ) -> Vec<Value> {
        let (fixtures, _) = self.collect(league_ids, from, to, live_scores, true).await;
        if live_scores {
            self.with_live_scores(fixtures).await
        } else {
            fixtures
        }
    }

    /// `cachedFixtures()`.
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
        let mut wanted: Vec<String> = Vec::new();
        for id in league_ids {
            if catalog::tsdb_league(id).is_some() && !wanted.contains(id) {
                wanted.push(id.clone());
            }
        }
        if to.as_second() <= from.as_second() || wanted.is_empty() {
            return (Vec::new(), 0);
        }
        let days = days(from, to);
        let mut markers = self.day_markers(&days).await;
        if fetch_missing {
            let stale: Vec<Timestamp> = days
                .iter()
                .zip(&markers)
                .filter(|(_, marker)| match marker {
                    Some(marker) if is_array(Some(marker)) => {
                        live_scores
                            && get(Some(marker), "fresh_until").map_or(0, crate::support::json::int)
                                < self.now.as_second()
                    }
                    _ => true,
                })
                .map(|(day, _)| *day)
                .collect();
            if !stale.is_empty() {
                // Another process fetching the same days will have cached them
                if let Some(lock) = CacheLock::try_acquire(&Self::key("fetching"), FETCH_LOCK_SECONDS).await {
                    self.fetch_days(&stale).await;
                    lock.release().await;
                }
                markers = self.day_markers(&days).await;
            }
        }

        let mut keys = Vec::new();
        let mut missing = 0;
        for (day, marker) in days.iter().zip(&markers) {
            let Some(marker) = marker.as_ref().filter(|marker| is_array(Some(marker))) else {
                missing += 1;
                continue;
            };
            for league in items(get(Some(marker), "leagues")) {
                let league = crate::support::json::to_string(league);
                if wanted.contains(&league) {
                    keys.push(Self::league_day_key(&league, *day));
                }
            }
        }
        let mut fixtures: Vec<(String, Value)> = Vec::new();
        for day_fixtures in php_cache::many(&keys).await {
            for fixture in items(day_fixtures.as_ref()) {
                let Some(start) = get(Some(fixture), "start")
                    .and_then(Value::as_str)
                    .and_then(parse_instant)
                else {
                    continue;
                };
                if start.as_second() >= from.as_second() && start.as_second() < to.as_second() {
                    let id = crate::support::json::to_string(&fixture["id"]);
                    match fixtures.iter_mut().find(|(existing, _)| *existing == id) {
                        Some((_, existing)) => *existing = fixture.clone(),
                        None => fixtures.push((id, fixture.clone())),
                    }
                }
            }
        }
        let mut fixtures: Vec<Value> = fixtures.into_iter().map(|(_, fixture)| fixture).collect();
        fixtures.sort_by(|a, b| start_text(a).cmp(start_text(b)));
        (self.with_team_names(fixtures).await, missing)
    }

    /// `forgetFixtures()`: the day markers of `[from, to)`, so the next fetch reads those days
    /// from TheSportsDB again.
    pub async fn forget_fixtures(&self, from: Timestamp, to: Timestamp) {
        let keys: Vec<String> = days(from, to).into_iter().map(Self::day_key).collect();
        php_cache::forget_many(&keys).await;
    }

    async fn day_markers(&self, days: &[Timestamp]) -> Vec<Option<Value>> {
        let keys: Vec<String> = days.iter().map(|day| Self::day_key(*day)).collect();
        php_cache::many(&keys).await
    }

    /// `fetchDays()`: whole days in parallel batches, as far as the budget goes.
    async fn fetch_days(&self, days: &[Timestamp]) {
        for batch in days.chunks(CONCURRENCY) {
            if self.is_paused().await || !self.spend_request_budget(batch.len() as i64, REQUESTS_PER_MINUTE).await {
                return;
            }
            let requests = batch
                .iter()
                .map(|day| (self.v1_url("eventsday.php"), vec![("d".to_owned(), date(*day))]))
                .collect();
            let answers = pool(requests).await;
            self.pause_if_refused(&answers).await;
            for (day, answer) in batch.iter().zip(answers) {
                self.store_day(*day, &answer).await;
            }
        }
    }

    /// `storeDay()`: a day's games cached by league, behind a marker naming the leagues.
    async fn store_day(&self, day: Timestamp, answer: &Answer) {
        let key = Self::day_key(day);
        if !answer.successful() {
            tracing::warn!(
                day = ymd(day),
                reason = self.failure_reason(answer),
                "TheSportsDB schedule fetch failed"
            );
            let previous = php_cache::get(&key).await;
            let leagues = previous
                .filter(|previous| is_array(Some(previous)))
                .and_then(|previous| previous.get("leagues").cloned())
                .unwrap_or(json!([]));
            php_cache::put(
                &key,
                &json!({ "fresh_until": self.now.as_second() + 60, "leagues": leagues }),
                60,
            )
            .await;
            return;
        }
        let mut json = answer.json();
        if let Some(events) = array(get(Some(&json), "events"))
            && items(Some(events)).len() >= DAY_EVENT_LIMIT
        {
            let events: Vec<Value> = items(Some(events)).into_iter().cloned().collect();
            json["events"] = Value::Array(self.with_events_by_sport(events, day).await);
        }
        let by_league = parse_events(&json, self.now);
        let all: Vec<Value> = by_league
            .iter()
            .flat_map(|(_, fixtures)| fixtures.iter().cloned())
            .collect();
        let fresh_until = self.ttl(&all, day);
        let expires_at = fresh_until
            .as_second()
            .max(self.now.as_second() + MATCHING_STALE_MINUTES * 60);
        for (league_id, fixtures) in &by_league {
            php_cache::put(
                &Self::league_day_key(league_id, day),
                &Value::Array(fixtures.clone()),
                expires_at + 300 - self.now.as_second(),
            )
            .await;
        }
        let leagues: Vec<&String> = by_league.iter().map(|(league_id, _)| league_id).collect();
        php_cache::put(
            &key,
            &json!({ "fresh_until": fresh_until.as_second(), "leagues": leagues }),
            expires_at - self.now.as_second(),
        )
        .await;
    }

    /// `withEventsBySport()`: a day cut short at the event limit, plus each team sport's own day.
    async fn with_events_by_sport(&self, events: Vec<Value>, day: Timestamp) -> Vec<Value> {
        let mut by_id: Vec<(String, Value)> = Vec::new();
        let mut add = |event: Value, replace: bool| {
            let id = crate::support::json::to_string(event.get("idEvent").unwrap_or(&Value::Null));
            match by_id.iter_mut().find(|(existing, _)| *existing == id) {
                Some((_, existing)) if replace => *existing = event,
                Some(_) => {}
                None => by_id.push((id, event)),
            }
        };
        // `array_column($events, null, 'idEvent')`: a later event with the same id wins
        for event in events.into_iter().filter(|event| is_array(Some(event))) {
            add(event, true);
        }
        for batch in TEAM_SPORTS.chunks(CONCURRENCY) {
            if self.is_paused().await || !self.spend_request_budget(batch.len() as i64, REQUESTS_PER_MINUTE).await {
                break;
            }
            let requests = batch
                .iter()
                .map(|sport| {
                    (
                        self.v1_url("eventsday.php"),
                        vec![("d".to_owned(), date(day)), ("s".to_owned(), (*sport).to_owned())],
                    )
                })
                .collect();
            let answers = pool(requests).await;
            self.pause_if_refused(&answers).await;
            for (sport, answer) in batch.iter().zip(answers) {
                if !answer.successful() {
                    tracing::warn!(
                        day = ymd(day),
                        sport,
                        reason = self.failure_reason(&answer),
                        "TheSportsDB schedule fetch failed"
                    );
                    continue;
                }
                let json = answer.json();
                // `$byId += ...`: events already listed keep their entry
                let sport_events: Vec<Value> = match array(get(Some(&json), "events")) {
                    Some(events) => items(Some(events))
                        .into_iter()
                        .filter(|event| is_array(Some(event)))
                        .cloned()
                        .collect(),
                    None => Vec::new(),
                };
                let mut unique: Vec<(String, Value)> = Vec::new();
                for event in sport_events {
                    let id = crate::support::json::to_string(event.get("idEvent").unwrap_or(&Value::Null));
                    match unique.iter_mut().find(|(existing, _)| *existing == id) {
                        Some((_, existing)) => *existing = event,
                        None => unique.push((id, event)),
                    }
                }
                for (_, event) in unique {
                    add(event, false);
                }
            }
        }
        by_id.into_iter().map(|(_, event)| event).collect()
    }

    /// `withTeamNames()`: each side's names from the league's cached team list.
    async fn with_team_names(&self, mut fixtures: Vec<Value>) -> Vec<Value> {
        let mut league_ids: Vec<String> = Vec::new();
        for fixture in &fixtures {
            let id = crate::support::json::to_string(&fixture["league_id"]);
            if !league_ids.contains(&id) {
                league_ids.push(id);
            }
        }
        let teams = self.teams_by_league(&league_ids, false).await;
        for fixture in &mut fixtures {
            let league_id = crate::support::json::to_string(&fixture["league_id"]);
            let Some((_, league_teams)) = teams.iter().find(|(id, _)| *id == league_id) else {
                continue;
            };
            for side in ["home", "away"] {
                let team_id = crate::support::json::to_string(&fixture[side]["team"]["id"]);
                // `array_column($teams, null, 'id')`: the last team with an id wins
                let Some(known) = league_teams
                    .iter()
                    .rev()
                    .find(|team| crate::support::json::to_string(&team["id"]) == team_id)
                else {
                    continue;
                };
                let logo = get(Some(&fixture[side]["team"]), "logo")
                    .cloned()
                    .unwrap_or_else(|| known.get("logo").cloned().unwrap_or(Value::Null));
                let mut team = known.clone();
                team["logo"] = logo;
                fixture[side]["team"] = team;
            }
        }
        fixtures
    }

    /// `withLiveScores()`: the livescore feed applied to games it could be reporting.
    async fn with_live_scores(&self, mut fixtures: Vec<Value>) -> Vec<Value> {
        let now = self.now.as_second();
        let may_be_live = |fixture: &Value| {
            matches!(
                get(Some(fixture), "state").and_then(Value::as_str),
                Some("scheduled" | "live")
            ) && get(Some(fixture), "start")
                .and_then(Value::as_str)
                .and_then(parse_instant)
                .is_some_and(|start| {
                    start.as_second() >= now - LIVE_WINDOW_HOURS * 3600 && start.as_second() <= now + 300
                })
        };
        if !fixtures.iter().any(may_be_live) {
            return fixtures;
        }
        let scores = self.live_scores().await;
        for fixture in &mut fixtures {
            let id = crate::support::json::to_string(&fixture["id"]);
            let Some(live) = scores.get(&id).filter(|_| may_be_live(fixture)) else {
                continue;
            };
            let field = |key: &str| live.get(key).and_then(Value::as_str).map(str::to_owned);
            let start = start_text(fixture).to_owned();
            let state = self.state(
                field("status").as_deref(),
                parse_instant(&start).unwrap_or(self.now),
                false,
            );
            fixture["state"] = json!(state);
            fixture["status_detail"] = json!(status_detail(
                state,
                field("status").as_deref(),
                field("progress").as_deref()
            ));
            if let Some(home) = field("home") {
                fixture["home"]["score"] = json!(home);
            }
            if let Some(away) = field("away") {
                fixture["away"]["score"] = json!(away);
            }
            let (home, away) = (fixture["home"]["score"].clone(), fixture["away"]["score"].clone());
            fixture["home"]["winner"] = json!(is_winner(state, &home, &away));
            fixture["away"]["winner"] = json!(is_winner(state, &away, &home));
        }
        fixtures
    }

    /// `liveScores()`: the livescore feed by event id, cached for two minutes.
    async fn live_scores(&self) -> Map<String, Value> {
        let key = Self::key("live");
        if let Some(Value::Object(cached)) = php_cache::get(&key).await {
            return cached;
        }
        if let Some(Value::Array(_)) = php_cache::get(&key).await {
            return Map::new();
        }
        if self.is_paused().await || !self.spend_request_budget(1, REQUESTS_PER_MINUTE).await {
            return Map::new();
        }
        let answer = fetch_with(
            format!("{API_V2_URL}/livescore/all"),
            Vec::new(),
            vec![("X-API-KEY".to_owned(), self.api_key.clone())],
        )
        .await;
        self.pause_if_refused(std::slice::from_ref(&answer)).await;
        if !answer.successful() {
            tracing::warn!(
                reason = self.failure_reason(&answer),
                "TheSportsDB livescore fetch failed"
            );
            php_cache::put(&key, &json!([]), 60).await;
            return Map::new();
        }
        let scores = parse_live_scores(&answer.json());
        php_cache::put(&key, &Value::Object(scores.clone()), LIVE_SCORES_CACHE_MINUTES * 60).await;
        scores
    }

    /// `fixtureDetails()`: the game, its stats and its timeline.
    pub async fn fixture_details(&self, league_id: &str, fixture_id: &str) -> Option<Value> {
        let league = catalog::tsdb_league(league_id)?;
        if !self.enabled {
            return None;
        }
        let key = Self::key(&format!("details:{league_id}:{fixture_id}"));
        if let Some(cached) = php_cache::get(&key).await {
            return (cached != Value::Bool(false)).then_some(cached);
        }
        if self.is_paused().await || !self.spend_request_budget(3, REQUESTS_PER_MINUTE).await {
            return None;
        }
        let requests = ["lookupevent", "lookupeventstats", "lookuptimeline"]
            .iter()
            .map(|endpoint| {
                (
                    self.v1_url(&format!("{endpoint}.php")),
                    vec![("id".to_owned(), fixture_id.to_owned())],
                )
            })
            .collect();
        let answers = pool(requests).await;
        self.pause_if_refused(&answers).await;
        let decoded: Vec<Value> = answers
            .iter()
            .map(|answer| {
                if answer.successful() {
                    answer.json()
                } else {
                    Value::Null
                }
            })
            .collect();
        let Some(mut details) = parse_fixture_details(&decoded[0], &decoded[1], &decoded[2], league, self.now) else {
            tracing::warn!(
                league = league_id,
                fixture = fixture_id,
                reason = self.failure_reason(&answers[0]),
                "TheSportsDB game details fetch failed"
            );
            php_cache::put(&key, &json!(false), 60).await;
            return None;
        };
        let fixture = self.with_live_scores(vec![details["fixture"].clone()]).await.remove(0);
        details["fixture"] = fixture;
        let expiry = details_expiry(&details["fixture"], LIVE_SCORES_CACHE_MINUTES * 60, self.now);
        php_cache::put(&key, &details, expiry).await;
        Some(details)
    }

    /// `teamsByLeague()`: cached lists, the missing ones fetched as far as the budget goes.
    pub async fn teams_by_league(&self, league_ids: &[String], fetch_missing: bool) -> Vec<(String, Vec<Value>)> {
        let mut leagues: Vec<String> = Vec::new();
        for id in league_ids {
            if catalog::tsdb_league(id).is_some() && !leagues.contains(id) {
                leagues.push(id.clone());
            }
        }
        let keys: Vec<String> = leagues.iter().map(|id| Self::teams_key(id)).collect();
        let cached = php_cache::many(&keys).await;
        let mut teams: Vec<(String, Vec<Value>)> = Vec::new();
        let mut misses: Vec<(String, String)> = Vec::new();
        for ((key, league_id), value) in keys.into_iter().zip(leagues).zip(cached) {
            match value.filter(|value| is_array(Some(value))) {
                Some(value) => teams.push((league_id, items(Some(&value)).into_iter().cloned().collect())),
                None => misses.push((key, league_id)),
            }
        }
        if !fetch_missing {
            return teams;
        }
        for batch in misses.chunks(CONCURRENCY) {
            if self.is_paused().await
                || !self
                    .spend_request_budget(batch.len() as i64, TEAM_REQUESTS_PER_MINUTE)
                    .await
            {
                break;
            }
            let requests = batch
                .iter()
                .map(|(_, league_id)| {
                    let name = catalog::tsdb_league(league_id)
                        .map(|league| league.name.clone())
                        .unwrap_or_default();
                    (self.v1_url("search_all_teams.php"), vec![("l".to_owned(), name)])
                })
                .collect();
            let answers = pool(requests).await;
            self.pause_if_refused(&answers).await;
            for ((key, league_id), answer) in batch.iter().zip(answers) {
                let stored = self.store_teams(key, league_id, &answer).await;
                teams.push((league_id.clone(), stored));
            }
        }
        teams
    }

    /// `teams()`: one league's teams (aliases left out).
    pub async fn teams(&self, league_id: &str) -> Vec<Value> {
        let teams = self.teams_by_league(&[league_id.to_owned()], true).await;
        teams
            .into_iter()
            .find(|(id, _)| id == league_id)
            .map(|(_, teams)| teams)
            .unwrap_or_default()
            .into_iter()
            .map(|mut team| {
                if let Value::Object(map) = &mut team {
                    map.remove("aliases");
                }
                team
            })
            .collect()
    }

    async fn store_teams(&self, key: &str, league_id: &str, answer: &Answer) -> Vec<Value> {
        if !answer.successful() {
            tracing::warn!(
                league = league_id,
                reason = self.failure_reason(answer),
                "TheSportsDB teams fetch failed"
            );
            php_cache::put(key, &json!([]), 300).await;
            return Vec::new();
        }
        let teams = parse_teams(&answer.json());
        php_cache::put(key, &Value::Array(teams.clone()), 7 * DAY).await;
        teams
    }

    /// `state()`: stopped, finished, or by kickoff and status.
    fn state(&self, status: Option<&str>, start: Timestamp, postponed: bool) -> &'static str {
        let status = status.unwrap_or("").to_ascii_uppercase();
        if postponed || STOPPED_STATUSES.contains(&status.as_str()) {
            return "postponed";
        }
        if FINISHED_STATUSES.contains(&status.as_str()) {
            return "finished";
        }
        let now = self.now.as_second();
        // Long past kickoff with no result recorded: it's over, or never played
        if start.as_second() + LIVE_WINDOW_HOURS * 3600 < now {
            return if status.is_empty() || status == "NS" {
                "scheduled"
            } else {
                "finished"
            };
        }
        if SCHEDULED_STATUSES.contains(&status.as_str()) || start.as_second() > now {
            return "scheduled";
        }
        "live"
    }

    /// `ttl()`.
    fn ttl(&self, fixtures: &[Value], day: Timestamp) -> Timestamp {
        if fixtures
            .iter()
            .any(|fixture| fixture.get("state").and_then(Value::as_str) == Some("live"))
        {
            return self.at(300);
        }
        let now = self.now.as_second();
        if day.as_second() + 2 * DAY < now {
            return self.at(6 * 3600);
        }
        if fixtures.is_empty() || day.as_second() - DAY > now {
            self.at(3600)
        } else {
            self.at(600)
        }
    }

    /// `spendRequestBudget()`: this minute's budget spent, and whether it still fits.
    async fn spend_request_budget(&self, requests: i64, limit: i64) -> bool {
        let minute = self
            .now
            .to_zoned_datetime(self.timezone.clone())
            .strftime("%Y%m%d%H%M")
            .to_string();
        let key = Self::key(&format!("budget:{minute}"));
        php_cache::add_number(&key, 0, 120).await;
        php_cache::increment(&key, requests).await <= limit
    }

    async fn is_paused(&self) -> bool {
        php_cache::has(&Self::key("paused")).await
    }

    async fn pause_if_refused(&self, answers: &[Answer]) {
        let mut failed = 0;
        let mut refused = false;
        for answer in answers {
            if answer.status() == Some(404) {
                continue;
            }
            if !answer.successful() {
                failed += 1;
                refused = refused || matches!(answer.status(), Some(400 | 401 | 403 | 429));
            }
        }
        if refused || (failed >= PAUSE_MIN_FAILURES && failed * 2 >= answers.len()) {
            php_cache::put(&Self::key("paused"), &json!(true), PAUSE_MINUTES * 60).await;
            tracing::warn!(
                minutes = PAUSE_MINUTES,
                failed,
                of = answers.len(),
                "TheSportsDB requests paused"
            );
        }
    }

    /// `failureReason()`: the reason with the key taken out (the v1 API has it in its URLs).
    fn failure_reason(&self, answer: &Answer) -> String {
        let reason = answer.reason();
        if self.api_key.is_empty() {
            reason
        } else {
            reason.replace(&self.api_key, "***")
        }
    }
}

/// `Y-m-d` in UTC.
fn date(day: Timestamp) -> String {
    day.to_zoned_datetime(TimeZone::UTC).strftime("%Y-%m-%d").to_string()
}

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

/// `parseEvents()`: an `eventsday.php` answer's two-team games by league (their state as of
/// `now`).
pub fn parse_events(json: &Value, now: Timestamp) -> Vec<(String, Vec<Value>)> {
    let mut by_league: Vec<(String, Vec<Value>)> = Vec::new();
    let Some(events) = array(get(Some(json), "events")) else {
        return by_league;
    };
    for event in items(Some(events)) {
        if !is_array(Some(event)) {
            continue;
        }
        let league_tsdb_id = crate::support::json::to_string(event.get("idLeague").unwrap_or(&Value::Null));
        let Some(league) = BY_TSDB_ID.get(&league_tsdb_id) else {
            continue;
        };
        if let Some(fixture) = parse_event(event, league, now) {
            let league_id = league.id();
            match by_league.iter_mut().find(|(id, _)| *id == league_id) {
                Some((_, fixtures)) => fixtures.push(fixture),
                None => by_league.push((league_id, vec![fixture])),
            }
        }
    }
    by_league
}

/// `parseEvent()`, its state as of `now`.
fn parse_event(event: &Value, league: &League, now: Timestamp) -> Option<Value> {
    let field = |key: &str| text(get(Some(event), key));
    let id = field("idEvent")?;
    let start = field("strTimestamp").as_deref().and_then(parse_instant)?;
    let (home_name, away_name) = (field("strHomeTeam")?, field("strAwayTeam")?);
    let (home_id, away_id) = (field("idHomeTeam")?, field("idAwayTeam")?);
    let status = field("strStatus");
    let state = state_at(
        status.as_deref(),
        start,
        field("strPostponed").as_deref() == Some("yes"),
        now,
    );
    let (home_score, away_score) = (field("intHomeScore"), field("intAwayScore"));
    Some(json!({
        "id": id,
        "league_id": league.id(),
        "start": zulu(start),
        "state": state,
        "status_detail": status_detail(state, status.as_deref(), None),
        "name": field("strEvent"),
        "broadcasts": [],
        "venue": field("strVenue"),
        "home": {
            "score": home_score,
            "winner": is_winner(state, &json!(home_score), &json!(away_score)),
            "team": event_team(&home_id, &home_name, field("strHomeTeamBadge")),
        },
        "away": {
            "score": away_score,
            "winner": is_winner(state, &json!(away_score), &json!(home_score)),
            "team": event_team(&away_id, &away_name, field("strAwayTeamBadge")),
        },
        "league_logo": field("strLeagueBadge").or_else(|| league.logo.clone()),
    }))
}

/// `state()` at an instant.
fn state_at(status: Option<&str>, start: Timestamp, postponed: bool, now: Timestamp) -> &'static str {
    TheSportsDb {
        enabled: false,
        api_key: String::new(),
        now,
        timezone: TimeZone::UTC,
    }
    .state(status, start, postponed)
}

fn event_team(id: &str, name: &str, logo: Option<String>) -> Value {
    json!({
        "id": id,
        "display_name": name,
        "short_name": name,
        "nickname": name,
        "aliases": [],
        "abbreviation": "",
        "location": null,
        "logo": logo,
        "color": null,
        "alternate_color": null,
    })
}

/// `statusDetail()`.
fn status_detail(state: &str, status: Option<&str>, progress: Option<&str>) -> String {
    match state {
        "finished" => "Final".into(),
        "postponed" => "Postponed".into(),
        "live" => match progress {
            Some(progress) if is_minute(progress) => format!("{progress}'"),
            Some(progress) => progress.to_owned(),
            None => status.unwrap_or("").to_owned(),
        },
        _ => String::new(),
    }
}

/// `/^\d+(\+\d+)?$/`.
fn is_minute(progress: &str) -> bool {
    let progress = progress.strip_suffix('\n').unwrap_or(progress);
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    match progress.split_once('+') {
        Some((minute, added)) => digits(minute) && digits(added),
        None => digits(progress),
    }
}

/// `isWinner()`.
fn is_winner(state: &str, score: &Value, other: &Value) -> bool {
    use crate::support::json::{float, is_numeric};
    state == "finished" && is_numeric(score) && is_numeric(other) && float(score) > float(other)
}

/// `parseLiveScores()`.
pub fn parse_live_scores(json: &Value) -> Map<String, Value> {
    let mut scores = Map::new();
    for score in items(array(get(Some(json), "livescore"))) {
        let field = |key: &str| {
            if is_array(Some(score)) {
                text(get(Some(score), key))
            } else {
                None
            }
        };
        if let Some(id) = field("idEvent") {
            scores.insert(
                id,
                json!({
                    "status": field("strStatus"),
                    "progress": field("strProgress"),
                    "home": field("intHomeScore"),
                    "away": field("intAwayScore"),
                }),
            );
        }
    }
    scores
}

/// `parseTeams()`: a `search_all_teams.php` answer's teams, by name.
pub fn parse_teams(json: &Value) -> Vec<Value> {
    let mut teams: Vec<Value> = Vec::new();
    for team in items(array(get(Some(json), "teams"))) {
        if !is_array(Some(team)) {
            continue;
        }
        let field = |key: &str| text(get(Some(team), key));
        let (Some(id), Some(name)) = (field("idTeam"), field("strTeam")) else {
            continue;
        };
        let aliases = team_aliases(field("strTeamAlternate").as_deref());
        teams.push(json!({
            "id": id,
            "display_name": name,
            "short_name": name,
            "nickname": aliases.first().cloned().unwrap_or_else(|| name.clone()),
            "aliases": aliases.iter().skip(1).collect::<Vec<_>>(),
            "abbreviation": field("strTeamShort").unwrap_or_default(),
            "location": null,
            "logo": field("strBadge"),
            "color": hex(get(Some(team), "strColour1")),
            "alternate_color": hex(get(Some(team), "strColour2")),
        }));
    }
    teams.sort_by(|a, b| strcasecmp(&a["display_name"], &b["display_name"]));
    teams
}

/// `teamAliases()`: other names of four characters or more, initialisms left out.
fn team_aliases(alternates: Option<&str>) -> Vec<String> {
    alternates
        .unwrap_or("")
        .split(',')
        .map(crate::support::strings::trim)
        .filter(|alias| {
            alias.chars().count() >= 4
                && !alias
                    .chars()
                    .all(|character| character.is_uppercase() || character.is_ascii_digit() || character == '.')
        })
        .map(str::to_owned)
        .collect()
}

/// `parseFixtureDetails()`: `lookupevent`, `lookupeventstats` and `lookuptimeline`.
pub fn parse_fixture_details(
    event_json: &Value,
    stats_json: &Value,
    timeline_json: &Value,
    league: &League,
    now: Timestamp,
) -> Option<Value> {
    let event = array(path(Some(event_json), &["events", "0"]))?;
    let fixture = parse_event(event, league, now)?;
    let mut stats = Vec::new();
    for stat in items(get(Some(stats_json), "eventstats")) {
        let field = |key: &str| {
            if is_array(Some(stat)) {
                text(get(Some(stat), key))
            } else {
                None
            }
        };
        if let (Some(label), Some(home), Some(away)) = (field("strStat"), field("intHome"), field("intAway")) {
            stats.push(json!({ "label": label, "home": home, "away": away }));
        }
    }
    let events: Vec<Value> = items(get(Some(timeline_json), "timeline"))
        .into_iter()
        .filter(|entry| is_array(Some(entry)))
        .filter_map(timeline_event)
        .collect();
    let location: Vec<String> = [text(get(Some(event), "strCity")), text(get(Some(event), "strCountry"))]
        .into_iter()
        .flatten()
        .filter(|part| !crate::support::strings::falsy(part))
        .collect();
    let attendance = get(Some(event), "intSpectators")
        .filter(|value| crate::support::json::is_numeric(value))
        .map_or(0, crate::support::json::int);
    Some(json!({
        "fixture": fixture,
        "line_score": null,
        "events": events,
        "stats": stats,
        "leaders": [],
        "info": {
            "venue": fixture["venue"],
            "location": if location.is_empty() { Value::Null } else { json!(location.join(", ")) },
            "attendance": if attendance > 0 { json!(attendance) } else { Value::Null },
            "officials": [],
            "series": null,
            "home_record": null,
            "away_record": null,
        },
    }))
}

/// `timelineEvent()`.
fn timeline_event(entry: &Value) -> Option<Value> {
    let field = |key: &str| text(get(Some(entry), key));
    let kind_text = field("strTimeline").unwrap_or_default().to_ascii_lowercase();
    let detail = field("strTimelineDetail");
    let kind = if kind_text.contains("goal") {
        "score"
    } else if kind_text.contains("subst") {
        "substitution"
    } else if kind_text.contains("card") {
        if detail.as_deref().unwrap_or("").to_ascii_lowercase().contains("red") {
            "red_card"
        } else {
            "yellow_card"
        }
    } else {
        return None;
    };
    let player = field("strPlayer")?;
    let assist = field("strAssist");
    let text_value = match kind {
        "substitution" => match &assist {
            None => player.clone(),
            Some(assist) => format!("{player} / {assist}"),
        },
        _ => [
            Some(player.clone()),
            detail.clone(),
            if kind == "score" { assist.clone() } else { None },
        ]
        .into_iter()
        .flatten()
        .filter(|part| !crate::support::strings::falsy(part))
        .collect::<Vec<_>>()
        .join(" - "),
    };
    let side = match field("strHome").unwrap_or_default().to_ascii_lowercase().as_str() {
        "yes" => json!("home"),
        "no" => json!("away"),
        _ => Value::Null,
    };
    Some(json!({
        "kind": kind,
        "time": field("intTime").map(|minute| format!("{minute}'")),
        "side": side,
        "text": text_value,
        "home_score": null,
        "away_score": null,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The editor's own parsers' output for the sample answers (`testdata/`), at the same now.
    #[test]
    fn parses_as_the_editor_does() {
        let sample: Value = serde_json::from_str(include_str!("testdata/thesportsdb_sample.json")).unwrap();
        let expected: Value = serde_json::from_str(include_str!("testdata/thesportsdb_expected.json")).unwrap();
        let now = parse_instant("2026-12-01T20:00:00Z").unwrap();
        let league = catalog::tsdb_league("football/tsdb.4391").unwrap();
        let events: Map<String, Value> = parse_events(&sample["events"], now)
            .into_iter()
            .map(|(league, fixtures)| (league, Value::Array(fixtures)))
            .collect();
        assert_eq!(Value::Object(events), expected["events"]);
        assert_eq!(Value::Array(parse_teams(&sample["teams"])), expected["teams"]);
        assert_eq!(Value::Object(parse_live_scores(&sample["live"])), expected["live"]);
        let event = json!({ "events": [sample["events"]["events"][0].clone()] });
        let details = parse_fixture_details(&event, &sample["stats"], &sample["timeline"], league, now).unwrap();
        assert_eq!(details, expected["details"]);
    }

    #[test]
    fn maps_a_day_of_games() {
        let now = parse_instant("2026-12-01T20:00:00Z").unwrap();
        let json = json!({"events": [
            {"idEvent": "9", "idLeague": "4391", "strTimestamp": "2026-12-01T18:00:00", "strHomeTeam": "Home", "strAwayTeam": "Away",
             "idHomeTeam": "1", "idAwayTeam": "2", "strStatus": "FT", "intHomeScore": "3", "intAwayScore": "1"},
            {"idEvent": "10", "idLeague": "4391", "strTimestamp": "2026-12-01T18:00:00", "strHomeTeam": "Solo"},
            {"idEvent": "11", "idLeague": "nope", "strTimestamp": "2026-12-01T18:00:00"},
        ]});
        let league = catalog::tsdb_league("football/tsdb.4391").unwrap();
        let fixture = parse_event(&json["events"][0], league, now).unwrap();
        assert_eq!(fixture["state"], json!("finished"));
        assert_eq!(fixture["status_detail"], json!("Final"));
        assert_eq!(fixture["home"]["winner"], json!(true));
        assert_eq!(fixture["start"], json!("2026-12-01T18:00:00Z"));
        assert_eq!(
            team_aliases(Some("AFC, The Gunners, Gooners, B.F.C")),
            vec!["The Gunners", "Gooners"]
        );
        assert_eq!(status_detail("live", None, Some("45+2")), "45+2'");
    }
}
