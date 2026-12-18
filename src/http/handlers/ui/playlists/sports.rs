//! Sports (`App\Filament\Pages\SportsGames`): a day's games of the picked leagues for one of the
//! user's playlists, with live scores, the playlist's channels carrying each game
//! (`crate::sports::channels`) and a game's details. As in the panel, the page shows first and
//! asks for the games, then for their channels (matching reads the guide), and a viewer's
//! leagues are capped at [`MAX_LEAGUES`] so a cold fetch fits in a request.

use std::collections::{BTreeMap, HashMap};

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel::session::Session;
use laravel::time::civil::Date;
use laravel::time::tz::TimeZone;
use laravel::time::{Timestamp, ToSpan};
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::http::handlers::ui::resource::{
    Choice, Picked, TableSelectColumn, TableSelectPage, TableSelectQuery, TableSelectRow,
};
use crate::media::logos::Logos;
use crate::models::{Channel, Playlist, User};
use crate::playlist::output::m3u::Environment;
use crate::playlist::output::{self, Kind};
use crate::sports::{Sports, catalog};
use crate::support::php_date_format;
use crate::support::settings::GeneralSettings;

pub(super) fn routes(route: &mut Router) {
    route.get("/sports-games", index);
    route.post("/sports-games/leagues", pick_leagues);
    route.post("/sports-games/leagues/table", leagues_table);
    route.get("/sports-games/games", games);
    route.get("/sports-games/channels", channels);
    route.post("/sports-games/rematch", rematch);
    route.get("/sports-games/details", details);
}

/// Picking more than this could outlast a web request on a cold cache.
const MAX_LEAGUES: usize = 30;

/// The same reach as the TV's date bar.
const DAYS_BACK: i64 = 7;
const DAYS_AHEAD: i64 = 14;

/// Where the picked leagues are kept between visits (`#[Session]`).
const SESSION_KEY: &str = "sports_games.league_ids";

/// A league the page can pick.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct SportsLeague {
    id: String,
    name: String,
    abbreviation: String,
    sport_name: String,
}

#[derive(Page)]
#[page("sports-games/Index")]
pub struct SportsGames {
    /// The user's playlists, by name.
    playlists: Vec<Choice>,
    playlist_id: Option<i64>,
    /// The day shown, `Y-m-d` in the app's time zone, and the reach around today.
    day: String,
    today: String,
    min_day: String,
    max_day: String,
    /// The leagues Sports serves, and the picked ones it still serves (at most [`MAX_LEAGUES`]).
    leagues: Vec<SportsLeague>,
    league_ids: Vec<String>,
    max_leagues: usize,
    columns: Vec<TableSelectColumn>,
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct DayQuery {
    playlist: Option<i64>,
    day: Option<String>,
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct DetailsQuery {
    league: String,
    fixture: String,
}

/// `canAccess()`: Sports is on.
pub(in crate::http::handlers::ui) fn access(settings: &GeneralSettings) -> laravel::Result<()> {
    laravel::abort_unless(crate::xtream::sports::is_enabled(settings), 403)
}

/// The page's context: the settings, the app's time zone and Sports.
struct Context {
    settings: GeneralSettings,
    timezone: TimeZone,
    sports: Sports,
}

async fn context() -> laravel::Result<Context> {
    let settings = GeneralSettings::load().await?;
    access(&settings)?;
    let timezone = settings.timezone();
    let sports = Sports::new(&settings, crate::support::app_time::instant(), timezone.clone());
    Ok(Context {
        settings,
        timezone,
        sports,
    })
}

impl Context {
    fn today(&self) -> Date {
        crate::support::app_time::instant()
            .to_zoned_datetime(self.timezone.clone())
            .date()
    }

    fn within_reach(&self, day: Date) -> bool {
        let today = self.today();
        let first = today.checked_sub(DAYS_BACK.days()).unwrap_or(today);
        let last = today.checked_add(DAYS_AHEAD.days()).unwrap_or(today);
        day >= first && day <= last
    }

    /// `dayStart()`: the picked day, or today when it isn't a day within reach.
    fn day(&self, picked: Option<&str>) -> Date {
        picked
            .and_then(|day| day.get(..10))
            .and_then(|day| day.parse::<Date>().ok())
            .filter(|day| self.within_reach(*day))
            .unwrap_or_else(|| self.today())
    }

    /// The day's start and end, as instants.
    fn window(&self, day: Date) -> (Timestamp, Timestamp) {
        let start = day
            .to_zoned_datetime(self.timezone.clone())
            .map(|start| start.timestamp());
        let end = day
            .tomorrow()
            .ok()
            .and_then(|next| next.to_zoned_datetime(self.timezone.clone()).ok())
            .map(|end| end.timestamp());
        let start = start.unwrap_or_else(|_| crate::support::app_time::instant());
        (start, end.unwrap_or(start))
    }

    /// The leagues Sports serves, within any limit set in Settings.
    fn served(&self) -> Vec<Value> {
        self.sports.leagues()
    }

    /// `requestedLeagueIds()`: the picks Sports still serves, at most [`MAX_LEAGUES`].
    fn requested(&self, picks: &[String]) -> Vec<String> {
        let served: Vec<String> = self.served().iter().map(league_id).collect();
        picks
            .iter()
            .filter(|id| served.contains(id))
            .take(MAX_LEAGUES)
            .cloned()
            .collect()
    }

    /// `rememberedLeagueIds()`: an earlier visit's picks, less any Settings has left out. A first
    /// visit, or picks Settings has left out entirely, get the defaults (none when those are too
    /// many to fetch at once); having cleared them all stays that way.
    fn remembered(&self, session: &Session) -> Vec<String> {
        let picks: Option<Vec<String>> = session.get(SESSION_KEY);
        if picks.as_ref().is_some_and(Vec::is_empty) {
            return Vec::new();
        }
        let kept = self.requested(&picks.unwrap_or_default());
        if !kept.is_empty() {
            return kept;
        }
        let defaults: Vec<String> = self
            .served()
            .iter()
            .filter(|league| league.get("default").and_then(Value::as_bool).unwrap_or(false))
            .map(league_id)
            .collect();
        if defaults.len() <= MAX_LEAGUES {
            defaults
        } else {
            Vec::new()
        }
    }
}

fn league_id(league: &Value) -> String {
    league.get("id").and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn text(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
}

/// The user's playlist, if it's theirs.
async fn playlist(user: &User, id: Option<i64>) -> laravel::Result<Option<Playlist>> {
    match id {
        Some(id) => {
            Playlist::query()
                .filter(Playlist::user_id.eq(user.id) & Playlist::id.eq(id))
                .first()
                .await
        }
        None => Ok(None),
    }
}

/// The user's playlists, by name.
async fn playlists(user: &User) -> laravel::Result<Vec<Playlist>> {
    Playlist::query()
        .filter(Playlist::user_id.eq(user.id))
        .order_by(Playlist::name.asc())
        .get()
        .await
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<DayQuery>,
    session: Session,
) -> laravel::Result<laravel::inertia::Page> {
    let context = context().await?;
    let playlists = playlists(&user).await?;
    // `mount()`: the first playlist when the URL's isn't theirs
    let playlist_id = query
        .playlist
        .filter(|id| playlists.iter().any(|playlist| playlist.id == *id))
        .or_else(|| playlists.first().map(|playlist| playlist.id));
    let league_ids = context.remembered(&session);
    session.put(SESSION_KEY, &league_ids);
    let today = context.today();
    let leagues = context
        .served()
        .iter()
        .map(|league| SportsLeague {
            id: league_id(league),
            name: text(league, "name"),
            abbreviation: text(league, "abbreviation"),
            sport_name: text(league, "sport_name"),
        })
        .collect();
    Ok(SportsGames {
        playlists: playlists
            .iter()
            .map(|playlist| Choice::new(&playlist.id.to_string(), &playlist.name))
            .collect(),
        playlist_id,
        day: context.day(query.day.as_deref()).to_string(),
        today: today.to_string(),
        min_day: today.checked_sub(DAYS_BACK.days()).unwrap_or(today).to_string(),
        max_day: today.checked_add(DAYS_AHEAD.days()).unwrap_or(today).to_string(),
        leagues,
        league_ids,
        max_leagues: MAX_LEAGUES,
        columns: vec![
            TableSelectColumn::new("name", "League").sortable(),
            TableSelectColumn::new("abbreviation", "Abbreviation").sortable(),
            TableSelectColumn::new("sport_name", "Sport").sortable(),
        ],
    }
    .render())
}

#[laravel::input]
#[validate(anyone)]
pub struct LeaguePicks {
    #[serde(default)]
    league_ids: Vec<String>,
}

/// The leagues picked (or cleared), kept for the next visit.
pub async fn pick_leagues(
    Authenticated(_user): Authenticated<User>,
    session: Session,
    Valid(input): Valid<LeaguePicks>,
) -> laravel::Result<Redirect> {
    let context = context().await?;
    session.put(SESSION_KEY, context.requested(&input.league_ids));
    Ok(Redirect::back())
}

/// `SportsLeaguesTable`: the served leagues, searched by name, abbreviation and sport, by
/// what's picked, sorted and paged.
pub async fn leagues_table(
    Authenticated(_user): Authenticated<User>,
    Valid(query): Valid<TableSelectQuery>,
) -> laravel::Result<Json<TableSelectPage>> {
    let context = context().await?;
    let mut leagues = context.served();
    if let Some(search) = query.search() {
        let term = search.to_lowercase();
        leagues.retain(|league| {
            format!(
                "{} {} {}",
                text(league, "name"),
                text(league, "abbreviation"),
                text(league, "sport_name")
            )
            .to_lowercase()
            .contains(&term)
        });
    }
    match query.picked() {
        Picked::Only => leagues.retain(|league| query.picked.contains(&league_id(league))),
        Picked::Not => leagues.retain(|league| !query.picked.contains(&league_id(league))),
        Picked::All => {}
    }
    let column = query.sort_by(&["name", "abbreviation", "sport_name"]).unwrap_or("name");
    leagues.sort_by_cached_key(|league| text(league, column).to_lowercase());
    if query.descending {
        leagues.reverse();
    }
    let total = leagues.len() as u64;
    let per_page = query.per_page() as usize;
    let rows = leagues
        .iter()
        .skip((query.page.max(1) as usize - 1) * per_page)
        .take(per_page)
        .map(|league| TableSelectRow {
            value: league_id(league),
            label: text(league, "name"),
            cells: BTreeMap::from(
                ["name", "abbreviation", "sport_name"].map(|column| (column.to_owned(), text(league, column))),
            ),
        })
        .collect();
    Ok(Json(TableSelectPage { rows, total }))
}

/// `SportsGameDisplay::sideOrder()`: home first where the league's sport lists it so.
fn sides(league_id: &str) -> [&'static str; 2] {
    let league = catalog::espn_league(league_id).or_else(|| catalog::tsdb_league(league_id));
    if league.is_some_and(|league| catalog::is_home_first(&league.sport)) {
        ["home", "away"]
    } else {
        ["away", "home"]
    }
}

/// A game as the page draws it: its sides' order and its start in the app's time zone.
fn shown(mut game: Value, timezone: &TimeZone) -> Value {
    let league = text(&game, "league_id");
    game["sides"] = json!(sides(&league));
    if let Ok(start) = text(&game, "start").parse::<Timestamp>() {
        let local = start.to_zoned_datetime(timezone.clone());
        game["start_time"] = json!(php_date_format::format(&local, "g:i A"));
        game["start_long"] = json!(php_date_format::format(&local, "D, M j, Y g:i A"));
    }
    game
}

/// `games()`: the day's games of the picked leagues, soonest first.
pub async fn games(
    Authenticated(_user): Authenticated<User>,
    Query(query): Query<DayQuery>,
    session: Session,
    request: Request,
) -> laravel::Result<Json<Vec<Value>>> {
    let context = context().await?;
    let league_ids = context.remembered(&session);
    if league_ids.is_empty() {
        return Ok(Json(Vec::new()));
    }
    let (from, to) = context.window(context.day(query.day.as_deref()));
    let environment = Environment::new(crate::http::base_url::root_url(&request), context.settings.clone());
    let games = context.sports.fixtures(&league_ids, from, to, &environment).await;
    Ok(Json(
        games.into_iter().map(|game| shown(game, &context.timezone)).collect(),
    ))
}

/// A channel showing a game, as the details list it.
#[derive(Clone, Debug, Serialize)]
pub struct GameChannel {
    id: i64,
    title: String,
    group: Option<String>,
    logo: String,
    program_title: Option<String>,
}

/// `channels()`: the playlist's channels for each of the day's games, by
/// `{league id}:{game id}`, strongest first.
pub async fn channels(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<DayQuery>,
    session: Session,
    request: Request,
) -> laravel::Result<Json<HashMap<String, Vec<GameChannel>>>> {
    let context = context().await?;
    let league_ids = context.remembered(&session);
    let Some(playlist) = playlist(&user, query.playlist).await? else {
        return Ok(Json(HashMap::new()));
    };
    let Some(output) = output::find(Kind::Standard, playlist.id).await? else {
        return Ok(Json(HashMap::new()));
    };
    if league_ids.is_empty() {
        return Ok(Json(HashMap::new()));
    }
    let (from, to) = context.window(context.day(query.day.as_deref()));
    let found = crate::sports::channels::channels_for(&context.sports, &output, &league_ids, from, to).await?;
    let found: Map<String, Value> = match found {
        Value::Object(found) => found,
        _ => Map::new(),
    };
    let ids: Vec<i64> = found
        .values()
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|matched| matched.get("stream_id").and_then(Value::as_i64))
        .collect();
    let records: HashMap<i64, Channel> = Channel::query()
        .filter(Channel::user_id.eq(user.id) & Channel::id.is_in(ids))
        .get()
        .await?
        .into_iter()
        .map(|channel| (channel.id, channel))
        .collect();
    let environment = Environment::new(crate::http::base_url::root_url(&request), context.settings.clone());
    let logos = Logos {
        environment: &environment,
    };
    let mut channels = HashMap::new();
    for (key, matches) in found {
        let mut rows = Vec::new();
        for matched in matches.as_array().into_iter().flatten() {
            let Some(channel) = matched
                .get("stream_id")
                .and_then(Value::as_i64)
                .and_then(|id| records.get(&id))
            else {
                continue;
            };
            rows.push(GameChannel {
                id: channel.id,
                title: channel
                    .title_custom
                    .clone()
                    .filter(|title| !title.is_empty())
                    .or_else(|| channel.title.clone())
                    .unwrap_or_default(),
                group: channel.group.clone().filter(|group| !group.is_empty()),
                logo: logos.channel_logo_url(channel).await?,
                program_title: matched.get("program_title").and_then(Value::as_str).map(str::to_owned),
            });
        }
        channels.insert(key, rows);
    }
    Ok(Json(channels))
}

/// `rematchChannels()`: the last run forgotten, for channels or guide data that changed since.
pub async fn rematch(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<DayQuery>,
    session: Session,
) -> laravel::Result<Json<Value>> {
    let context = context().await?;
    if let Some(playlist) = playlist(&user, query.playlist).await?
        && let Some(output) = output::find(Kind::Standard, playlist.id).await?
    {
        let (from, to) = context.window(context.day(query.day.as_deref()));
        crate::sports::channels::forget(&output, &context.remembered(&session), from, to).await;
    }
    Ok(Json(json!({ "ok": true })))
}

/// `detailsViewData()`'s details: the game's, when its id can be read.
pub async fn details(
    Authenticated(_user): Authenticated<User>,
    Query(query): Query<DetailsQuery>,
    request: Request,
) -> laravel::Result<Json<Value>> {
    let context = context().await?;
    let readable = !query.fixture.is_empty()
        && query
            .fixture
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-'));
    if !readable {
        return Ok(Json(json!({ "details": null })));
    }
    let environment = Environment::new(crate::http::base_url::root_url(&request), context.settings.clone());
    let details = context
        .sports
        .fixture_details(&query.league, &query.fixture, &environment)
        .await
        .map(|mut details| {
            details["fixture"] = shown(details["fixture"].take(), &context.timezone);
            details
        });
    Ok(Json(json!({ "details": details })))
}
