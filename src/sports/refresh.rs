//! `SportsAedRefresher`: an AED profile's games fetched into the cache in steps, so a wide
//! league set never holds a worker for long. EPG builds read games from the cache alone
//! ([`super::aed`]); this is what fills it.

use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

use super::Sports;
use super::aed::WINDOW_PAST_HOURS;
use crate::epg::aed::AedProfile;
use crate::playlist::output::epg::clear_cache_for_aed_profile;
use crate::support::settings::GeneralSettings;
use crate::support::{hash, json as php, php_cache};

/// `GAME_BATCH_LEAGUES`: about the most a worker can fetch before other queued work should
/// get a turn.
const GAME_BATCH_LEAGUES: usize = 30;

pub struct Refresher {
    sports: Sports,
    now: Timestamp,
}

/// `app:refresh-sports-aed-epg`, every 15 minutes from the scheduler: while Sports is on, each
/// sports-matching AED profile's refresh queued (unless one already is). Returns how many
/// profiles it saw.
pub async fn queue_aed_refreshes() -> laravel::Result<usize> {
    let settings = GeneralSettings::load().await?;
    if !Refresher::new(&settings, laravel::now().timestamp()).is_enabled() {
        return Ok(0);
    }
    let profile_ids: Vec<i64> = laravel::db::table("aed_profiles")
        .filter(laravel::db::col("sports_matching").eq(true))
        .order_by(laravel::db::col("id").asc())
        .pluck("id")
        .await?;
    for profile_id in &profile_ids {
        crate::jobs::RefreshSportsAedProfile::queue(*profile_id).await?;
    }
    Ok(profile_ids.len())
}

impl Refresher {
    pub fn new(settings: &GeneralSettings, now: Timestamp) -> Self {
        let mut sports = Sports::new(settings, now, TimeZone::UTC);
        sports.espn.set_background_fetch_wait();
        Self { sports, now }
    }

    pub fn is_enabled(&self) -> bool {
        self.sports.is_enabled()
    }

    /// `window()`: the profile's leagues (every offered one when it names none) and the span
    /// games are read for.
    fn window(&self, profile: &AedProfile) -> (Vec<String>, Timestamp, Timestamp) {
        let days = i64::from(profile.dummy_epg_days.unwrap_or(5)).clamp(1, super::MAX_RANGE_DAYS - 1);
        let mut league_ids: Vec<String> = crate::playlist::output::items(profile.sports_league_ids.as_ref())
            .iter()
            .map(php::to_string)
            .collect();
        if league_ids.is_empty() {
            league_ids = self
                .sports
                .leagues()
                .iter()
                .map(|league| php::to_string(&league["id"]))
                .collect();
        }
        let now = self.now.as_second();
        let at = |seconds: i64| Timestamp::from_second(seconds).unwrap_or(self.now);
        (league_ids, at(now - WINDOW_PAST_HOURS * 3600), at(now + days * 86_400))
    }

    /// `gameBatches()`: the profile's leagues as separately fetchable batches. Soccer stays
    /// together: a wide set of it is read from one all-leagues scoreboard.
    pub fn game_batches(&self, profile: &AedProfile) -> Vec<Vec<String>> {
        let (league_ids, ..) = self.window(profile);
        let (soccer, others): (Vec<String>, Vec<String>) =
            league_ids.into_iter().partition(|id| id.starts_with("soccer/"));
        let mut batches = Vec::new();
        if !soccer.is_empty() {
            batches.push(soccer);
        }
        batches.extend(others.chunks(GAME_BATCH_LEAGUES).map(<[String]>::to_vec));
        batches
    }

    /// `forgetGames()`: the window's cached games dropped, once before the batches, because a
    /// provider can cache a whole day across leagues.
    pub async fn forget_games(&self, profile: &AedProfile) {
        let (league_ids, from, to) = self.window(profile);
        self.sports.forget_fixtures(&league_ids, from, to).await;
    }

    /// `fetchGames()`: one batch of [`Self::game_batches`] into the cache.
    pub async fn fetch_games(&self, profile: &AedProfile, league_ids: &[String]) {
        let (_, from, to) = self.window(profile);
        self.sports.raw_fixtures(league_ids, from, to, false).await;
    }

    /// `finishRefresh()`: the cached games compared with the last run's, the profile's EPG
    /// files cleared when they changed (or `force`), and how many games it has.
    pub async fn finish_refresh(&self, profile: &AedProfile, force: bool) -> laravel::Result<usize> {
        let (league_ids, from, to) = self.window(profile);
        let (fixtures, _) = self.sports.cached_fixtures(&league_ids, from, to).await;

        let team = |fixture: &Value, side: &str| fixture[side]["team"].get("id").cloned().unwrap_or(Value::Null);
        let summary: Vec<Value> = fixtures
            .iter()
            .map(|fixture| {
                json!([
                    fixture["league_id"],
                    fixture["id"],
                    fixture["start"],
                    team(fixture, "home"),
                    team(fixture, "away"),
                ])
            })
            .collect();
        let fingerprint = hash::md5(&php::json_encode(&summary));

        let key = format!("sports:aed:fingerprint:{}", profile.id);
        let unchanged = php_cache::get(&key)
            .await
            .is_some_and(|cached| cached == json!(fingerprint));
        if force || !unchanged {
            clear_cache_for_aed_profile(profile.id).await?;
            php_cache::put(&key, &json!(fingerprint), 86_400).await;
        }
        Ok(fixtures.len())
    }

    /// `fetchMissingTeams()`: the team lists the profile's games still lack fetched, and how
    /// many are still missing (a rate-limited provider can't fetch them all at once).
    pub async fn fetch_missing_teams(&self, profile: &AedProfile) -> usize {
        let (league_ids, from, to) = self.window(profile);
        let (fixtures, _) = self.sports.cached_fixtures(&league_ids, from, to).await;
        let mut playing: Vec<String> = Vec::new();
        for fixture in &fixtures {
            let league_id = php::to_string(&fixture["league_id"]);
            if !playing.contains(&league_id) {
                playing.push(league_id);
            }
        }
        let found = self.sports.teams_by_league(&playing, true).await.len();
        playing.len().saturating_sub(found)
    }
}
