//! The series a playlist lists in its M3U (`include_series_in_m3u`), page by page as
//! `PlaylistGenerateController::seriesKeysetLazy()` reads them, with what each page eager
//! loads: enabled episodes, the category and its parent, and (custom playlists) tags.

use std::collections::HashMap;

use laravel::db::{self, Builder, Condition, Selection, col};
use laravel::numeric::Decimal;
use serde_json::Value;

use super::alias::tag_name;
use super::channels::SERIES_MORPH;
use super::{Kind, Playlist};

/// A page's size (`seriesKeysetLazy($query, 50)`).
const PAGE: usize = 50;

#[derive(Debug, Clone, db::FromRow)]
pub struct OutputSeries {
    pub id: i64,
    pub name: Option<String>,
    pub cover: Option<String>,
    pub sort: Option<Decimal>,
    pub category_id: Option<i64>,
    pub tmdb_id: Option<String>,
    pub tvdb_id: Option<String>,
    pub imdb_id: Option<String>,
    pub metadata: Option<Value>,
}

#[derive(Debug, Clone, db::FromRow)]
pub struct OutputEpisode {
    pub id: i64,
    pub series_id: i64,
    pub playlist_id: i64,
    pub title: Option<String>,
    pub url: Option<String>,
    pub container_extension: Option<String>,
    pub info: Option<Value>,
    pub season: Option<i32>,
    pub episode_num: Option<i32>,
    pub tmdb_id: Option<i32>,
}

/// A series with what the output reads of its relations.
#[derive(Debug, Clone)]
pub struct SeriesEntry {
    pub series: OutputSeries,
    pub episodes: Vec<OutputEpisode>,
    /// `$s->category->effective_name`: the parent's name, else the category's.
    pub category_name: Option<String>,
    /// The custom playlist's category tag (`tags->where('type', ...)->first()`).
    pub custom_category: Option<String>,
}

impl OutputSeries {
    const COLUMNS: [&str; 9] = [
        "series.id",
        "series.name",
        "series.cover",
        "series.sort",
        "series.category_id",
        "series.tmdb_id",
        "series.tvdb_id",
        "series.imdb_id",
        "series.metadata",
    ];

    /// `getMovieDbIds()`' first id: TMDB (as `(int)`), else TVDB, else IMDb, as text.
    pub fn movie_db_id(&self) -> Option<String> {
        let metadata = |key: &str| {
            self.metadata
                .as_ref()
                .and_then(|metadata| metadata.get(key))
                .filter(|value| !value.is_null())
                .cloned()
        };
        // The `integer` casts: `(int)` of the column text
        let cast = |text: &Option<String>| {
            text.as_deref()
                .map(|text| Value::from(crate::support::numbers::int(text)))
        };
        let tmdb = cast(&self.tmdb_id)
            .or_else(|| metadata("tmdb_id"))
            .or_else(|| metadata("tmdb"))
            .map(|value| Value::from(crate::support::json::int(&value)));
        let tvdb = cast(&self.tvdb_id)
            .or_else(|| metadata("tvdb_id"))
            .or_else(|| metadata("tvdb"));
        let imdb = self
            .imdb_id
            .clone()
            .map(Value::String)
            .or_else(|| metadata("imdb_id"))
            .or_else(|| metadata("imdb"));
        tmdb.or(tvdb)
            .or(imdb)
            .map(|value| crate::support::json::to_string(&value))
    }
}

/// A tag on one of a page's series.
#[derive(db::FromRow)]
struct SeriesTag {
    pivot_taggable_id: i64,
    r#type: Option<String>,
    name: Value,
}

/// The custom playlist whose category tags apply (a custom playlist, or an alias of one).
fn category_tag_type(playlist: &Playlist) -> Option<String> {
    match playlist.kind {
        Kind::Custom => Some(format!("{}-category", playlist.uuid)),
        Kind::Alias => playlist
            .alias
            .as_ref()
            .filter(|alias| alias.custom_playlist_id.is_some())
            .and_then(|alias| alias.custom_playlist_uuid.clone())
            .map(|uuid| format!("{uuid}-category")),
        _ => None,
    }
}

/// Which pass of `seriesKeysetLazy()` a page belongs to, and where the last page ended.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Cursor {
    /// Series with a sort, by (sort, id), after this one (`None` for the first page).
    Sorted(Option<(Decimal, i64)>),
    /// Then the series without one, by id.
    Unsorted(Option<i64>),
}

/// The playlist's enabled series (an alias's filtered), without columns or ordering.
pub async fn scope(playlist: &Playlist) -> laravel::Result<Builder> {
    let alias = playlist.alias.as_ref();
    let merged = match playlist.kind {
        Kind::Merged => Some(playlist.id),
        Kind::Alias => alias.and_then(|alias| alias.merged_playlist_id),
        _ => None,
    };
    let custom = match playlist.kind {
        Kind::Custom => Some(playlist.id),
        Kind::Alias if merged.is_none() => alias.and_then(|alias| alias.custom_playlist_id),
        _ => None,
    };

    let series = db::table("series");
    let owned = if let Some(id) = custom {
        series
            .join(
                "series_custom_playlist",
                col("series.id").eq(col("series_custom_playlist.series_id")),
            )
            .filter(col("series_custom_playlist.custom_playlist_id").eq(id))
    } else if let Some(id) = merged {
        series
            .join(
                "merged_playlist_playlist",
                col("merged_playlist_playlist.playlist_id").eq(col("series.playlist_id")),
            )
            .filter(col("merged_playlist_playlist.merged_playlist_id").eq(id))
            .filter(merged_series_condition())
    } else if playlist.kind == Kind::Alias {
        series
            .join("playlists", col("playlists.id").eq(col("series.playlist_id")))
            .filter(col("playlists.id").eq(alias.and_then(|alias| alias.playlist_id).unwrap_or(0)))
    } else {
        series.filter(col("series.playlist_id").eq(playlist.id) & col("series.playlist_id").is_not_null())
    };
    let alias_condition = match alias {
        Some(alias) => alias.series_condition().await?,
        None => None,
    };
    Ok(owned.filter(alias_condition).filter(col("series.enabled").eq(true)))
}

/// One page of enabled series after the cursor.
async fn page(playlist: &Playlist, cursor: &Cursor) -> laravel::Result<Vec<OutputSeries>> {
    let enabled = scope(playlist).await?.select(OutputSeries::COLUMNS);
    let paged = match cursor.clone() {
        Cursor::Sorted(after) => enabled
            .filter(col("series.sort").is_not_null())
            .when_some(after, |query, (sort, id)| {
                query.filter(
                    col("series.sort").gt(sort.clone()) | (col("series.sort").eq(sort) & col("series.id").gt(id)),
                )
            })
            .order_by(col("series.sort").asc())
            .order_by(col("series.id").asc()),
        Cursor::Unsorted(after) => enabled
            .filter(col("series.sort").is_null())
            .when_some(after, |query, id| query.filter(col("series.id").gt(id)))
            .order_by(col("series.id").asc()),
    };
    paged.limit(PAGE as u64 + 1).get().await
}

/// `MergedPlaylist::series()`'s rules (`includesSeriesFromSource('series')`,
/// `onlyUnmatchedSeries('series')`): a source's series when it includes series (or its DVR
/// series when it includes live or VOD), less `only_unmatched` series an enabled provider
/// series in the merge serves. One with an enabled episode no provider serves stays, listing
/// only those episodes ([`uncovered_episodes`]).
pub(crate) fn merged_series_condition() -> Condition {
    let merge_copies = db::table("merged_playlist_playlist as merge_copies")
        .select(["merge_copies.playlist_id"])
        .filter(col("merge_copies.merged_playlist_id").eq(col("merged_playlist_playlist.merged_playlist_id")));
    let served_elsewhere = db::table("series as copies")
        .join(
            "series as own_series",
            col("own_series.tmdb_id").eq(col("copies.tmdb_id")),
        )
        .filter(
            col("own_series.id").eq(col("series.id"))
                & col("copies.playlist_id").is_in(merge_copies)
                & col("copies.id").ne(col("series.id"))
                & db::exists(enabled_episode_matches().filter(
                    col("matched_episodes.series_id").eq(col("copies.id"))
                        & col("media_source_matches.playlist_id").ne(col("series.playlist_id")),
                )),
        );
    let included = col("merged_playlist_playlist.include_series").eq(true)
        | (col("series.import_batch_no").eq("dvr")
            & (col("merged_playlist_playlist.include_live").eq(true)
                | col("merged_playlist_playlist.include_vod").eq(true)));
    let unmatched = col("merged_playlist_playlist.only_unmatched").eq(false)
        | (!db::exists(enabled_episode_matches().filter(col("matched_episodes.series_id").eq(col("series.id"))))
            & !db::exists(served_elsewhere))
        | db::exists(db::table("episodes").filter(
            col("episodes.series_id").eq(col("series.id"))
                & col("episodes.enabled").eq(true)
                & col("episodes.is_aio_failover_clone").eq(false)
                & !covered_episode(),
        ));
    included & unmatched
}

/// The merged playlist a login or output lists, its own or its alias's.
fn merged_id(playlist: &Playlist) -> Option<i64> {
    match playlist.kind {
        Kind::Merged => Some(playlist.id),
        Kind::Alias => playlist.alias.as_ref().and_then(|alias| alias.merged_playlist_id),
        _ => None,
    }
}

/// In a merged playlist, an `only_unmatched` source's episodes less those a provider serves.
pub(crate) fn uncovered_episodes(playlist: &Playlist) -> Option<Condition> {
    let id = merged_id(playlist)?;
    Some(!db::exists(db::table("merged_playlist_playlist").filter(
        col("merged_playlist_playlist.merged_playlist_id").eq(id)
            & col("merged_playlist_playlist.playlist_id").eq(col("episodes.playlist_id"))
            & col("merged_playlist_playlist.only_unmatched").eq(true)
            & covered_episode(),
    )))
}

/// The seasons [`uncovered_episodes`] doesn't empty. One that had no episodes stays listed.
pub(crate) fn uncovered_seasons(playlist: &Playlist) -> Option<Condition> {
    let uncovered = uncovered_episodes(playlist)?;
    let episodes = || {
        db::table("episodes")
            .filter(col("episodes.season_id").eq(col("seasons.id")) & col("episodes.is_aio_failover_clone").eq(false))
    };
    Some(!db::exists(episodes()) | db::exists(episodes().filter(uncovered)))
}

/// An episode an enabled provider episode in the merge serves, by its own match or that of
/// another local copy (the same show, season and number).
fn covered_episode() -> Condition {
    let merge_copies = db::table("merged_playlist_playlist as merge_copies")
        .select(["merge_copies.playlist_id"])
        .filter(col("merge_copies.merged_playlist_id").eq(col("merged_playlist_playlist.merged_playlist_id")));
    let served_elsewhere = db::table("series as own_series")
        .join(
            "series as copy_series",
            col("copy_series.tmdb_id").eq(col("own_series.tmdb_id")),
        )
        .join("episodes as copies", col("copies.series_id").eq(col("copy_series.id")))
        .filter(
            col("own_series.id").eq(col("episodes.series_id"))
                & col("copy_series.playlist_id").is_in(merge_copies)
                & col("copies.id").ne(col("episodes.id"))
                & col("copies.season").eq(col("episodes.season"))
                & col("copies.episode_num").eq(col("episodes.episode_num"))
                & db::exists(enabled_episode_matches().filter(
                    col("media_source_matches.media_episode_id").eq(col("copies.id"))
                        & col("media_source_matches.playlist_id").ne(col("episodes.playlist_id")),
                )),
        );
    db::exists(enabled_episode_matches().filter(col("media_source_matches.media_episode_id").eq(col("episodes.id"))))
        | db::exists(served_elsewhere)
}

/// `enabledEpisodeMatches()`.
fn enabled_episode_matches() -> Builder {
    let series_sources = db::table("merged_playlist_playlist as merge_sources")
        .select(["merge_sources.playlist_id"])
        .filter(
            col("merge_sources.merged_playlist_id").eq(col("merged_playlist_playlist.merged_playlist_id"))
                & col("merge_sources.include_series").eq(true),
        );
    db::table("media_source_matches")
        .join(
            "episodes as matched_episodes",
            col("matched_episodes.id").eq(col("media_source_matches.media_episode_id")),
        )
        .join(
            "episodes as provider_episodes",
            col("provider_episodes.id").eq(col("media_source_matches.episode_id")),
        )
        .join(
            "series as provider_series",
            col("provider_series.id").eq(col("provider_episodes.series_id")),
        )
        .filter(
            col("provider_episodes.enabled").eq(true)
                & col("provider_series.enabled").eq(true)
                & col("media_source_matches.playlist_id").is_in(series_sources),
        )
}

#[derive(db::FromRow)]
struct CategoryRow {
    id: i64,
    name: Option<String>,
    parent_id: Option<i64>,
}

async fn categories_by_id(ids: Vec<i64>) -> laravel::Result<Vec<CategoryRow>> {
    db::table("categories")
        .filter(col("id").is_in(ids))
        .select(["id", "name", "parent_id"])
        .get()
        .await
}

/// Ids as Eloquent eager loads them: unique and ascending.
fn id_list(ids: impl IntoIterator<Item = i64>) -> Vec<i64> {
    let mut ids: Vec<i64> = ids.into_iter().collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// A page's relations, keyed by series.
async fn load(playlist: &Playlist, page: Vec<OutputSeries>) -> laravel::Result<Vec<SeriesEntry>> {
    if page.is_empty() {
        return Ok(Vec::new());
    }

    // category.parent
    let category_ids: Vec<i64> = page.iter().filter_map(|series| series.category_id).collect();
    let mut categories: HashMap<i64, (Option<String>, Option<i64>)> = HashMap::new();
    if !category_ids.is_empty() {
        for category in categories_by_id(category_ids).await? {
            categories.insert(category.id, (category.name, category.parent_id));
        }
        let parents: Vec<i64> = categories.values().filter_map(|(_, parent)| *parent).collect();
        if !parents.is_empty() {
            for parent in categories_by_id(parents).await? {
                categories.entry(parent.id).or_insert((parent.name, parent.parent_id));
            }
        }
    }

    // tags (custom playlists), ordered by order_column
    let tag_type = category_tag_type(playlist);
    let mut tags: HashMap<i64, String> = HashMap::new();
    if let Some(tag_type) = &tag_type {
        // Every column, as the eager load selects them (row width can change the order rows
        // come back in, which `order_column` ties keep)
        let found: Vec<SeriesTag> = db::table("tags")
            .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
            .select([
                col("tags.*").into(),
                col("taggables.taggable_id").alias("pivot_taggable_id"),
                col("taggables.tag_id").alias("pivot_tag_id"),
                col("taggables.taggable_type").alias("pivot_taggable_type"),
            ] as [Selection; 4])
            .filter(
                col("taggables.taggable_id").is_in(id_list(page.iter().map(|series| series.id)))
                    & col("taggables.taggable_type").eq(SERIES_MORPH),
            )
            .order_by(col("order_column").asc())
            .get()
            .await?;
        for SeriesTag {
            pivot_taggable_id: series_id,
            r#type: kind,
            name,
        } in found
        {
            if kind.as_deref() == Some(tag_type.as_str()) {
                tags.entry(series_id).or_insert_with(|| tag_name(&name));
            }
        }
    }

    // episodes, enabled, by episode number
    let mut episodes: HashMap<i64, Vec<OutputEpisode>> = HashMap::new();
    // Every column, as the eager load selects them (`episode_num` ties keep the order rows
    // come back in)
    let found: Vec<OutputEpisode> = db::table("episodes")
        .filter(uncovered_episodes(playlist))
        .filter(
            col("episodes.series_id").is_in(id_list(page.iter().map(|series| series.id)))
                & col("episodes.enabled").eq(true)
                & col("episodes.is_aio_failover_clone").eq(false),
        )
        .order_by(col("episode_num").asc())
        .get()
        .await?;
    for episode in found {
        episodes.entry(episode.series_id).or_default().push(episode);
    }

    Ok(page
        .into_iter()
        .map(|series| {
            // `$this->parent?->name ?? $this->name`
            let category_name = series
                .category_id
                .and_then(|id| categories.get(&id))
                .and_then(|(name, parent)| {
                    parent
                        .and_then(|parent| categories.get(&parent))
                        .and_then(|(parent_name, _)| parent_name.clone())
                        .or_else(|| name.clone())
                });
            SeriesEntry {
                episodes: episodes.remove(&series.id).unwrap_or_default(),
                custom_category: tags.get(&series.id).cloned(),
                category_name,
                series,
            }
        })
        .collect())
}

/// Every page in turn: each call gives the next page's series with their relations, until
/// none are left. The series with a sort come first, then those without one.
pub struct Pages<'a> {
    playlist: &'a Playlist,
    cursor: Option<Cursor>,
}

impl<'a> Pages<'a> {
    pub fn new(playlist: &'a Playlist) -> Self {
        Self {
            playlist,
            cursor: Some(Cursor::Sorted(None)),
        }
    }

    pub async fn next(&mut self) -> laravel::Result<Option<Vec<SeriesEntry>>> {
        loop {
            let Some(cursor) = self.cursor.take() else {
                return Ok(None);
            };
            let mut found = page(self.playlist, &cursor).await?;
            let more = found.len() > PAGE;
            found.truncate(PAGE);
            self.cursor = match (cursor, found.last()) {
                (Cursor::Sorted(_), Some(last)) if more => {
                    Some(Cursor::Sorted(Some((last.sort.clone().unwrap_or_default(), last.id))))
                }
                (Cursor::Sorted(_), _) => Some(Cursor::Unsorted(None)),
                (Cursor::Unsorted(_), Some(last)) if more => Some(Cursor::Unsorted(Some(last.id))),
                (Cursor::Unsorted(_), _) => None,
            };
            if !found.is_empty() {
                return Ok(Some(load(self.playlist, found).await?));
            }
        }
    }
}
