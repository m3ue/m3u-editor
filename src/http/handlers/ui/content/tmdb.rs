//! The TMDB actions the VOD groups and series categories share: Fetch TMDB Metadata
//! (`FetchTmdbIdsForGroupsAction`) and Reclassify to TMDB Genres (`ReclassifyTmdbGenres`).

use serde_json::Value;

use crate::http::handlers::ui::resource::{Action, Field, Icon, toast};
use crate::jobs::{ReclassifyTmdbGenres, RunFollowUps};
use crate::media::on_demand;
use crate::media::tmdb::manual;
use crate::media::tmdb::matching::Tmdb;
use crate::media::tmdb::scope::Scope;
use crate::models::User;
use crate::playlist::follow_ups::{FollowUp, TmdbLookup};
use crate::support::lang;
use crate::support::settings::GeneralSettings;

/// What the actions take: VOD groups or series categories.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Vod,
    Series,
}

/// `guardApiKey()`: whether a TMDB API key is set, else the "TMDB API Key Required" toast.
pub async fn has_api_key() -> laravel::Result<bool> {
    let has_key = GeneralSettings::load()
        .await?
        .string("tmdb_api_key")
        .is_some_and(|key| !key.is_empty());
    if !has_key {
        toast(
            "error",
            "TMDB API Key Required",
            Some(&lang::get(
                "Please configure your TMDB API key in Settings > TMDB before using this feature.",
            )),
        )?;
    }
    Ok(has_key)
}

/// "Fetch TMDB Metadata" for groups or categories, posting to `url`.
pub fn fetch_action(url: impl Into<String>, kind: Kind) -> Action {
    let (description, help) = match kind {
        Kind::Vod => (
            "Search TMDB for matching movies and fetch full metadata (plot, artwork, cast, genres) plus TMDB and IMDB IDs for the enabled VOD channels in the selected group(s)? This also enables Trash Guides compatibility for Radarr.",
            "Overwrite existing TMDB metadata? If disabled, only items missing metadata are fetched.",
        ),
        Kind::Series => (
            "Search TMDB for matching TV series and fetch full metadata (plot, artwork, cast, genres, seasons and episodes) plus TMDB, TVDB and IMDB IDs for the enabled series in the selected category(ies)? This also enables Trash Guides compatibility for Sonarr.",
            "Overwrite existing TMDB metadata? If disabled, only series missing metadata are fetched.",
        ),
    };
    Action::post("fetch_tmdb_ids", "Fetch TMDB Metadata", url)
        .icon(Icon::Search)
        .confirm("Fetch TMDB Metadata", Some(description), "Yes, fetch metadata now")
        .field(Field::toggle("overwrite_existing", "Overwrite Existing Metadata").help(help))
}

/// `FetchTmdbIdsForGroupsAction::dispatch()`: the groups' (or categories') TMDB lookup.
pub async fn fetch(user: &User, ids: Vec<i64>, kind: Kind, overwrite_existing: bool) -> laravel::Result<()> {
    if !has_api_key().await? {
        return Ok(());
    }
    let ids: Vec<Value> = ids.into_iter().map(Value::from).collect();
    let scope = match kind {
        Kind::Vod => Scope {
            vod_group_ids: Some(ids),
            ..Scope::default()
        },
        Kind::Series => Scope {
            series_category_ids: Some(ids),
            ..Scope::default()
        },
    };
    RunFollowUps {
        steps: vec![FollowUp::TmdbLookup(TmdbLookup {
            scope,
            overwrite_existing,
            user_id: Some(user.id),
            ..TmdbLookup::default()
        })],
    }
    .dispatch()
    .await?;
    let body = match kind {
        Kind::Vod => {
            "Only enabled VOD channels in the selected group(s) will be processed. You will be notified when it is complete."
        }
        Kind::Series => {
            "Only enabled series in the selected category(ies) will be processed. You will be notified when it is complete."
        }
    };
    toast("success", "TMDB metadata fetch started", Some(&lang::get(body)))
}

/// "Reclassify to TMDB Genres", posting to `url`.
pub fn reclassify_action(url: impl Into<String>, description: &str) -> Action {
    Action::post("reclassify_tmdb_genres", "Reclassify to TMDB Genres", url)
        .icon(Icon::Tag)
        .confirm("Reclassify to TMDB Genres", Some(description), "Confirm")
}

/// "Reclassify to TMDB Genres": each playlist's VOD groups (or categories) reclassified.
pub async fn reclassify(user: &User, playlist_ids: Vec<i64>, kind: Kind) -> laravel::Result<()> {
    if !has_api_key().await? {
        return Ok(());
    }
    let mut seen = Vec::new();
    for playlist_id in playlist_ids {
        if seen.contains(&playlist_id) {
            continue;
        }
        seen.push(playlist_id);
        ReclassifyTmdbGenres {
            kind: match kind {
                Kind::Vod => "vod",
                Kind::Series => "series",
            }
            .to_owned(),
            playlist_id,
            user_id: user.id,
        }
        .dispatch()
        .await?;
    }
    toast(
        "success",
        "Reclassify started",
        Some(&lang::get("You will be notified once complete.")),
    )
}

/// "Manual TMDB Search" on a VOD (`movie`) or series (`tv`) row: a dialog searching TMDB, whose
/// picked result is applied with its full metadata. It has no submit button of its own; picking
/// a result submits it.
pub fn manual_search_action(url: impl Into<String>, kind: manual::Kind) -> Action {
    let (description, search) = match kind {
        manual::Kind::Movie => ("Search The Movie Database for this movie", "movie"),
        manual::Kind::Tv => ("Search The Movie Database for this series", "tv"),
    };
    Action::post("manual_tmdb_search", "Manual TMDB Search", url)
        .icon(Icon::Search)
        .confirm("Manual TMDB Search", Some(description), "Apply")
        .view_only()
        .field(
            Field::tmdb_search("tmdb_id", "Search TMDB", search, "/tmdb/search").help(
                "Search by title, or enter a TMDB ID or themoviedb.org link. Click on a result to apply the TMDB IDs.",
            ),
        )
}

/// A manual search's starting values: the record's title and year, and its current IDs.
pub fn manual_search_value(query: &str, year: Option<i64>, current: &[(&str, Option<&str>)]) -> Value {
    let current: serde_json::Map<String, Value> = current
        .iter()
        .map(|(name, id)| {
            (
                (*name).to_owned(),
                id.filter(|id| !id.is_empty()).map_or(Value::Null, Value::from),
            )
        })
        .collect();
    serde_json::json!({ "query": query, "year": year, "current": current })
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct SearchQuery {
    kind: Option<String>,
    query: Option<String>,
    year: Option<i64>,
}

/// The manual search's results, as JSON (none without an API key, as PHP logs and moves on).
pub async fn search(
    _user: laravel::auth::Authenticated<User>,
    laravel::http::Query(query): laravel::http::Query<SearchQuery>,
) -> laravel::Result<laravel::http::Json<Vec<manual::Found>>> {
    let text = query.query.unwrap_or_default();
    let (Some(tmdb), false) = (client().await?, text.trim().is_empty()) else {
        return Ok(laravel::http::Json(Vec::new()));
    };
    let kind = if query.kind.as_deref() == Some("tv") {
        manual::Kind::Tv
    } else {
        manual::Kind::Movie
    };
    let year = query.year.filter(|year| (1900..=2100).contains(year));
    Ok(laravel::http::Json(tmdb.search_manual(kind, &text, year).await))
}

/// The TMDB client the manual search and its pick use, while an API key is set.
pub async fn client() -> laravel::Result<Option<Tmdb>> {
    Ok(on_demand::tmdb_config(&GeneralSettings::load().await?).map(|config| Tmdb::new(config, 0)))
}

/// `applyTmdbSelection()`'s toast for what the pick did.
pub fn applied_toast(result: Option<Value>, series: bool) -> laravel::Result<()> {
    let text = |key: &str, result: &Value| match &result[key] {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    match result.filter(|result| result["applied"] == Value::Bool(true)) {
        Some(result) if series => toast(
            "success",
            "TMDB Metadata Applied",
            Some(&lang::trans(
                "Successfully linked \":name\" to TMDB: :tmdb_id with full metadata.",
                &[("name", &text("name", &result)), ("tmdb_id", &text("tmdb_id", &result))],
            )),
        ),
        Some(result) => toast(
            "success",
            "TMDB Metadata Applied",
            Some(&lang::trans(
                "Successfully linked \":name\" to \":title\" (TMDB: :tmdb_id) with full metadata.",
                &[
                    ("name", &text("name", &result)),
                    ("title", &text("title", &result)),
                    ("tmdb_id", &text("tmdb_id", &result)),
                ],
            )),
        ),
        None => toast(
            "error",
            "Error",
            Some(&lang::get(if series {
                "Failed to fetch TMDB data for this series."
            } else {
                "Failed to fetch TMDB data for this movie."
            })),
        ),
    }
}

/// The picked TMDB ID a manual search posts.
#[laravel::input]
#[validate(anyone)]
pub struct Picked {
    #[validate(required)]
    pub tmdb_id: i64,
}
