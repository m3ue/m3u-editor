//! Which of a playlist's live channels show each game of a day (`SportsChannelMatcher`): from
//! channel titles and the guide, read per EPG by air time. Runs are shared through the
//! editor's cache for five minutes.

use std::collections::HashMap;

use laravel::db;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value, json};

use super::Sports;
use super::matching::{Game, Games, best_game, prepare};
use crate::epg::store::Store;
use crate::models::Epg;
use crate::playlist::output::channels::{self, Vod};
use crate::playlist::output::{Kind, Playlist};
use crate::support::{php_cache, storage};

const MAX_CHANNELS_PER_GAME: usize = 30;
const AIRS_FROM_SECONDS: i64 = 600;
const AIRS_UNTIL_SECONDS: i64 = 2700;
const CACHE_SECONDS: i64 = 300;
const TIME_BUDGET_SECONDS: u64 = 20;
const MATCH_PROGRAMME_TITLE: i64 = 0;
const MATCH_CHANNEL_TITLE: i64 = 1;
const MATCH_PROGRAMME_SUBTITLE: i64 = 2;

/// A live channel as matching reads it: its titles and mapped guide channel.
#[derive(db::FromRow)]
struct LiveChannel {
    id: i64,
    title: Option<String>,
    title_custom: Option<String>,
    epg_id: Option<i64>,
    epg_channel_key: Option<String>,
}

/// The model class a playlist's cache key names.
fn class(playlist: &Playlist) -> &'static str {
    match playlist.kind {
        Kind::Standard => "App\\Models\\Playlist",
        Kind::Custom => "App\\Models\\CustomPlaylist",
        Kind::Merged => "App\\Models\\MergedPlaylist",
        Kind::Alias => "App\\Models\\PlaylistAlias",
    }
}

/// `cacheKey()`: a run's key, shared with the editor.
fn cache_key(playlist: &Playlist, league_ids: &[String], from: Timestamp, to: Timestamp) -> String {
    let mut sorted = league_ids.to_vec();
    sorted.sort();
    format!(
        "sports:channels:{}",
        crate::support::hash::sha1(&format!(
            "{}|{}|{}|{}|{}",
            class(playlist),
            playlist.id,
            sorted.join(","),
            from.as_second(),
            to.as_second()
        ))
    )
}

/// `forget()`: the run for these games, so the next one matches again.
pub async fn forget(playlist: &Playlist, league_ids: &[String], from: Timestamp, to: Timestamp) {
    php_cache::pull(&cache_key(playlist, league_ids, from, to)).await;
}

/// `channelsFor()`: by `{league_id}:{fixture_id}`, each game's channels, strongest first.
pub async fn channels_for(
    sports: &Sports,
    playlist: &Playlist,
    league_ids: &[String],
    from: Timestamp,
    to: Timestamp,
) -> laravel::Result<Value> {
    let key = cache_key(playlist, league_ids, from, to);
    let found = match php_cache::get(&key).await {
        Some(cached) => cached,
        None => {
            let found = Value::Object(matched(sports, playlist, league_ids, from, to).await?);
            php_cache::put(&key, &found, CACHE_SECONDS).await;
            found
        }
    };
    // `(object)`: an empty run is an empty object
    Ok(match found {
        Value::Array(items) if items.is_empty() => Value::Object(Map::new()),
        other => other,
    })
}

/// An EPG's channel keys, each with the playlist channels mapped to it.
type GuideChannels = Vec<(String, Vec<i64>)>;

/// A channel's strongest match for a game.
struct Found {
    stream_id: i64,
    strength: i64,
    program_title: Option<String>,
}

/// `record()`: keeps a channel's strongest match.
fn record(
    found: &mut Vec<(String, Vec<Found>)>,
    game: &Game,
    channel_id: i64,
    strength: i64,
    program_title: Option<&str>,
) {
    let key = format!("{}:{}", game.league_id, game.id);
    let index = match found.iter().position(|(existing, _)| *existing == key) {
        Some(index) => index,
        None => {
            found.push((key, Vec::new()));
            found.len() - 1
        }
    };
    let channels = &mut found[index].1;
    match channels.iter_mut().find(|channel| channel.stream_id == channel_id) {
        Some(existing) if strength < existing.strength => {
            existing.strength = strength;
            existing.program_title = program_title.map(str::to_owned).or(existing.program_title.take());
        }
        Some(_) => {}
        None => channels.push(Found {
            stream_id: channel_id,
            strength,
            program_title: program_title.map(str::to_owned),
        }),
    }
}

/// `airsAfterKickoff()`: on air in the span after kickoff that rules out pre-game shows.
fn airs_after_kickoff(start: i64, stop: Option<i64>, kickoff: i64) -> bool {
    start < kickoff + AIRS_UNTIL_SECONDS && stop.is_none_or(|stop| stop > kickoff + AIRS_FROM_SECONDS)
}

/// `match()`.
async fn matched(
    sports: &Sports,
    playlist: &Playlist,
    league_ids: &[String],
    from: Timestamp,
    to: Timestamp,
) -> laravel::Result<Map<String, Value>> {
    let games = games_between(sports, league_ids, from, to).await;
    if games.games.is_empty() {
        return Ok(Map::new());
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(TIME_BUDGET_SECONDS);
    let mut found: Vec<(String, Vec<Found>)> = Vec::new();
    let mut text_games: HashMap<String, Option<usize>> = HashMap::new();
    let mut game_for = |text: &str| -> Option<usize> {
        *text_games.entry(text.to_owned()).or_insert_with(|| {
            best_game(&games, text, from, false)
                .and_then(|game| games.games.iter().position(|candidate| std::ptr::eq(candidate, game)))
        })
    };

    let rows: Vec<LiveChannel> = channels::scope_including_sports_only(playlist, Vod::None)
        .await?
        .select([
            "channels.id",
            "channels.title",
            "channels.title_custom",
            "epg_channels.epg_id as epg_id",
            "epg_channels.channel_id as epg_channel_key",
        ])
        .get()
        .await?;
    let mut by_guide: Vec<(i64, GuideChannels)> = Vec::new();
    for row in rows {
        let id = row.id;
        let title = row.title_custom.or(row.title).unwrap_or_default();
        if let Some(index) = game_for(&title) {
            record(&mut found, &games.games[index], id, MATCH_CHANNEL_TITLE, None);
        }
        if let (Some(epg_id), Some(key)) = (row.epg_id, row.epg_channel_key) {
            let guide = match by_guide.iter().position(|(id, _)| *id == epg_id) {
                Some(index) => &mut by_guide[index].1,
                None => {
                    by_guide.push((epg_id, Vec::new()));
                    &mut by_guide.last_mut().expect("just pushed").1
                }
            };
            match guide.iter_mut().find(|(existing, _)| *existing == key) {
                Some((_, ids)) => ids.push(id),
                None => guide.push((key, vec![id])),
            }
        }
    }

    let mut kickoffs: Vec<i64> = games.games.iter().map(|game| game.start_ts).collect();
    kickoffs.sort_unstable();
    kickoffs.dedup();
    let (first, last) = (kickoffs[0], kickoffs[kickoffs.len() - 1]);
    let (from_ts, to_ts) = (first + AIRS_FROM_SECONDS, last + AIRS_UNTIL_SECONDS);
    let mut finished = true;
    if !by_guide.is_empty() {
        let epgs = Epg::query()
            .filter(Epg::id.is_in(by_guide.iter().map(|(id, _)| *id).collect::<Vec<_>>()))
            .get()
            .await?;
        'epgs: for epg in epgs {
            let (epg_id, uuid) = (epg.id, epg.uuid.to_string());
            let Some((_, guide_channels)) = by_guide.iter().find(|(id, _)| *id == epg_id) else {
                continue;
            };
            let Some(store) = Store::open(&storage::local_disk(), &uuid) else {
                continue;
            };
            let airing = match store.airing(&airing_dates(from_ts, to_ts), from_ts, to_ts) {
                Ok(airing) => airing,
                Err(error) => {
                    tracing::error!("Error reading airing programmes for EPG {uuid}: {error}");
                    continue;
                }
            };
            for programme in airing {
                let Some((_, channel_ids)) = guide_channels.iter().find(|(key, _)| *key == programme.channel_id) else {
                    continue;
                };
                if !kickoffs
                    .iter()
                    .any(|kickoff| airs_after_kickoff(programme.start_ts, programme.stop_ts, *kickoff))
                {
                    continue;
                }
                if std::time::Instant::now() > deadline {
                    finished = false;
                    break 'epgs;
                }
                let mut strength = MATCH_PROGRAMME_TITLE;
                let mut game = game_for(&programme.title);
                if game.is_none() && !programme.subtitle.is_empty() {
                    strength = MATCH_PROGRAMME_SUBTITLE;
                    game = game_for(crate::support::strings::trim(&format!(
                        "{} {}",
                        programme.title, programme.subtitle
                    )));
                }
                let Some(game) = game.map(|index| &games.games[index]) else {
                    continue;
                };
                if !airs_after_kickoff(programme.start_ts, programme.stop_ts, game.start_ts) {
                    continue;
                }
                for channel_id in channel_ids {
                    record(&mut found, game, *channel_id, strength, Some(&programme.title));
                }
            }
        }
    }
    if !finished {
        tracing::warn!(
            playlist = format!("{}:{}", class(playlist), playlist.id),
            leagues = league_ids.len(),
            "Sports channel matching stopped at its time budget"
        );
    }

    Ok(found
        .into_iter()
        .map(|(key, mut channels)| {
            channels.sort_by_key(|channel| (channel.strength, channel.stream_id));
            let channels: Vec<Value> = channels
                .into_iter()
                .take(MAX_CHANNELS_PER_GAME)
                .map(|channel| json!({ "stream_id": channel.stream_id, "program_title": channel.program_title }))
                .collect();
            (key, Value::Array(channels))
        })
        .collect())
}

/// `gamesBetween()`: every game of the leagues in the span, prepared for matching (which may
/// call the providers: only for requests a client makes for those games).
async fn games_between(sports: &Sports, league_ids: &[String], from: Timestamp, to: Timestamp) -> Games {
    let fixtures = sports.raw_fixtures(league_ids, from, to, true).await;
    let mut playing: Vec<String> = Vec::new();
    for fixture in &fixtures {
        let league_id = crate::support::json::to_string(&fixture["league_id"]);
        if !playing.contains(&league_id) {
            playing.push(league_id);
        }
    }
    let teams = sports.teams_by_league(&playing, true).await;
    prepare(sports, &fixtures, &teams)
}

/// `programmesAiring()`'s dates: from two days before the span, a day past its end (the
/// buckets are local dates).
fn airing_dates(from_ts: i64, to_ts: i64) -> Vec<String> {
    let mut dates = Vec::new();
    let mut day = from_ts - 2 * 86_400;
    while day <= to_ts + 86_400 {
        if let Ok(at) = Timestamp::from_second(day) {
            dates.push(at.to_zoned_datetime(TimeZone::UTC).strftime("%Y-%m-%d").to_string());
        }
        day += 86_400;
    }
    dates
}
