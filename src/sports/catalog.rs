//! The league catalogs (`EspnLeagueCatalog`, `TheSportsDbLeagueCatalog`), from JSON copies of
//! the editor's constants (a Pest test keeps them in step), and what every provider shares
//! when it maps leagues and fixtures (`MapsSportsData`).

use std::collections::HashMap;
use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::{Map, Value, json};

/// A catalog league.
#[derive(Debug, Clone, Deserialize)]
pub struct League {
    pub sport: String,
    pub slug: String,
    #[serde(default)]
    pub espn_id: Option<String>,
    #[serde(default)]
    pub tsdb_id: Option<String>,
    pub name: String,
    pub abbreviation: String,
    #[serde(default)]
    pub logo: Option<String>,
    #[serde(default)]
    pub women: bool,
    #[serde(default)]
    pub youth: bool,
    #[serde(default)]
    pub default: bool,
    /// Extra scoreboard query parameters (ESPN).
    #[serde(default)]
    pub query: Option<Map<String, Value>>,
    /// The same competition's ESPN league id (TheSportsDB).
    #[serde(default)]
    pub espn: Option<String>,
}

impl League {
    /// `{sport}/{slug}`.
    pub fn id(&self) -> String {
        format!("{}/{}", self.sport, self.slug)
    }

    /// `leagues()`' entry: as clients list it.
    pub fn listed(&self) -> Value {
        json!({
            "id": self.id(),
            "name": self.name,
            "abbreviation": self.abbreviation,
            "sport": self.sport,
            "sport_name": sport_name(&self.sport),
            "soccer_style": is_home_first(&self.sport),
            "default": self.default,
        })
    }
}

pub static ESPN: LazyLock<Vec<League>> =
    LazyLock::new(|| serde_json::from_str(include_str!("espn_leagues.json")).expect("the ESPN league catalog"));

pub static THE_SPORTS_DB: LazyLock<Vec<League>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("thesportsdb_leagues.json")).expect("the TheSportsDB league catalog")
});

static ESPN_BY_ID: LazyLock<HashMap<String, &'static League>> =
    LazyLock::new(|| ESPN.iter().map(|league| (league.id(), league)).collect());

static TSDB_BY_ID: LazyLock<HashMap<String, &'static League>> =
    LazyLock::new(|| THE_SPORTS_DB.iter().map(|league| (league.id(), league)).collect());

static TSDB_BY_ESPN: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    THE_SPORTS_DB
        .iter()
        .filter_map(|league| Some((league.espn.clone()?, league.id())))
        .collect()
});

/// `EspnSportsService::findLeague()`.
pub fn espn_league(id: &str) -> Option<&'static League> {
    ESPN_BY_ID.get(id).copied()
}

/// `TheSportsDbService::findLeague()`.
pub fn tsdb_league(id: &str) -> Option<&'static League> {
    TSDB_BY_ID.get(id).copied()
}

/// `TheSportsDbService::owns()`: TheSportsDB's league ids carry `tsdb.` slugs.
pub fn tsdb_owns(id: &str) -> bool {
    id.contains("/tsdb.")
}

/// `TheSportsDbService::leagueIdForEspn()`.
pub fn tsdb_id_for_espn(espn_id: &str) -> Option<String> {
    TSDB_BY_ESPN.get(espn_id).cloned()
}

/// `MapsSportsData::HOME_FIRST_SPORTS`.
const HOME_FIRST_SPORTS: [&str; 8] = [
    "soccer",
    "rugby",
    "rugby-league",
    "australian-football",
    "cricket",
    "handball",
    "netball",
    "gaelic",
];

/// `MapsSportsData::isHomeFirst()`: whether a sport's fixtures read home side first.
pub fn is_home_first(sport: &str) -> bool {
    HOME_FIRST_SPORTS.contains(&sport)
}

/// `MapsSportsData::sportName()`.
pub fn sport_name(sport: &str) -> String {
    let known = match sport {
        "football" => "Football",
        "basketball" => "Basketball",
        "baseball" => "Baseball",
        "hockey" => "Hockey",
        "soccer" => "Soccer",
        "rugby" => "Rugby",
        "rugby-league" => "Rugby League",
        "australian-football" => "Australian Football",
        "lacrosse" => "Lacrosse",
        "volleyball" => "Volleyball",
        "field-hockey" => "Field Hockey",
        "water-polo" => "Water Polo",
        "cricket" => "Cricket",
        "handball" => "Handball",
        "netball" => "Netball",
        "gaelic" => "Gaelic Games",
        // `ucwords(str_replace('-', ' ', $sport))`
        other => {
            return other
                .replace('-', " ")
                .split(' ')
                .map(|word| {
                    let mut characters = word.chars();
                    characters.next().map_or_else(String::new, |first| {
                        first.to_ascii_uppercase().to_string() + characters.as_str()
                    })
                })
                .collect::<Vec<_>>()
                .join(" ");
        }
    };
    known.to_owned()
}

/// `MapsSportsData::sportOf()`.
pub fn sport_of(league_id: &str) -> &str {
    league_id.split('/').next().unwrap_or(league_id)
}

/// `MapsSportsData::string()`: a scalar's trimmed text, or `None` when blank.
pub fn text(raw: Option<&Value>) -> Option<String> {
    let text = match raw? {
        Value::String(text) => text.clone(),
        Value::Number(number) => crate::support::json::to_string(&Value::Number(number.clone())),
        Value::Bool(flag) => {
            if *flag {
                "1".into()
            } else {
                String::new()
            }
        }
        _ => return None,
    };
    let text = crate::support::strings::trim(&text);
    (!text.is_empty()).then(|| text.to_owned())
}

/// `MapsSportsData::hex()`: a six-digit color, lowercase.
pub fn hex(raw: Option<&Value>) -> Option<String> {
    let text = text(raw).unwrap_or_default();
    let hex = text.trim_start_matches('#');
    (hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())).then(|| hex.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexes_the_catalogs() {
        assert_eq!(
            espn_league("football/nfl").map(|league| league.name.as_str()),
            Some("NFL")
        );
        assert!(tsdb_owns("football/tsdb.4391"));
        assert_eq!(tsdb_id_for_espn("football/nfl").as_deref(), Some("football/tsdb.4391"));
        assert_eq!(sport_name("ice-sledge"), "Ice Sledge");
        assert_eq!(hex(Some(&json!("#A1B2C3"))).as_deref(), Some("a1b2c3"));
    }
}
