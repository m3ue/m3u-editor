//! The Manual TMDB Search on the VOD and Series pages (`TmdbService::searchMovieManual()` and
//! `searchTvSeriesManual()`): up to ten titles for a query, or the title a TMDB ID or a
//! themoviedb.org link names. The pick is applied by `super::selection`.

use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;
use serde_json::Value;

use super::matching::{Tmdb, extract_year_from_title, normalize_title};
use crate::support::strings;

/// Which of TMDB's two namespaces a search reads: movies or TV series.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Movie,
    Tv,
}

impl Kind {
    fn path(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Tv => "tv",
        }
    }
}

/// A result as the search results list draws it (`mapManualMovieResult()` and
/// `mapManualTvResult()`).
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Found {
    pub id: i64,
    pub name: String,
    pub original_name: Option<String>,
    pub year: Option<String>,
    pub overview: String,
    pub poster_path: Option<String>,
    pub vote_average: Option<f64>,
    /// A series' countries, joined (`origin_country`).
    pub origin_country: Option<String>,
}

static LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)themoviedb\.org/(?:[a-z]{2}(?:-[A-Z]{2})?/)?(movie|tv)/(\d+)").expect("valid"));
static TMDB_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^tmdb\s*[:#-]?\s*(\d+)$").expect("valid"));
static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+$").expect("valid"));

impl Tmdb {
    /// `searchMovieManual()` / `searchTvSeriesManual()`.
    pub async fn search_manual(&self, kind: Kind, query: &str, year: Option<i64>) -> Vec<Found> {
        let (id_match, id_only) = self.resolve_manual_id(kind, query).await;
        let fallback: Vec<Found> = id_match.iter().cloned().collect();
        if id_only {
            return fallback;
        }

        // A year in the query itself counts, and the query is normalized so quality and language
        // tags don't break the match
        let year = year.or_else(|| extract_year_from_title(query));
        let mut params = vec![
            self.key(),
            ("query", normalize_title(query)),
            ("language", self.language().to_owned()),
            ("include_adult", "false".to_owned()),
        ];
        if let Some(year) = year {
            let name = match kind {
                Kind::Movie => "primary_release_year",
                Kind::Tv => "first_air_date_year",
            };
            params.push((name, year.to_string()));
        }
        let Some(reply) = self.request(&format!("/search/{}", kind.path()), &params).await else {
            return fallback;
        };
        if !reply.successful() {
            tracing::warn!(status = reply.status, "TMDB manual {} search failed", kind.path());
            return fallback;
        }
        let results: Vec<Found> = reply
            .json
            .get("results")
            .and_then(Value::as_array)
            .map(|results| results.iter().take(10).map(|result| map(kind, result)).collect())
            .unwrap_or_default();

        // `prependManualIdMatch()`: the ID match first, without repeating it
        match id_match {
            Some(first) => std::iter::once(first.clone())
                .chain(results.into_iter().filter(|result| result.id != first.id))
                .collect(),
            None => results,
        }
    }

    /// `resolveManualIdQuery()`: a bare number is looked up by ID and still searched by title
    /// (titles like "1917" are numbers too); "tmdb:603" or a themoviedb.org link is only looked up,
    /// and a link to the other namespace finds nothing.
    async fn resolve_manual_id(&self, kind: Kind, query: &str) -> (Option<Found>, bool) {
        let query = query.trim();
        if let Some(captures) = LINK.captures(query) {
            let found = if captures[1].eq_ignore_ascii_case(kind.path()) {
                self.find_manual(kind, captures[2].parse().unwrap_or_default()).await
            } else {
                None
            };
            return (found, true);
        }
        if let Some(captures) = TMDB_ID.captures(query) {
            return (
                self.find_manual(kind, captures[1].parse().unwrap_or_default()).await,
                true,
            );
        }
        if NUMBER.is_match(query) {
            return (self.find_manual(kind, query.parse().unwrap_or_default()).await, false);
        }
        (None, false)
    }

    /// `findManualResultById()`: the title of that ID, shaped as a result.
    async fn find_manual(&self, kind: Kind, id: i64) -> Option<Found> {
        if id <= 0 {
            return None;
        }
        let reply = self
            .request(
                &format!("/{}/{id}", kind.path()),
                &[self.key(), ("language", self.language().to_owned())],
            )
            .await?;
        (reply.successful() && reply.json.get("id").is_some_and(|id| !id.is_null())).then(|| map(kind, &reply.json))
    }
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// `mapManualMovieResult()` / `mapManualTvResult()`, as the list reads them.
fn map(kind: Kind, result: &Value) -> Found {
    let (title, original, date) = match kind {
        Kind::Movie => ("title", "original_title", "release_date"),
        Kind::Tv => ("name", "original_name", "first_air_date"),
    };
    let original_name = text(result, original);
    // `Str::limit($overview, 200)`
    let overview = text(result, "overview").unwrap_or_default();
    let limited = strings::str_limit(&overview, 200);
    let overview = if limited == overview {
        overview
    } else {
        format!("{limited}...")
    };
    Found {
        id: result.get("id").and_then(Value::as_i64).unwrap_or_default(),
        name: text(result, title)
            .or_else(|| original_name.clone())
            .unwrap_or_else(|| "Unknown".to_owned()),
        original_name,
        year: text(result, date)
            .filter(|date| !date.is_empty())
            .map(|date| date.chars().take(4).collect()),
        overview,
        poster_path: text(result, "poster_path"),
        vote_average: result.get("vote_average").and_then(Value::as_f64),
        origin_country: (kind == Kind::Tv).then(|| {
            result
                .get("origin_country")
                .and_then(Value::as_array)
                .map(|countries| {
                    countries
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default()
        }),
    }
}
