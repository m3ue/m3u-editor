//! A viewer's "Add Progress" (`ManualWatchProgressService`): watch progress recorded by hand for
//! a movie or episode picked on TMDB. The pick resolves to the library's content as a relinked
//! row would (`WatchProgressLinker::findContentByTmdbId()`), so a resolved row reads as one a
//! client recorded; a title the library lacks is kept unlinked (no `stream_id`, its `tmdb_id`
//! and TMDB's details for display) until it relinks.

use laravel::cache;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use serde_json::{Map, Value, json};

use crate::media::tmdb::matching::Tmdb;
use crate::models::{Channel, Episode, PlaylistViewer, Series, ViewerWatchProgress};
use crate::support::app_time;

/// Movie (`movie`) or series (`tv`) progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaType {
    Movie,
    Tv,
}

impl MediaType {
    pub fn parse(value: &str) -> Self {
        if value == "tv" { Self::Tv } else { Self::Movie }
    }

    fn content_type(self) -> &'static str {
        match self {
            Self::Movie => "vod",
            Self::Tv => "episode",
        }
    }
}

/// The pick: a movie, or a series' season and episode.
#[derive(Clone, Copy, Debug)]
pub struct Pick {
    pub media_type: MediaType,
    pub tmdb_id: i64,
    pub season: Option<i64>,
    pub episode: Option<i64>,
}

/// The library item a pick resolved to.
enum Target {
    Movie(Box<Channel>),
    Episode(Box<Episode>),
}

impl Target {
    fn id(&self) -> i64 {
        match self {
            Self::Movie(channel) => channel.id,
            Self::Episode(episode) => episode.id,
        }
    }

    fn info(&self) -> Option<&Value> {
        match self {
            Self::Movie(channel) => channel.info.as_ref(),
            Self::Episode(episode) => episode.info.as_ref(),
        }
    }
}

struct Resolved {
    tmdb_id: i64,
    target: Option<Target>,
    runtime_minutes: Option<i64>,
    metadata: Map<String, Value>,
}

/// What `record()` did: whether the title was in the library.
pub struct Recorded {
    pub unlinked: bool,
}

/// A season's episodes as options (`episodeOptions()`): the number, and "E3 - Name".
pub async fn episode_options(tmdb: &Tmdb, series: i64, season: i64) -> Vec<(String, String)> {
    let details = season_details(tmdb, series, season).await;
    episodes(details.as_ref())
        .filter_map(|episode| {
            let number = number(episode.get("episode_number")).filter(|number| *number != 0)?;
            let name = text(episode.get("name"));
            let label = match name {
                Some(name) => format!("E{number} - {name}"),
                None => format!("E{number}"),
            };
            Some((number.to_string(), label))
        })
        .collect()
}

/// The pick's runtime (`suggestDurationSeconds()`): the library item's probed or provider
/// duration, else TMDB's.
pub async fn suggest_duration_seconds(tmdb: &Tmdb, user_id: i64, pick: Pick) -> laravel::Result<Option<i64>> {
    let Some(resolved) = resolve(tmdb, user_id, pick).await? else {
        return Ok(None);
    };
    Ok(suggested(&resolved))
}

fn suggested(resolved: &Resolved) -> Option<i64> {
    let library = resolved
        .target
        .as_ref()
        .and_then(Target::info)
        .and_then(|info| number(info.get("duration_secs")))
        .unwrap_or(0);
    if library > 0 {
        return Some(library);
    }
    resolved
        .runtime_minutes
        .filter(|minutes| *minutes != 0)
        .map(|minutes| minutes * 60)
}

/// Creates or updates the viewer's row for the pick (`record()`), or `None` when TMDB has no such
/// title or episode.
pub async fn record(
    tmdb: &Tmdb,
    viewer: &PlaylistViewer,
    user_id: i64,
    pick: Pick,
    position_seconds: i64,
    duration_seconds: Option<i64>,
    completed: bool,
) -> laravel::Result<Option<Recorded>> {
    let Some(resolved) = resolve(tmdb, user_id, pick).await? else {
        return Ok(None);
    };
    let content_type = pick.media_type.content_type();

    // firstOrNew: the linked item's row, else the unlinked one for the title
    let mut existing = ViewerWatchProgress::query()
        .filter(ViewerWatchProgress::playlist_viewer_id.eq(viewer.id))
        .filter(ViewerWatchProgress::content_type.eq(content_type));
    existing = match &resolved.target {
        Some(target) => existing.filter(ViewerWatchProgress::stream_id.eq(target.id())),
        None => existing
            .filter(ViewerWatchProgress::stream_id.is_null())
            .filter(ViewerWatchProgress::tmdb_id.eq(resolved.tmdb_id)),
    };
    let existing = existing.first().await?;

    // The duration stored (the given one, else the suggested one) bounds the position
    let duration = duration_seconds.or_else(|| suggested(&resolved));
    let position = match duration {
        Some(duration) if duration != 0 => position_seconds.min(duration),
        _ => position_seconds,
    };

    let now = app_time::instant();
    let mut values = Values::new()
        .set("tmdb_id", resolved.tmdb_id)
        .set("position_seconds", position)
        .set("duration_seconds", duration)
        .set("completed", completed)
        .set("last_watched_at", now)
        .set("updated_at", now);
    if pick.media_type == MediaType::Tv {
        let episode = match &resolved.target {
            Some(Target::Episode(episode)) => Some(episode),
            _ => None,
        };
        values = values
            .set("series_id", episode.and_then(|episode| episode.series_id))
            .set(
                "season_number",
                episode
                    .and_then(|episode| episode.season.map(i64::from))
                    .or(pick.season),
            )
            .set(
                "episode_number",
                episode
                    .and_then(|episode| episode.episode_num.map(i64::from))
                    .or(pick.episode),
            );
    }
    // Linked rows read their display details from the library
    if resolved.target.is_none() {
        for (key, value) in &resolved.metadata {
            values = values.set(key.as_str(), value.as_str().map(str::to_owned));
        }
    }
    match existing {
        Some(row) => {
            ViewerWatchProgress::query()
                .filter(ViewerWatchProgress::id.eq(row.id))
                .update_values(values)
                .await?;
        }
        None => {
            db::table("viewer_watch_progress")
                .insert(
                    values
                        .set("playlist_viewer_id", viewer.id)
                        .set("content_type", content_type)
                        .set("stream_id", resolved.target.as_ref().map(Target::id))
                        .set("watch_count", 0)
                        .set("created_at", now),
                )
                .await?;
        }
    }

    // An earlier unlinked entry for the title gives way once it resolves to the library
    if resolved.target.is_some() {
        ViewerWatchProgress::query()
            .filter(ViewerWatchProgress::playlist_viewer_id.eq(viewer.id))
            .filter(ViewerWatchProgress::content_type.eq(content_type))
            .filter(ViewerWatchProgress::stream_id.is_null())
            .filter(ViewerWatchProgress::tmdb_id.eq(resolved.tmdb_id))
            .delete()
            .await?;
    }
    Ok(Some(Recorded {
        unlinked: resolved.target.is_none(),
    }))
}

/// `resolve()`
async fn resolve(tmdb: &Tmdb, user_id: i64, pick: Pick) -> laravel::Result<Option<Resolved>> {
    if pick.media_type == MediaType::Movie {
        let Some(details) = remember(
            format!("watch-progress-tmdb:movie:{}", pick.tmdb_id),
            tmdb.movie_details(pick.tmdb_id),
        )
        .await
        else {
            return Ok(None);
        };
        // `findContentByTmdbId('vod')`
        let target = Channel::query()
            .filter(Channel::user_id.eq(user_id))
            .filter(Channel::is_vod.eq(true))
            .filter(col("tmdb_id").eq(pick.tmdb_id.to_string()))
            .first()
            .await?
            .map(|channel| Target::Movie(Box::new(channel)));
        return Ok(Some(Resolved {
            tmdb_id: pick.tmdb_id,
            target,
            runtime_minutes: number(details.get("runtime")),
            metadata: metadata(&details, text(details.get("title")), text(details.get("release_date"))),
        }));
    }

    let (Some(season), Some(number_in_season)) = (pick.season, pick.episode) else {
        return Ok(None);
    };
    let series = remember(
        format!("watch-progress-tmdb:tv:{}", pick.tmdb_id),
        tmdb.tv_details(pick.tmdb_id),
    )
    .await;
    let season_details = season_details(tmdb, pick.tmdb_id, season).await;
    let episode = episodes(season_details.as_ref())
        .find(|episode| number(episode.get("episode_number")) == Some(number_in_season))
        .cloned();
    let (Some(series), Some(episode)) = (series, episode) else {
        return Ok(None);
    };
    let Some(episode_tmdb_id) = number(episode.get("tmdb_id")).filter(|id| *id != 0) else {
        return Ok(None);
    };

    // Rows key episodes by the episode's own TMDB id, else by the series' TMDB id with the
    // season and episode, for libraries whose episodes were never enriched one by one
    let mut target = Episode::query()
        .filter(Episode::user_id.eq(user_id))
        .filter(col("tmdb_id").eq(episode_tmdb_id))
        .first()
        .await?;
    if target.is_none() {
        let series_ids: Vec<i64> = Series::query()
            .filter(col("tmdb_id").eq(pick.tmdb_id.to_string()))
            .pluck(Series::id)
            .await?;
        target = Episode::query()
            .filter(Episode::user_id.eq(user_id))
            .filter(col("season").eq(season))
            .filter(col("episode_num").eq(number_in_season))
            .filter(Episode::series_id.is_in(series_ids))
            .first()
            .await?;
    }
    let mut metadata = metadata(&series, text(series.get("name")), text(series.get("first_air_date")));
    metadata.insert("episode_title".into(), json!(text(episode.get("name"))));
    Ok(Some(Resolved {
        tmdb_id: episode_tmdb_id,
        target: target.map(|episode| Target::Episode(Box::new(episode))),
        runtime_minutes: number(episode.get("runtime")),
        metadata,
    }))
}

/// `metadata()`: what an unlinked row shows.
fn metadata(details: &Value, title: Option<String>, date: Option<String>) -> Map<String, Value> {
    let rating = details
        .get("vote_average")
        .and_then(Value::as_f64)
        .map(|rating| crate::support::numbers::float_to_string((rating * 10.0).round() / 10.0));
    let mut map = Map::new();
    map.insert("title".into(), json!(title));
    map.insert("thumbnail_url".into(), json!(text(details.get("poster_url"))));
    map.insert("backdrop_url".into(), json!(text(details.get("backdrop_url"))));
    map.insert("plot".into(), json!(text(details.get("overview"))));
    map.insert(
        "year".into(),
        json!(date.map(|date| date.chars().take(4).collect::<String>())),
    );
    map.insert("rating".into(), json!(rating));
    map
}

async fn season_details(tmdb: &Tmdb, series: i64, season: i64) -> Option<Value> {
    remember(
        format!("watch-progress-tmdb:tv:{series}:season:{season}"),
        tmdb.season_details(series, season),
    )
    .await
}

fn episodes(season: Option<&Value>) -> impl Iterator<Item = &Value> {
    season
        .and_then(|season| season.get("episodes"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// `Cache::remember()` for an hour; the details aren't cached by the TMDB client, and the form
/// asks for them as it changes.
async fn remember<F>(key: String, compute: F) -> Option<Value>
where
    F: std::future::Future<Output = Option<Value>>,
{
    if let Ok(Some(cached)) = cache::get::<Value>(&key).await
        && !cached.is_null()
    {
        return Some(cached);
    }
    let value = compute.await.filter(|value| !value.is_null())?;
    if let Err(error) = cache::put(&key, value.clone(), 1.hours()).await {
        tracing::warn!("Watch progress TMDB cache write failed: {error}");
    }
    Some(value)
}

fn number(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number.as_i64().or_else(|| number.as_f64().map(|number| number as i64)),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn text(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}
