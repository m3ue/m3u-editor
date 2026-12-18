//! Finding the game a title names (`SportsTeamMatcher`, `SportsTitleDates`, and the matching
//! half of `SportsAedResolver`): both teams as whole words, at separate places, of a sport the
//! title allows, on a date it states.

use std::collections::HashMap;

use laravel::time::Timestamp;
use laravel::time::civil;
use laravel::time::tz::TimeZone;
use serde_json::Value;

use super::Sports;
use super::catalog::sport_of;
use super::value::parse_instant;
use crate::support::pcre::Pattern;

/// `SportsTeamMatcher::TOO_GENERIC`.
const TOO_GENERIC: [&str; 17] = [
    "united",
    "city",
    "club",
    "real",
    "sporting",
    "athletic",
    "athletics",
    "state",
    "college",
    "university",
    "los angeles",
    "new york",
    "new england",
    "san francisco",
    "chicago",
    "toronto",
    "washington",
];

/// `SportsTeamMatcher::ALIASES`.
const ALIASES: [(&str, &[&str]); 40] = [
    ("manchester united", &["Man Utd", "Man United"]),
    ("manchester city", &["Man City"]),
    ("tottenham hotspur", &["Tottenham", "Spurs"]),
    ("wolverhampton wanderers", &["Wolves", "Wolverhampton"]),
    ("brighton hove albion", &["Brighton"]),
    ("newcastle united", &["Newcastle"]),
    ("west ham united", &["West Ham"]),
    ("nottingham forest", &["Nott'm Forest", "Forest"]),
    ("leeds united", &["Leeds"]),
    ("paris saint germain", &["PSG", "Paris SG", "Paris"]),
    ("bayern munich", &["Bayern", "Bayern Munchen", "FC Bayern"]),
    ("borussia dortmund", &["Dortmund", "BVB"]),
    ("borussia monchengladbach", &["Gladbach", "Monchengladbach"]),
    ("bayer leverkusen", &["Leverkusen"]),
    ("internazionale", &["Inter", "Inter Milan"]),
    ("ac milan", &["Milan"]),
    ("juventus", &["Juve"]),
    ("atletico madrid", &["Atletico", "Atleti"]),
    ("barcelona", &["Barca", "FC Barcelona"]),
    ("athletic club", &["Athletic Bilbao", "Bilbao"]),
    ("inter miami cf", &["Inter Miami"]),
    ("la galaxy", &["Galaxy"]),
    ("new york red bulls", &["Red Bulls", "NY Red Bulls"]),
    ("new york city fc", &["NYCFC", "NYC FC"]),
    ("los angeles fc", &["LAFC"]),
    ("los angeles lakers", &["LA Lakers"]),
    ("los angeles clippers", &["LA Clippers"]),
    ("la clippers", &["Los Angeles Clippers"]),
    ("los angeles kings", &["LA Kings"]),
    ("los angeles rams", &["LA Rams"]),
    ("los angeles chargers", &["LA Chargers"]),
    ("los angeles dodgers", &["LA Dodgers"]),
    ("los angeles angels", &["LA Angels"]),
    ("new york rangers", &["NY Rangers"]),
    ("new york islanders", &["NY Islanders"]),
    ("new york knicks", &["NY Knicks"]),
    ("new york giants", &["NY Giants"]),
    ("new york jets", &["NY Jets"]),
    ("new york yankees", &["NY Yankees"]),
    ("new york mets", &["NY Mets"]),
];

const WOMEN_MARKERS: [&str; 17] = [
    "women", "womens", "woman", "ladies", "girls", "femenil", "femenino", "femenina", "feminin", "feminine",
    "feminino", "frauen", "vrouwen", "ncaaw", "wsl", "wbb", "wcbb",
];

const YOUTH_MARKERS: [&str; 5] = ["youth", "under", "junior", "juniors", "academy"];

const TITLE_TIME_TOLERANCE_HOURS: i64 = 18;

const PLACEHOLDER_TEAMS: [&str; 2] = ["TBD", "TBA"];

/// `SPORT_WORDS`, in its order: the sports each word can mean (none for a sport no catalog
/// covers).
const SPORT_WORDS: [(&str, &[&str]); 46] = [
    ("football", &["football", "soccer", "australian-football"]),
    ("flofootball", &["football"]),
    ("nfl", &["football"]),
    ("ncaaf", &["football"]),
    ("cfb", &["football"]),
    ("basketball", &["basketball"]),
    ("hoops", &["basketball"]),
    ("flohoops", &["basketball"]),
    ("nba", &["basketball"]),
    ("wnba", &["basketball"]),
    ("ncaab", &["basketball"]),
    ("ncaam", &["basketball"]),
    ("ncaaw", &["basketball"]),
    ("hockey", &["hockey", "field-hockey"]),
    ("flohockey", &["hockey", "field-hockey"]),
    ("nhl", &["hockey"]),
    ("baseball", &["baseball"]),
    ("softball", &["baseball"]),
    ("mlb", &["baseball"]),
    ("soccer", &["soccer"]),
    ("futbol", &["soccer"]),
    ("volleyball", &["volleyball"]),
    ("flovolleyball", &["volleyball"]),
    ("lacrosse", &["lacrosse"]),
    ("rugby", &["rugby", "rugby-league"]),
    ("nrl", &["rugby", "rugby-league"]),
    ("afl", &["australian-football", "football"]),
    ("cricket", &["cricket"]),
    ("handball", &["handball"]),
    ("netball", &["netball"]),
    ("gaelic", &["gaelic"]),
    ("gaa", &["gaelic"]),
    ("tennis", &[]),
    ("golf", &[]),
    ("swimming", &[]),
    ("wrestling", &[]),
    ("wwe", &[]),
    ("gymnastics", &[]),
    ("boxing", &[]),
    ("ufc", &[]),
    ("mma", &[]),
    ("darts", &[]),
    ("snooker", &[]),
    ("cycling", &[]),
    ("nascar", &[]),
    ("motogp", &[]),
];

/// `Str::ascii()`: accents folded, and the Latin letters that don't decompose spelled out.
fn ascii(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let mut folded = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            'ß' => folded.push_str("ss"),
            'æ' => folded.push_str("ae"),
            'Æ' => folded.push_str("AE"),
            'œ' => folded.push_str("oe"),
            'Œ' => folded.push_str("OE"),
            'ø' => folded.push('o'),
            'Ø' => folded.push('O'),
            'ł' => folded.push('l'),
            'Ł' => folded.push('L'),
            'đ' | 'ð' => folded.push('d'),
            'Đ' | 'Ð' => folded.push('D'),
            'þ' => folded.push_str("th"),
            'Þ' => folded.push_str("TH"),
            'ı' => folded.push('i'),
            other => folded.extend(other.to_string().nfkd().filter(char::is_ascii)),
        }
    }
    folded
}

/// `SportsTeamMatcher::normalize()`: lowercase letters and digits, words single-spaced,
/// padded with a space each end.
pub fn normalize(text: &str) -> String {
    let folded = ascii(text).to_ascii_lowercase();
    let words: Vec<&str> = folded
        .split(|character: char| !character.is_ascii_lowercase() && !character.is_ascii_digit())
        .filter(|word| !word.is_empty())
        .collect();
    format!(" {} ", words.join(" "))
}

/// `SportsTeamMatcher::phrasesFor()`: the normalized phrases that name a team.
pub fn phrases_for(team: &Value, college: bool) -> Vec<String> {
    let field = |key: &str| team.get(key).map(crate::support::json::to_string).unwrap_or_default();
    let mut names = vec![field("display_name"), field("short_name")];
    names.push(if college { field("location") } else { field("nickname") });
    static AFFIXES: std::sync::LazyLock<Option<Pattern>> = std::sync::LazyLock::new(|| {
        Pattern::compile("/^(?:(?:AFC|FC|CF|SC|CD|AC|SV|VfB|VfL|TSG|RCD|SSC|AS)\\s+)?(.+?)(?:\\s+(?:FC|CF|SC|AFC))?$/u")
            .ok()
    });
    if let Some(core) = AFFIXES.as_ref().and_then(|pattern| pattern.first_group(&names[0])) {
        names.push(core);
    }
    let key = normalize(&names[0]);
    let key = key.trim();
    if let Some((_, aliases)) = ALIASES.iter().find(|(name, _)| *name == key) {
        names.extend(aliases.iter().map(|alias| (*alias).to_owned()));
    }
    if let Some(Value::Array(aliases)) = team.get("aliases") {
        names.extend(aliases.iter().map(crate::support::json::to_string));
    }
    let mut phrases: Vec<String> = Vec::new();
    for name in names {
        let phrase = normalize(&name).trim().to_owned();
        if phrase.chars().count() >= 3 && !TOO_GENERIC.contains(&phrase.as_str()) && !phrases.contains(&phrase) {
            phrases.push(phrase);
        }
    }
    phrases
}

/// `EspnSportsService::isCollege()`.
pub fn is_college(league_id: &str) -> bool {
    league_id.contains("college") || league_id.contains(".ncaa.")
}

/// A game as matching reads it (`prepareFixtures()`).
#[derive(Debug, Clone)]
pub struct Game {
    pub id: String,
    pub league_id: String,
    pub sport: String,
    pub name: Option<String>,
    pub venue: Option<String>,
    pub broadcasts: Vec<String>,
    pub league_logo: Option<String>,
    pub home_name: String,
    pub away_name: String,
    pub women: bool,
    pub youth: bool,
    home_phrases: Vec<String>,
    away_phrases: Vec<String>,
    home_key: String,
    away_key: String,
    pub start_ts: i64,
}

/// Prepared games: the games, an index from each home phrase's first word to them, and
/// every known multi-word team name by first word.
#[derive(Debug, Default)]
pub struct Games {
    pub games: Vec<Game>,
    index: HashMap<String, Vec<usize>>,
    names: HashMap<String, Vec<(Vec<String>, String)>>,
}

/// `prepareFixtures()`.
pub fn prepare(sports: &Sports, raw_fixtures: &[Value], teams_by_league: &[(String, Vec<Value>)]) -> Games {
    let mut prepared = Games::default();
    let add_names = |names: &mut HashMap<String, Vec<(Vec<String>, String)>>, team: &Value, key: &str| {
        let mut phrases = phrases_for(team, false);
        for phrase in phrases_for(team, true) {
            if !phrases.contains(&phrase) {
                phrases.push(phrase);
            }
        }
        for phrase in phrases {
            let words: Vec<String> = phrase.split(' ').map(str::to_owned).collect();
            if words.len() > 1 {
                names.entry(words[0].clone()).or_default().push((words, key.to_owned()));
            }
        }
    };
    for (league_id, teams) in teams_by_league {
        for team in teams {
            let key = format!("{league_id}:{}", crate::support::json::to_string(&team["id"]));
            add_names(&mut prepared.names, team, &key);
        }
    }
    for fixture in raw_fixtures {
        let (Some(home), Some(away)) = (
            fixture
                .get("home")
                .and_then(|side| side.get("team"))
                .filter(|team| !team.is_null()),
            fixture
                .get("away")
                .and_then(|side| side.get("team"))
                .filter(|team| !team.is_null()),
        ) else {
            continue;
        };
        let display = |team: &Value| crate::support::json::to_string(&team["display_name"]);
        if [display(home), display(away)]
            .iter()
            .any(|name| PLACEHOLDER_TEAMS.contains(&name.to_ascii_uppercase().as_str()))
        {
            continue;
        }
        let league_id = crate::support::json::to_string(&fixture["league_id"]);
        let college = is_college(&league_id);
        let (home_phrases, away_phrases) = (phrases_for(home, college), phrases_for(away, college));
        if home_phrases.is_empty() || away_phrases.is_empty() {
            continue;
        }
        let position = prepared.games.len();
        let home_key = format!("{league_id}:{}", crate::support::json::to_string(&home["id"]));
        let away_key = format!("{league_id}:{}", crate::support::json::to_string(&away["id"]));
        add_names(&mut prepared.names, home, &home_key);
        add_names(&mut prepared.names, away, &away_key);
        let league = sports.find_league(&league_id);
        let text = |key: &str| {
            fixture
                .get(key)
                .filter(|value| !value.is_null())
                .map(crate::support::json::to_string)
        };
        for phrase in &home_phrases {
            let first = phrase.split(' ').next().unwrap_or("").to_owned();
            prepared.index.entry(first).or_default().push(position);
        }
        prepared.games.push(Game {
            id: crate::support::json::to_string(&fixture["id"]),
            sport: sport_of(&league_id).to_owned(),
            league_id,
            name: text("name"),
            venue: text("venue"),
            broadcasts: crate::playlist::output::items(fixture.get("broadcasts"))
                .iter()
                .map(crate::support::json::to_string)
                .collect(),
            league_logo: text("league_logo"),
            home_name: display(home),
            away_name: display(away),
            women: league.is_some_and(|league| league.women),
            youth: league.is_some_and(|league| league.youth),
            home_phrases,
            away_phrases,
            home_key,
            away_key,
            start_ts: fixture
                .get("start")
                .and_then(Value::as_str)
                .and_then(parse_instant)
                .map_or(0, |start| start.as_second()),
        });
    }
    prepared
}

/// `bestFixture()`: the game the title names, the closest to `reference` on a tie.
pub fn best_game<'a>(
    games: &'a Games,
    title: &str,
    reference: Timestamp,
    reference_is_title_time: bool,
) -> Option<&'a Game> {
    if games.games.is_empty() {
        return None;
    }
    let text = normalize(title);
    let words: Vec<&str> = text.trim().split(' ').collect();
    let title_sports = sports_named_by(&text, &words);
    if title_sports.as_ref().is_some_and(Vec::is_empty) {
        return None;
    }
    let name_spans = name_spans(&words, &games.names);
    let mut candidates: Vec<usize> = Vec::new();
    let mut seen_words: Vec<&str> = Vec::new();
    for word in &words {
        if seen_words.contains(word) {
            continue;
        }
        seen_words.push(word);
        for position in games.index.get(*word).into_iter().flatten() {
            if !candidates.contains(position) {
                candidates.push(*position);
            }
        }
    }
    let count = |word: &str| words.iter().filter(|candidate| **candidate == word).count();
    let title_is_women = WOMEN_MARKERS.iter().any(|marker| count(marker) > 0) || count("w") >= 2;
    let title_is_youth = YOUTH_MARKERS.iter().any(|marker| count(marker) > 0)
        || words.iter().any(|word| {
            word.strip_prefix('u')
                .and_then(|age| age.parse::<u8>().ok().filter(|_| age.len() == 2))
                .is_some_and(|age| (15..=23).contains(&age))
        });
    let title_dates = if reference_is_title_time {
        Vec::new()
    } else {
        title_dates(title, reference)
    };

    let mut best: Option<&Game> = None;
    let mut best_rank = (i64::MAX, i64::MAX);
    for position in candidates {
        let game = &games.games[position];
        if let Some(sports) = &title_sports
            && !sports.contains(&game.sport.as_str())
        {
            continue;
        }
        if (title_is_women && !game.women) || (title_is_youth && !game.youth) {
            continue;
        }
        if !names_both(&words, &name_spans, game) {
            continue;
        }
        let gap = (game.start_ts - reference.as_second()).abs();
        if reference_is_title_time && gap > TITLE_TIME_TOLERANCE_HOURS * 3600 {
            continue;
        }
        if !reference_is_title_time && !title_dates.is_empty() && !on_any_date(game.start_ts, &title_dates) {
            continue;
        }
        let rank = (
            i64::from(game.women && !title_is_women) + i64::from(game.youth && !title_is_youth),
            gap,
        );
        if rank < best_rank {
            best = Some(game);
            best_rank = rank;
        }
    }
    best
}

/// `sportsNamedBy()`: the sports the title's words allow, `None` when it names none.
fn sports_named_by(text: &str, words: &[&str]) -> Option<Vec<&'static str>> {
    if text.contains(" field hockey ") {
        return Some(vec!["field-hockey"]);
    }
    if text.contains(" water polo ") {
        return Some(vec!["water-polo"]);
    }
    let named: Vec<&'static [&'static str]> = SPORT_WORDS
        .iter()
        .filter(|(word, _)| words.contains(word))
        .map(|(_, sports)| *sports)
        .collect();
    if named.is_empty() {
        return None;
    }
    Some(named.into_iter().flatten().copied().collect())
}

/// `nameSpans()`: where each known multi-word team name occurs (start, length, team key).
fn name_spans(words: &[&str], names: &HashMap<String, Vec<(Vec<String>, String)>>) -> Vec<(usize, usize, String)> {
    let mut spans = Vec::new();
    for (start, word) in words.iter().enumerate() {
        for (name_words, key) in names.get(*word).into_iter().flatten() {
            let end = start + name_words.len();
            if end <= words.len() && words[start..end].iter().zip(name_words).all(|(a, b)| *a == b) {
                spans.push((start, name_words.len(), key.clone()));
            }
        }
    }
    spans
}

/// `namesBoth()`: both teams named, at separate places.
fn names_both(words: &[&str], name_spans: &[(usize, usize, String)], game: &Game) -> bool {
    let home = team_spans(words, name_spans, &game.home_phrases, &game.home_key);
    if home.is_empty() {
        return false;
    }
    team_spans(words, name_spans, &game.away_phrases, &game.away_key)
        .iter()
        .any(|(away_start, away_length)| {
            home.iter().any(|(home_start, home_length)| {
                away_start + away_length <= *home_start || home_start + home_length <= *away_start
            })
        })
}

/// `teamSpans()`: each place a phrase of the team occurs, unless inside a longer name of
/// another team.
fn team_spans(
    words: &[&str],
    name_spans: &[(usize, usize, String)],
    phrases: &[String],
    team_key: &str,
) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    for phrase in phrases {
        let phrase_words: Vec<&str> = phrase.split(' ').collect();
        let length = phrase_words.len();
        for start in 0..words.len() {
            let end = start + length;
            if words[start] != phrase_words[0] || end > words.len() || words[start..end] != phrase_words[..] {
                continue;
            }
            let in_other_name = name_spans.iter().any(|(span_start, span_length, span_team)| {
                span_team != team_key
                    && *span_length > length
                    && *span_start <= start
                    && end <= span_start + span_length
            });
            if !in_other_name {
                spans.push((start, length));
            }
        }
    }
    spans
}

/// `onAnyDate()`: within a day and a half of noon on one of the dates.
fn on_any_date(start: i64, dates: &[civil::Date]) -> bool {
    dates.iter().any(|date| {
        let noon = date
            .to_datetime(civil::Time::constant(12, 0, 0, 0))
            .to_zoned_datetime(TimeZone::UTC)
            .map_or(0, |at| at.timestamp().as_second());
        (start - noon).abs() <= 36 * 3600
    })
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const MONTH_PATTERN: &str = "(jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*\\.?";

/// `SportsTitleDates::candidates()`: the dates a title states, numeric ones read both ways,
/// those without a year on the nearest occurrence.
pub fn title_dates(title: &str, now: Timestamp) -> Vec<civil::Date> {
    let now_date = now.to_zoned_datetime(TimeZone::UTC).date();
    let mut dates: Vec<Option<civil::Date>> = Vec::new();
    let all = |pattern: &str| -> Vec<Vec<String>> {
        let Ok(pattern) = Pattern::compile(pattern) else {
            return Vec::new();
        };
        pattern
            .regex()
            .captures_iter(title.as_bytes())
            .filter_map(Result::ok)
            .map(|captures| {
                (0..captures.len())
                    .map(|group| {
                        captures
                            .get(group)
                            .map(|found| String::from_utf8_lossy(found.as_bytes()).into_owned())
                            .unwrap_or_default()
                    })
                    .collect()
            })
            .collect()
    };
    let number = |text: &str| crate::support::numbers::int(text);
    let month = |text: &str| {
        MONTHS
            .iter()
            .position(|month| *month == text.to_ascii_lowercase())
            .map_or(0, |index| index as i64 + 1)
    };
    for found in all("/\\b(20\\d{2})-(\\d{1,2})-(\\d{1,2})\\b/") {
        dates.push(make(number(&found[1]), number(&found[2]), number(&found[3])));
    }
    for found in all(&format!("/\\b{MONTH_PATTERN}\\s+(\\d{{1,2}})\\b/i")) {
        dates.push(nearest(month(&found[1]), number(&found[2]), now_date));
    }
    for found in all(&format!("/\\b(\\d{{1,2}})\\s+{MONTH_PATTERN}(?=\\s|$|[^a-z])/i")) {
        dates.push(nearest(month(&found[2]), number(&found[1]), now_date));
    }
    for found in all("/(?<![\\d.\\/:-])(\\d{1,2})[.\\/](\\d{1,2})(?![\\d.\\/:])/") {
        dates.push(nearest(number(&found[1]), number(&found[2]), now_date));
        dates.push(nearest(number(&found[2]), number(&found[1]), now_date));
    }
    let mut unique: Vec<civil::Date> = Vec::new();
    for date in dates.into_iter().flatten() {
        if !unique.contains(&date) {
            unique.push(date);
        }
    }
    unique
}

fn nearest(month: i64, day: i64, now: civil::Date) -> Option<civil::Date> {
    let mut best: Option<(civil::Date, i64)> = None;
    for year in [now.year() as i64 - 1, now.year() as i64, now.year() as i64 + 1] {
        let Some(date) = make(year, month, day) else {
            continue;
        };
        let distance = (date - now).get_days().abs() as i64;
        if best.is_none_or(|(_, best)| distance < best) {
            best = Some((date, distance));
        }
    }
    best.map(|(date, _)| date)
}

fn make(year: i64, month: i64, day: i64) -> Option<civil::Date> {
    civil::Date::new(
        i16::try_from(year).ok()?,
        i8::try_from(month).ok()?,
        i8::try_from(day).ok()?,
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalizes_and_phrases_teams() {
        assert_eq!(
            normalize("Bayern München vs. Borussia-Dortmund!"),
            " bayern munchen vs borussia dortmund "
        );
        let team = json!({"display_name": "Manchester United", "short_name": "Man United", "nickname": "United"});
        assert_eq!(
            phrases_for(&team, false),
            vec!["manchester united", "man united", "man utd"]
        );
        let college = json!({"display_name": "Southern Illinois Salukis", "short_name": "S Illinois", "location": "Southern Illinois"});
        assert_eq!(
            phrases_for(&college, true),
            vec!["southern illinois salukis", "s illinois", "southern illinois"]
        );
    }

    #[test]
    fn reads_title_dates() {
        let now = parse_instant("2026-12-01T12:00:00Z").unwrap();
        let dates: Vec<String> = title_dates("Game 2026-12-03 / Dec 4 / 5 Dec / 06.12", now)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            dates,
            ["2026-12-03", "2026-12-04", "2026-12-05", "2026-06-12", "2026-12-06"]
        );
    }
}
