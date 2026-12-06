//! The series a playlist lists in its M3U (`include_series_in_m3u`), page by page as
//! `PlaylistGenerateController::seriesKeysetLazy()` reads them, with what each page eager
//! loads: enabled episodes, the category and its parent, and (custom playlists) tags.
//!
//! Raw SQL, as for the channels: the keyset pages compare a `numeric` sort to the previous
//! page's last value, and the merged-playlist rules are correlated subqueries.

use std::collections::HashMap;

use futures_util::TryStreamExt;
use laravel::db::sqlx::{Row, postgres::PgRow};
use laravel::db::{self, Builder, Condition, col};
use serde_json::Value;

use super::alias::tag_name;
use super::channels::{SERIES_MORPH, Sql, rows};
use super::{Kind, Playlist};

/// A page's size (`seriesKeysetLazy($query, 50)`).
const PAGE: usize = 50;

#[derive(Debug, Clone)]
pub struct OutputSeries {
    pub id: i64,
    pub name: Option<String>,
    pub cover: Option<String>,
    pub sort: Option<String>,
    pub category_id: Option<i64>,
    pub tmdb_id: Option<String>,
    pub tvdb_id: Option<String>,
    pub imdb_id: Option<String>,
    pub metadata: Option<Value>,
}

#[derive(Debug, Clone)]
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
    fn from_row(row: &PgRow) -> Result<Self, laravel::db::sqlx::Error> {
        Ok(Self {
            id: row.try_get("id")?,
            name: row.try_get("name")?,
            cover: row.try_get("cover")?,
            sort: row.try_get("sort_text")?,
            category_id: row.try_get("category_id")?,
            tmdb_id: row.try_get("tmdb_id")?,
            tvdb_id: row.try_get("tvdb_id")?,
            imdb_id: row.try_get("imdb_id")?,
            metadata: row.try_get("metadata")?,
        })
    }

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

impl OutputEpisode {
    fn from_row(row: &PgRow) -> Result<Self, laravel::db::sqlx::Error> {
        Ok(Self {
            id: row.try_get("id")?,
            series_id: row.try_get("series_id")?,
            playlist_id: row.try_get("playlist_id")?,
            title: row.try_get("title")?,
            url: row.try_get("url")?,
            container_extension: row.try_get("container_extension")?,
            info: row.try_get("info")?,
            season: row.try_get("season")?,
            episode_num: row.try_get("episode_num")?,
            tmdb_id: row.try_get("tmdb_id")?,
        })
    }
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
    Sorted(Option<(String, i64)>),
    /// Then the series without one, by id.
    Unsorted(Option<i64>),
}

/// One page of enabled series after the cursor.
async fn page(playlist: &Playlist, cursor: &Cursor) -> laravel::Result<Vec<OutputSeries>> {
    let mut sql = Sql::default();
    let alias = playlist.alias.as_ref();
    let merged = match playlist.kind {
        Kind::Merged => Some(playlist.id),
        Kind::Alias => alias.and_then(|alias| alias.merged_playlist_id),
        _ => None,
    };
    let custom = match playlist.kind {
        Kind::Custom => Some((playlist.id, true)),
        Kind::Alias if merged.is_none() => alias.and_then(|alias| alias.custom_playlist_id).map(|id| (id, false)),
        _ => None,
    };

    // The sort as text, for the next page's cursor (PHP reads `numeric` as a string)
    sql.push("select \"series\".*, \"series\".\"sort\"::text as sort_text");
    if let Some((_, with_sort)) = custom {
        sql.push(", \"series_custom_playlist\".\"custom_playlist_id\" as \"pivot_custom_playlist_id\", \"series_custom_playlist\".\"series_id\" as \"pivot_series_id\"");
        if with_sort {
            sql.push(", \"series_custom_playlist\".\"sort\" as \"pivot_sort\"");
        }
    } else if merged.is_some() {
        sql.push(", \"merged_playlist_playlist\".\"merged_playlist_id\" as \"laravel_through_key\"");
    } else if playlist.kind == Kind::Alias {
        sql.push(", \"playlists\".\"id\" as \"laravel_through_key\"");
    }
    sql.push(" from \"series\"");

    if let Some((id, _)) = custom {
        sql.push(" inner join \"series_custom_playlist\" on \"series\".\"id\" = \"series_custom_playlist\".\"series_id\" where \"series_custom_playlist\".\"custom_playlist_id\" = ")
            .int(id);
    } else if let Some(id) = merged {
        sql.push(" inner join \"merged_playlist_playlist\" on \"merged_playlist_playlist\".\"playlist_id\" = \"series\".\"playlist_id\" where \"merged_playlist_playlist\".\"merged_playlist_id\" = ")
            .int(id);
        merged_series_rules(&mut sql)?;
    } else if playlist.kind == Kind::Alias {
        sql.push(" inner join \"playlists\" on \"playlists\".\"id\" = \"series\".\"playlist_id\" where \"playlists\".\"id\" = ")
            .int(alias.and_then(|alias| alias.playlist_id).unwrap_or(0));
    } else {
        sql.push(" where \"series\".\"playlist_id\" = ")
            .int(playlist.id)
            .push(" and \"series\".\"playlist_id\" is not null");
    }
    if let Some(alias) = alias {
        alias.series_filters(&mut sql).await?;
    }
    sql.push(" and \"series\".\"enabled\" = ").bool(true);
    match cursor {
        Cursor::Sorted(after) => {
            sql.push(" and \"series\".\"sort\" is not null");
            if let Some((sort, id)) = after {
                sql.push(" and (\"series\".\"sort\" > ")
                    .text(sort.clone())
                    .push("::numeric or (\"series\".\"sort\" = ")
                    .text(sort.clone())
                    .push("::numeric and (\"series\".\"id\" > ")
                    .int(*id)
                    .push(")))");
            }
            sql.push(" order by \"series\".\"sort\" asc, \"series\".\"id\" asc");
        }
        Cursor::Unsorted(after) => {
            sql.push(" and \"series\".\"sort\" is null");
            if let Some(id) = after {
                sql.push(" and (\"series\".\"id\" > ").int(*id).push(")");
            }
            sql.push(" order by \"series\".\"id\" asc");
        }
    }
    sql.push(&format!(" limit {}", PAGE + 1));

    let mut found: Vec<OutputSeries> = rows(sql, OutputSeries::from_row).await?.try_collect().await?;
    found.truncate(PAGE + 1);
    Ok(found)
}

/// `MergedPlaylist::series()`' rules (`includesSeriesFromSource('series')`,
/// `onlyUnmatchedSeries('series')`).
pub(crate) fn merged_series_rules(sql: &mut Sql) -> laravel::Result<()> {
    sql.push(" and ").condition(merged_series_condition())?;
    Ok(())
}

/// `MergedPlaylist::series()`'s rules: a source's series when it includes series (or its DVR
/// series when it includes live or VOD), less `only_unmatched` series an enabled provider
/// series in the merge serves.
pub(crate) fn merged_series_condition() -> Condition {
    let merge_copies = db::table("merged_playlist_playlist as merge_copies")
        .select(["merge_copies.playlist_id"])
        .filter(col("merge_copies.merged_playlist_id").eq(col("merged_playlist_playlist.merged_playlist_id")));
    let served_elsewhere = db::table("series as copies")
        .join("series as own_series", col("own_series.tmdb_id").eq(col("copies.tmdb_id")))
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
            & !db::exists(served_elsewhere));
    included & unmatched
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

#[derive(laravel::db::FromRow)]
struct CategoryRow {
    id: i64,
    name: Option<String>,
    parent_id: Option<i64>,
}

async fn categories_by_id(ids: Vec<i64>) -> laravel::Result<Vec<CategoryRow>> {
    laravel::db::table("categories")
        .filter(laravel::db::col("id").is_in(ids))
        .select(["id", "name", "parent_id"])
        .get()
        .await
}

/// Ids as Eloquent eager loads them: unique and ascending, inlined.
fn id_list(ids: impl IntoIterator<Item = i64>) -> String {
    let mut ids: Vec<i64> = ids.into_iter().collect();
    ids.sort_unstable();
    ids.dedup();
    ids.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")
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
        let mut sql = Sql::default();
        sql.push("select \"tags\".*, \"taggables\".\"taggable_id\" as \"pivot_taggable_id\", \"taggables\".\"tag_id\" as \"pivot_tag_id\", \"taggables\".\"taggable_type\" as \"pivot_taggable_type\" from \"tags\" inner join \"taggables\" on \"tags\".\"id\" = \"taggables\".\"tag_id\" where \"taggables\".\"taggable_id\" in (")
            .push(&id_list(page.iter().map(|series| series.id)))
            .push(") and \"taggables\".\"taggable_type\" = ")
            .text(SERIES_MORPH)
            .push(" order by \"order_column\" asc");
        let found: Vec<(i64, Option<String>, Value)> = rows(sql, |row: &PgRow| {
            Ok((
                row.try_get("pivot_taggable_id")?,
                row.try_get("type")?,
                row.try_get("name")?,
            ))
        })
        .await?
        .try_collect()
        .await?;
        for (series_id, kind, name) in found {
            if kind.as_deref() == Some(tag_type.as_str()) {
                tags.entry(series_id).or_insert_with(|| tag_name(&name));
            }
        }
    }

    // episodes, enabled, by episode number
    let mut sql = Sql::default();
    sql.push("select * from \"episodes\" where \"episodes\".\"series_id\" in (")
        .push(&id_list(page.iter().map(|series| series.id)))
        .push(") and \"episodes\".\"enabled\" = ")
        .bool(true)
        .push(" and \"episodes\".\"is_aio_failover_clone\" = ")
        .bool(false)
        .push(" order by \"episode_num\" asc");
    let mut episodes: HashMap<i64, Vec<OutputEpisode>> = HashMap::new();
    let found: Vec<OutputEpisode> = rows(sql, OutputEpisode::from_row).await?.try_collect().await?;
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
