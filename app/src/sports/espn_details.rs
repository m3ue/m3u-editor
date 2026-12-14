//! ESPN's `/summary` answer for one game, mapped to the sections every provider's game
//! details share (`EspnFixtureDetails`). Every section may come back empty.

use serde_json::{Map, Value, json};

use super::catalog::text;
use super::value::{array, get, is_array, items, path};

const MAX_SCORING_PLAYS: usize = 60;
const MAX_LEADER_CATEGORIES: usize = 6;

/// Baseball's box score groups, and the stats a score line would show from each.
const GROUPED_STATS: [(&str, &[&str]); 3] = [
    (
        "batting",
        &[
            "hits",
            "homeRuns",
            "RBIs",
            "walks",
            "strikeouts",
            "stolenBases",
            "runnersLeftOnBase",
            "avg",
        ],
    ),
    ("pitching", &["ERA", "pitchCount"]),
    ("fielding", &["errors"]),
];

/// `parse()`: `line_score`, `events`, `stats`, `leaders` and `info`.
pub fn parse(json: &Value) -> Map<String, Value> {
    let competition = array(path(Some(json), &["header", "competitions", "0"]));
    let mut sides: Vec<(&str, &Value)> = Vec::new();
    for competitor in items(get(competition, "competitors")) {
        let side = if is_array(Some(competitor)) {
            get(Some(competitor), "homeAway").and_then(Value::as_str)
        } else {
            None
        };
        if let Some(side @ ("home" | "away")) = side {
            match sides.iter_mut().find(|(existing, _)| *existing == side) {
                Some((_, existing)) => *existing = competitor,
                None => sides.push((side, competitor)),
            }
        }
    }
    let side = |name: &str| {
        sides
            .iter()
            .find(|(side, _)| *side == name)
            .map(|(_, competitor)| *competitor)
    };

    let mut details = Map::new();
    details.insert(
        "line_score".into(),
        line_score(side("home"), side("away"), path(Some(json), &["format", "regulation"])),
    );
    details.insert("events".into(), Value::Array(events(json, &sides)));
    details.insert("stats".into(), Value::Array(stats(json)));
    details.insert("leaders".into(), Value::Array(leaders(json, &sides)));
    details.insert("info".into(), info(json, side("home"), side("away")));
    details
}

/// `lineScore()`: each side's score by period, `OT`, `OT2` past regulation.
fn line_score(home: Option<&Value>, away: Option<&Value>, regulation: Option<&Value>) -> Value {
    let scores = |competitor: Option<&Value>| -> Vec<String> {
        items(get(competitor, "linescores"))
            .into_iter()
            .map(|line| {
                if is_array(Some(line)) {
                    text(get(Some(line), "displayValue"))
                        .or_else(|| text(get(Some(line), "value")))
                        .unwrap_or_else(|| "-".into())
                } else {
                    "-".into()
                }
            })
            .collect()
    };
    let (mut home, mut away) = (scores(home), scores(away));
    let count = home.len().max(away.len());
    if count == 0 {
        return Value::Null;
    }
    // Baseball's extra innings are just more innings
    let regular = match regulation {
        Some(regulation @ (Value::Array(_) | Value::Object(_)))
            if get(Some(regulation), "slug").and_then(Value::as_str) != Some("inning") =>
        {
            get(Some(regulation), "periods").map_or(0, crate::support::json::int)
        }
        _ => 0,
    };
    let periods: Vec<String> = (1..=count as i64)
        .map(|period| {
            let extra = if regular > 0 { period - regular } else { 0 };
            match extra {
                extra if extra < 1 => period.to_string(),
                1 => "OT".into(),
                extra => format!("OT{extra}"),
            }
        })
        .collect();
    home.resize(count, "-".into());
    away.resize(count, "-".into());
    json!({ "periods": periods, "home": home, "away": away })
}

/// Team ids by side.
fn team_sides<'a>(sides: &[(&'a str, &Value)]) -> Vec<(String, &'a str)> {
    sides
        .iter()
        .filter_map(|(side, competitor)| Some((text(path(Some(competitor), &["team", "id"]))?, *side)))
        .collect()
}

fn side_of<'a>(team_sides: &[(String, &'a str)], team_id: Option<String>) -> Option<&'a str> {
    let team_id = team_id.unwrap_or_default();
    team_sides
        .iter()
        .rev()
        .find(|(id, _)| *id == team_id)
        .map(|(_, side)| *side)
}

/// `events()`: key events where ESPN marks them, else the scoring plays (none when they're
/// a whole feed).
fn events(json: &Value, sides: &[(&str, &Value)]) -> Vec<Value> {
    let team_sides = team_sides(sides);
    let plays: Vec<&Value> = match array(get(Some(json), "keyEvents")) {
        Some(key_events) => items(Some(key_events)),
        None => {
            let plays: Vec<&Value> = match array(get(Some(json), "scoringPlays")) {
                Some(scoring) => items(Some(scoring)),
                None => items(get(Some(json), "plays"))
                    .into_iter()
                    .filter(|play| is_array(Some(play)) && get(Some(play), "scoringPlay") == Some(&Value::Bool(true)))
                    .collect(),
            };
            if plays.len() > MAX_SCORING_PLAYS {
                return Vec::new();
            }
            plays
        }
    };
    let mut events = Vec::new();
    for play in plays {
        if !is_array(Some(play)) {
            continue;
        }
        let Some(kind) = event_kind(play) else {
            continue;
        };
        let Some(text_value) = text(get(Some(play), "text")).or_else(|| text(get(Some(play), "shortText"))) else {
            continue;
        };
        events.push(json!({
            "kind": kind,
            "time": event_time(play),
            "side": side_of(&team_sides, text(path(Some(play), &["team", "id"]))),
            "text": text_value,
            "home_score": text(get(Some(play), "homeScore")),
            "away_score": text(get(Some(play), "awayScore")),
        }));
    }
    events
}

/// `eventKind()`.
fn event_kind(play: &Value) -> Option<&'static str> {
    // `($play['scoringPlay'] ?? true) === true`
    if play
        .get("scoringPlay")
        .is_none_or(|scoring| scoring.is_null() || *scoring == Value::Bool(true))
    {
        return Some("score");
    }
    let kind =
        crate::support::json::to_string(path(Some(play), &["type", "type"]).unwrap_or(&Value::Null)).to_lowercase();
    match () {
        _ if kind.contains("yellow") => Some("yellow_card"),
        _ if kind.contains("red") => Some("red_card"),
        _ if kind.contains("substitution") => Some("substitution"),
        _ if kind.contains("penalty") => Some("penalty"),
        _ => None,
    }
}

/// `eventTime()`: "12'", "1st 19:47", "Q2 1:08".
fn event_time(play: &Value) -> Value {
    let clock = text(path(Some(play), &["clock", "displayValue"]));
    if let Some(clock) = clock.as_deref().filter(|clock| clock.contains('\'')) {
        return json!(clock);
    }
    let mut period = text(path(Some(play), &["period", "displayValue"]));
    if period.is_none()
        && let Some(number) = text(path(Some(play), &["period", "number"]))
    {
        period = Some(format!("Q{number}"));
    }
    let half = text(path(Some(play), &["period", "type"]));
    let joined = [half, period, clock]
        .into_iter()
        .flatten()
        .filter(|part| !crate::support::strings::falsy(part))
        .collect::<Vec<_>>()
        .join(" ");
    let joined = crate::support::strings::trim(&joined);
    if crate::support::strings::falsy(joined) {
        Value::Null
    } else {
        json!(joined)
    }
}

/// `stats()`: each statistic both teams report, in ESPN's order.
fn stats(json: &Value) -> Vec<Value> {
    let mut home: Option<Vec<(String, (String, String))>> = None;
    let mut away: Option<Vec<(String, (String, String))>> = None;
    for team in items(path(Some(json), &["boxscore", "teams"])) {
        let side = if is_array(Some(team)) {
            get(Some(team), "homeAway").and_then(Value::as_str)
        } else {
            None
        };
        match side {
            Some("home") => home = Some(team_stats(&items(get(Some(team), "statistics")))),
            Some("away") => away = Some(team_stats(&items(get(Some(team), "statistics")))),
            _ => {}
        }
    }
    let away = away.unwrap_or_default();
    home.unwrap_or_default()
        .into_iter()
        .filter_map(|(key, (label, home))| {
            let (_, (_, away)) = away.iter().find(|(name, _)| *name == key)?;
            Some(json!({ "label": label, "home": home, "away": away }))
        })
        .collect()
}

/// `teamStats()`: label and value by stat name, the first of each name kept.
fn team_stats(statistics: &[&Value]) -> Vec<(String, (String, String))> {
    let mut stats: Vec<(String, (String, String))> = Vec::new();
    let mut add = |stat: &Value| {
        if let Some((name, entry)) = one_stat(stat)
            && !stats.iter().any(|(existing, _)| *existing == name)
        {
            stats.push((name, entry));
        }
    };
    for stat in statistics {
        if !is_array(Some(stat)) {
            continue;
        }
        if let Some(grouped) = array(get(Some(stat), "stats")) {
            let group = crate::support::json::to_string(get(Some(stat), "name").unwrap_or(&Value::Null));
            let wanted = GROUPED_STATS
                .iter()
                .find(|(name, _)| *name == group)
                .map_or(&[][..], |(_, wanted)| *wanted);
            for entry in items(Some(grouped)) {
                if is_array(Some(entry))
                    && get(Some(entry), "name")
                        .and_then(Value::as_str)
                        .is_some_and(|name| wanted.contains(&name))
                {
                    add(entry);
                }
            }
            continue;
        }
        add(stat);
    }
    stats
}

/// `oneStat()`.
fn one_stat(stat: &Value) -> Option<(String, (String, String))> {
    let name = text(get(Some(stat), "name"));
    let label = text(get(Some(stat), "label"))
        .or_else(|| text(get(Some(stat), "displayName")))
        .or_else(|| name.clone());
    let value = text(get(Some(stat), "displayValue"));
    let (name, mut label, value) = (name?, label?, value?);
    // Soccer's shot labels arrive as "SHOTS" and "ON GOAL"
    let has_four_capitals = label
        .as_bytes()
        .windows(4)
        .any(|window| window.iter().all(u8::is_ascii_uppercase));
    // `strtoupper()`, `strtolower()` and `ucwords()` are ASCII-only
    if label == label.to_ascii_uppercase() && has_four_capitals {
        let mut capitalize = true;
        label = label
            .to_ascii_lowercase()
            .chars()
            .map(|character| {
                let mapped = if capitalize {
                    character.to_ascii_uppercase()
                } else {
                    character
                };
                capitalize = matches!(character, ' ' | '\t' | '\r' | '\n' | '\x0B' | '\x0C');
                mapped
            })
            .collect();
    }
    Some((name, (label, value)))
}

/// `leaders()`: each team's top player per category, for the categories either has.
fn leaders(json: &Value, sides: &[(&str, &Value)]) -> Vec<Value> {
    let team_sides = team_sides(sides);
    let mut categories: Vec<(String, Map<String, Value>)> = Vec::new();
    for team in items(get(Some(json), "leaders")) {
        if !is_array(Some(team)) {
            continue;
        }
        let Some(side) = side_of(&team_sides, text(path(Some(team), &["team", "id"]))) else {
            continue;
        };
        for category in items(get(Some(team), "leaders")) {
            let name = if is_array(Some(category)) {
                text(get(Some(category), "name"))
            } else {
                None
            };
            let top = array(path(Some(category), &["leaders", "0"]));
            let athlete = text(path(top, &["athlete", "displayName"]));
            let (Some(name), Some(athlete)) = (name, athlete) else {
                continue;
            };
            let index = match categories.iter().position(|(existing, _)| *existing == name) {
                Some(index) => index,
                None => {
                    let mut entry = Map::new();
                    entry.insert(
                        "label".into(),
                        json!(text(get(Some(category), "displayName")).unwrap_or_else(|| name.clone())),
                    );
                    entry.insert("home".into(), Value::Null);
                    entry.insert("away".into(), Value::Null);
                    categories.push((name, entry));
                    categories.len() - 1
                }
            };
            categories[index].1.insert(
                side.into(),
                json!({
                    "name": athlete,
                    "value": text(get(top, "displayValue")),
                    "photo": text(path(top, &["athlete", "headshot", "href"])),
                }),
            );
        }
    }
    categories
        .into_iter()
        .take(MAX_LEADER_CATEGORIES)
        .map(|(_, category)| Value::Object(category))
        .collect()
}

/// `info()`: venue, location, attendance, officials, the season series and records.
fn info(json: &Value, home: Option<&Value>, away: Option<&Value>) -> Value {
    let game = array(get(Some(json), "gameInfo"));
    let address = array(path(game, &["venue", "address"]));
    let location: Vec<String> = [
        text(get(address, "city")),
        text(get(address, "state")).or_else(|| text(get(address, "country"))),
    ]
    .into_iter()
    .flatten()
    .filter(|part| !crate::support::strings::falsy(part))
    .collect();
    let officials: Vec<String> = items(get(game, "officials"))
        .into_iter()
        .filter(|official| is_array(Some(official)))
        .filter_map(|official| text(get(Some(official), "displayName")))
        .collect();
    let series = items(get(Some(json), "seasonseries")).into_iter().find_map(|entry| {
        if is_array(Some(entry)) {
            text(get(Some(entry), "summary"))
        } else {
            None
        }
    });
    let attendance = get(game, "attendance")
        .filter(|attendance| crate::support::json::is_numeric(attendance))
        .map_or(0, crate::support::json::int);
    json!({
        "venue": text(path(game, &["venue", "fullName"])),
        "location": if location.is_empty() { Value::Null } else { json!(location.join(", ")) },
        "attendance": if attendance > 0 { json!(attendance) } else { Value::Null },
        "officials": officials,
        "series": series,
        "home_record": record(home),
        "away_record": record(away),
    })
}

fn record(competitor: Option<&Value>) -> Option<String> {
    items(get(competitor, "record"))
        .into_iter()
        .find(|record| is_array(Some(record)) && get(Some(record), "type").and_then(Value::as_str) == Some("total"))
        .and_then(|record| text(get(Some(record), "summary")))
}
