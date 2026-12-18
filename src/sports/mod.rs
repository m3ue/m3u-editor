//! Sports data, whichever providers are on (`SportsService`): everything else reads through
//! here, by league id. Each league is served by one provider, ESPN first, TheSportsDB for
//! what ESPN doesn't carry; a league's other provider's id still resolves.

pub mod aed;
pub mod catalog;
pub mod channels;
pub mod espn;
mod espn_details;
pub mod matching;
pub mod refresh;
pub mod thesportsdb;
pub mod value;

use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value, json};

use crate::playlist::output::m3u::Environment;
use crate::support::settings::GeneralSettings;
use catalog::League;
use espn::Espn;
use thesportsdb::TheSportsDb;

/// `SportsProvider::MAX_RANGE_DAYS`.
pub const MAX_RANGE_DAYS: i64 = 14;

pub struct Sports {
    pub espn: Espn,
    pub the_sports_db: TheSportsDb,
    /// `sports_league_ids`: the leagues Sports is limited to, when it is.
    league_ids: Vec<String>,
}

enum Provider {
    Espn,
    TheSportsDb,
}

impl Sports {
    pub fn new(settings: &GeneralSettings, now: Timestamp, timezone: TimeZone) -> Self {
        Self {
            espn: Espn::new(settings, now),
            the_sports_db: TheSportsDb::new(settings, now, timezone),
            league_ids: crate::playlist::output::items(settings.value("sports_league_ids"))
                .iter()
                .map(crate::support::json::to_string)
                .collect(),
        }
    }

    /// `isEnabled()`.
    pub fn is_enabled(&self) -> bool {
        self.espn.enabled || self.the_sports_db.enabled
    }

    /// `offeredLeagues()`: ESPN's, then TheSportsDB's that ESPN (while on) doesn't serve.
    fn offered_leagues(&self) -> Vec<&'static League> {
        let mut leagues: Vec<&'static League> = Vec::new();
        if self.espn.enabled {
            leagues.extend(catalog::ESPN.iter());
        }
        if self.the_sports_db.enabled {
            leagues.extend(
                catalog::THE_SPORTS_DB
                    .iter()
                    .filter(|league| !self.espn.enabled || league.espn.is_none()),
            );
        }
        leagues
    }

    /// `leagueScopeOptions()`: the leagues Sports may be limited to, by sport name, for the
    /// providers turned on (`espn`, `the_sports_db`), plus the `selected` ones they no longer
    /// offer.
    pub fn league_scope_options(
        espn: bool,
        the_sports_db: bool,
        selected: &[String],
    ) -> Vec<(String, Vec<(String, String)>)> {
        let mut options: Vec<(String, Vec<(String, String)>)> = Vec::new();
        let mut add = |league: &League, id: String, keep_existing: bool| {
            let sport = catalog::sport_name(&league.sport);
            let position = options.iter().position(|(name, _)| *name == sport).unwrap_or_else(|| {
                options.push((sport, Vec::new()));
                options.len() - 1
            });
            let leagues = &mut options[position].1;
            match leagues.iter_mut().find(|(existing, _)| *existing == id) {
                Some(_) if keep_existing => {}
                Some(entry) => entry.1 = league.name.clone(),
                None => leagues.push((id, league.name.clone())),
            }
        };
        // `offeredLeagues()`: ESPN's, then TheSportsDB's that ESPN (while on) doesn't serve
        if espn {
            for league in catalog::ESPN.iter() {
                add(league, league.id(), false);
            }
        }
        if the_sports_db {
            for league in catalog::THE_SPORTS_DB
                .iter()
                .filter(|league| !espn || league.espn.is_none())
            {
                add(league, league.id(), false);
            }
        }
        for id in selected {
            if let Some(league) = catalog::espn_league(id).or_else(|| catalog::tsdb_league(id)) {
                add(league, id.clone(), true);
            }
        }
        options
    }

    /// `leagueScope()`: the served ids Sports is limited to, or `None` when it isn't.
    fn league_scope(&self) -> Option<Vec<String>> {
        if self.league_ids.is_empty() {
            return None;
        }
        Some(
            self.league_ids
                .iter()
                .filter_map(|id| self.served_league_id(id))
                .collect(),
        )
    }

    /// `leagues()`: as clients list them (all defaults when Sports is limited).
    pub fn leagues(&self) -> Vec<Value> {
        let leagues = self.offered_leagues();
        let Some(scope) = self.league_scope() else {
            return leagues.iter().map(|league| league.listed()).collect();
        };
        leagues
            .iter()
            .filter(|league| scope.contains(&league.id()))
            .map(|league| {
                let mut listed = league.listed();
                listed["default"] = json!(true);
                listed
            })
            .collect()
    }

    /// `clientLeagues()`: [`Self::leagues`] kept small: flags only when set, an abbreviation
    /// only when it differs from the name, no sport.
    pub fn client_leagues(&self) -> Vec<Value> {
        self.leagues()
            .into_iter()
            .map(|league| {
                let mut client = Map::new();
                client.insert("id".into(), league["id"].clone());
                client.insert("name".into(), league["name"].clone());
                if league["abbreviation"] != league["name"] {
                    client.insert("abbreviation".into(), league["abbreviation"].clone());
                }
                if league["soccer_style"] == json!(true) {
                    client.insert("soccer_style".into(), json!(true));
                }
                if league["default"] == json!(true) {
                    client.insert("default".into(), json!(true));
                }
                Value::Object(client)
            })
            .collect()
    }

    /// `sportNames()`: each sport's display name, by sport.
    pub fn sport_names(&self) -> Map<String, Value> {
        let mut names = Map::new();
        for league in self.leagues() {
            names.insert(
                crate::support::json::to_string(&league["sport"]),
                league["sport_name"].clone(),
            );
        }
        names
    }

    /// `findLeague()`: the catalog entry serving the league, ignoring the league limit.
    pub fn find_league(&self, league_id: &str) -> Option<&'static League> {
        let served = self.served_league_id(league_id)?;
        if catalog::tsdb_owns(&served) {
            catalog::tsdb_league(&served)
        } else {
            catalog::espn_league(&served)
        }
    }

    /// `servedLeagueId()`: the id the league is served under now.
    fn served_league_id(&self, league_id: &str) -> Option<String> {
        if catalog::tsdb_owns(league_id) {
            let league = catalog::tsdb_league(league_id);
            if let Some(espn) = league.and_then(|league| league.espn.clone())
                && self.espn.enabled
            {
                return Some(espn);
            }
            return (league.is_some() && self.the_sports_db.enabled).then(|| league_id.to_owned());
        }
        catalog::espn_league(league_id)?;
        if self.espn.enabled {
            return Some(league_id.to_owned());
        }
        if self.the_sports_db.enabled {
            catalog::tsdb_id_for_espn(league_id)
        } else {
            None
        }
    }

    /// `byProvider()`: the ids split by the provider serving each (unknown and out-of-scope
    /// ones dropped).
    fn by_provider(&self, league_ids: &[String]) -> Vec<(Provider, Vec<String>)> {
        let scope = self.league_scope();
        let (mut espn, mut tsdb): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
        for id in league_ids {
            let Some(served) = self.served_league_id(id) else {
                continue;
            };
            if scope.as_ref().is_some_and(|scope| !scope.contains(&served)) {
                continue;
            }
            let list = if catalog::tsdb_owns(&served) {
                &mut tsdb
            } else {
                &mut espn
            };
            if !list.contains(&served) {
                list.push(served);
            }
        }
        let mut providers = Vec::new();
        if !espn.is_empty() {
            providers.push((Provider::Espn, espn));
        }
        if !tsdb.is_empty() {
            providers.push((Provider::TheSportsDb, tsdb));
        }
        providers
    }

    /// `rawFixtures()`: soonest first, crests as the providers serve them.
    pub async fn raw_fixtures(
        &self,
        league_ids: &[String],
        from: Timestamp,
        to: Timestamp,
        live_scores: bool,
    ) -> Vec<Value> {
        let mut fixtures = Vec::new();
        for (provider, served) in self.by_provider(league_ids) {
            fixtures.extend(match provider {
                Provider::Espn => self.espn.raw_fixtures(&served, from, to, live_scores).await,
                Provider::TheSportsDb => self.the_sports_db.raw_fixtures(&served, from, to, live_scores).await,
            });
        }
        fixtures.sort_by(|a, b| espn::start_text(a).cmp(espn::start_text(b)));
        fixtures
    }

    /// `forgetFixtures()`: the cached games of `[from, to)`, so the next fetch reads them from
    /// the providers.
    pub async fn forget_fixtures(&self, league_ids: &[String], from: Timestamp, to: Timestamp) {
        for (provider, served) in self.by_provider(league_ids) {
            match provider {
                Provider::Espn => self.espn.forget_fixtures(&served, from, to).await,
                Provider::TheSportsDb => self.the_sports_db.forget_fixtures(from, to).await,
            }
        }
    }

    /// `cachedFixtures()`: from the cache alone, and whether it held them all.
    pub async fn cached_fixtures(&self, league_ids: &[String], from: Timestamp, to: Timestamp) -> (Vec<Value>, bool) {
        let mut fixtures = Vec::new();
        let mut complete = true;
        for (provider, served) in self.by_provider(league_ids) {
            let (cached, whole) = match provider {
                Provider::Espn => self.espn.cached_fixtures(&served, from, to).await,
                Provider::TheSportsDb => self.the_sports_db.cached_fixtures(&served, from, to).await,
            };
            fixtures.extend(cached);
            complete = complete && whole;
        }
        fixtures.sort_by(|a, b| espn::start_text(a).cmp(espn::start_text(b)));
        (fixtures, complete)
    }

    /// `fixtures()`: [`Self::raw_fixtures`] ready for clients (crests proxied; TheSportsDB's
    /// team aliases left out).
    pub async fn fixtures(
        &self,
        league_ids: &[String],
        from: Timestamp,
        to: Timestamp,
        environment: &Environment,
    ) -> Vec<Value> {
        let mut fixtures = Vec::new();
        for (provider, served) in self.by_provider(league_ids) {
            match provider {
                Provider::Espn => fixtures.extend(
                    self.espn
                        .raw_fixtures(&served, from, to, true)
                        .await
                        .into_iter()
                        .map(|fixture| present(fixture, environment)),
                ),
                Provider::TheSportsDb => fixtures.extend(
                    self.the_sports_db
                        .raw_fixtures(&served, from, to, true)
                        .await
                        .into_iter()
                        .map(|mut fixture| {
                            for side in ["home", "away"] {
                                if let Some(Value::Object(team)) =
                                    fixture.get_mut(side).and_then(|side| side.get_mut("team"))
                                {
                                    team.remove("aliases");
                                }
                            }
                            present(fixture, environment)
                        }),
                ),
            }
        }
        fixtures.sort_by(|a, b| espn::start_text(a).cmp(espn::start_text(b)));
        fixtures
    }

    /// `fixtureDetails()`: one game's details, crests and photos proxied.
    pub async fn fixture_details(&self, league_id: &str, fixture_id: &str, environment: &Environment) -> Option<Value> {
        let (provider, served) = self.by_provider(&[league_id.to_owned()]).into_iter().next()?;
        let details = match provider {
            Provider::Espn => self.espn.fixture_details(&served[0], fixture_id).await,
            Provider::TheSportsDb => self.the_sports_db.fixture_details(&served[0], fixture_id).await,
        }?;
        Some(present_details(details, environment))
    }

    /// `teams()`: one league's teams, crests proxied.
    pub async fn teams(&self, league_id: &str, environment: &Environment) -> Vec<Value> {
        let Some((provider, served)) = self.by_provider(&[league_id.to_owned()]).into_iter().next() else {
            return Vec::new();
        };
        let teams = match provider {
            Provider::Espn => self.espn.teams(&served[0]).await,
            Provider::TheSportsDb => self.the_sports_db.teams(&served[0]).await,
        };
        teams
            .into_iter()
            .map(|mut team| {
                if let Some(logo) = team.get("logo").and_then(Value::as_str).map(str::to_owned) {
                    team["logo"] = json!(proxied_logo(&logo, environment));
                }
                team
            })
            .collect()
    }

    /// `teamsByLeague()`: crests as the providers serve them.
    pub async fn teams_by_league(&self, league_ids: &[String], fetch_missing: bool) -> Vec<(String, Vec<Value>)> {
        let mut teams = Vec::new();
        for (provider, served) in self.by_provider(league_ids) {
            let found = match provider {
                Provider::Espn => self.espn.teams_by_league(&served, fetch_missing).await,
                Provider::TheSportsDb => self.the_sports_db.teams_by_league(&served, fetch_missing).await,
            };
            for (league_id, league_teams) in found {
                if !teams.iter().any(|(id, _): &(String, Vec<Value>)| *id == league_id) {
                    teams.push((league_id, league_teams));
                }
            }
        }
        teams
    }
}

/// `proxiedLogo()`: a crest through the logo proxy, sized as a photo.
pub fn proxied_logo(url: &str, environment: &Environment) -> String {
    environment.logo_proxy_url_for(url, Some("photo"))
}

/// `present()`: a fixture's crests through the logo proxy.
pub fn present(mut fixture: Value, environment: &Environment) -> Value {
    for side in ["home", "away"] {
        if let Some(logo) = fixture
            .get(side)
            .and_then(|side| side.get("team"))
            .and_then(|team| team.get("logo"))
            .and_then(Value::as_str)
            .map(str::to_owned)
        {
            fixture[side]["team"]["logo"] = json!(proxied_logo(&logo, environment));
        }
    }
    if let Some(logo) = fixture.get("league_logo").and_then(Value::as_str).map(str::to_owned) {
        fixture["league_logo"] = json!(proxied_logo(&logo, environment));
    }
    fixture
}

/// `presentDetails()`: [`present`] for the game, and the leaders' photos proxied.
fn present_details(mut details: Value, environment: &Environment) -> Value {
    details["fixture"] = present(details["fixture"].take(), environment);
    if let Some(Value::Array(categories)) = details.get_mut("leaders") {
        for category in categories {
            for side in ["home", "away"] {
                if let Some(photo) = category
                    .get(side)
                    .and_then(|leader| leader.get("photo"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                {
                    category[side]["photo"] = json!(proxied_logo(&photo, environment));
                }
            }
        }
    }
    details
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn league_scope_options_follow_the_providers() {
        let ids = |options: &[(String, Vec<(String, String)>)]| -> Vec<String> {
            options
                .iter()
                .flat_map(|(_, leagues)| leagues.iter().map(|(id, _)| id.clone()))
                .collect()
        };
        assert!(Sports::league_scope_options(false, false, &[]).is_empty());

        let espn = Sports::league_scope_options(true, false, &[]);
        assert_eq!(ids(&espn).len(), catalog::ESPN.len());
        assert_eq!(espn[0].1[0].0, catalog::ESPN[0].id());

        // A league ESPN carries comes from ESPN while it's on
        let both = ids(&Sports::league_scope_options(true, true, &[]));
        let shared = catalog::THE_SPORTS_DB
            .iter()
            .find(|league| league.espn.is_some())
            .expect("a shared league");
        assert!(!both.contains(&shared.id()));
        assert!(ids(&Sports::league_scope_options(false, true, &[])).contains(&shared.id()));

        // A picked league stays offered after its provider is turned off
        let kept = Sports::league_scope_options(false, false, &[catalog::ESPN[0].id()]);
        assert_eq!(ids(&kept), vec![catalog::ESPN[0].id()]);
    }
}
