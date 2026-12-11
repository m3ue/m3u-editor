//! The TMDB actions the VOD groups and series categories share: Fetch TMDB Metadata
//! (`FetchTmdbIdsForGroupsAction`) and Reclassify to TMDB Genres (`ReclassifyTmdbGenres`).

use serde_json::Value;

use crate::http::handlers::ui::resource::{Action, Field, Icon, toast};
use crate::jobs::{ReclassifyTmdbGenres, RunFollowUps};
use crate::media::tmdb::scope::Scope;
use crate::models::User;
use crate::playlist::follow_ups::{FollowUp, TmdbLookup};
use crate::support::lang;
use crate::support::settings::GeneralSettings;

/// What the actions take: VOD groups or series categories.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Vod,
    // The series categories' actions aren't ported yet
    #[allow(dead_code)]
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
