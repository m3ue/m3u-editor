//! Actor Filmography (`App\Filament\Pages\ActorFilmography`): an actor's TMDB photo, biography
//! and credits, found by id or name. Scoped to a playlist (the user's own, or any for an admin),
//! it lists only the movies and series the playlist has, each opening its page
//! (`FiltersFilmographyByPlaylist`).

use std::collections::HashMap;

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;
use serde_json::Value;

use crate::http::handlers::ui::media::request_content;
use crate::media::on_demand::tmdb_config;
use crate::media::tmdb::people;
use crate::models::{Playlist, User};
use crate::support::json;
use crate::support::settings::GeneralSettings;

pub(super) fn routes(route: &mut Router) {
    route.get("/actor-filmography", index);
}

/// The actor (`getPersonDetails()`).
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct Person {
    name: String,
    photo: Option<String>,
    bio: Option<String>,
}

/// A credit (`getPersonCombinedCredits()`), with its page in the playlist when it has one.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct Credit {
    tmdb_id: i64,
    title: String,
    media_type: String,
    character: Option<String>,
    year: Option<String>,
    poster_url: Option<String>,
    url: Option<String>,
}

#[derive(Page)]
#[page("actor-filmography/Index")]
pub struct ActorFilmography {
    title: String,
    /// The name asked for (not `name`, the shared app name the sidebar shows).
    searched_name: String,
    person: Option<Person>,
    filmography: Vec<Credit>,
    /// The Request Content routes a credit the playlist lacks opens its request sheet over,
    /// when the user may request it.
    request_url: Option<String>,
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct PersonQuery {
    #[serde(rename = "personId")]
    person_id: Option<i64>,
    name: Option<String>,
    #[serde(rename = "playlistId")]
    playlist_id: Option<i64>,
}

/// `filmographyPlaylistId()`: the playlist to scope to, if the user may (admins any, others
/// their own).
async fn scoped_playlist(user: &User, playlist_id: Option<i64>) -> laravel::Result<Option<i64>> {
    let Some(id) = playlist_id.filter(|id| *id > 0) else {
        return Ok(None);
    };
    let Some(playlist) = Playlist::query().filter(Playlist::id.eq(id)).first().await? else {
        return Ok(None);
    };
    Ok((user.is_admin || playlist.user_id == Some(user.id)).then_some(id))
}

/// The playlist's series or movies by TMDB id, as the id of the first of each.
async fn local(playlist_id: i64, table: &str) -> laravel::Result<HashMap<i64, i64>> {
    let mut query = db::table(table)
        .select(["id", "tmdb_id"])
        .filter(col("playlist_id").eq(playlist_id))
        .filter(col("tmdb_id").is_not_null());
    if table == "channels" {
        query = query.filter(col("is_vod").eq(true));
    }
    let rows: Vec<(i64, Option<String>)> = query.order_by(col("id").asc()).get().await?;
    let mut found = HashMap::new();
    for (id, tmdb_id) in rows {
        let tmdb_id = tmdb_id.as_deref().map_or(0, crate::support::numbers::int);
        if tmdb_id > 0 {
            found.entry(tmdb_id).or_insert(id);
        }
    }
    Ok(found)
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<PersonQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let name = query.name.clone().unwrap_or_default();
    let (person, credits) = lookup(query.person_id, &name).await?;
    let playlist_id = scoped_playlist(&user, query.playlist_id).await?;
    let local = match playlist_id {
        Some(id) => Some((local(id, "series").await?, local(id, "channels").await?)),
        None => None,
    };
    let filmography = filmography(&credits, local.as_ref(), |tv, id| {
        if tv {
            format!("/series/{id}/edit")
        } else {
            format!("/vods/{id}/edit")
        }
    });
    Ok(ActorFilmography {
        title: page_title(&name),
        searched_name: name,
        person,
        filmography,
        request_url: request_content::request_base(&user).await?,
    }
    .render())
}

/// The page's title: the actor's name as asked for, else "Actor Filmography".
pub(in crate::http::handlers::ui) fn page_title(name: &str) -> String {
    if name.is_empty() {
        crate::support::lang::get("Actor Filmography")
    } else {
        name.to_owned()
    }
}

fn text(item: &Value, key: &str) -> Option<String> {
    item.get(key)
        .filter(|value| !value.is_null())
        .map(json::to_string)
        .filter(|value| !value.is_empty())
}

/// The actor (found by name when there's no id) and their TMDB credits, when TMDB is set up.
pub(in crate::http::handlers::ui) async fn lookup(
    person_id: Option<i64>,
    name: &str,
) -> laravel::Result<(Option<Person>, Vec<Value>)> {
    let settings = GeneralSettings::load().await?;
    let Some(config) = tmdb_config(&settings) else {
        return Ok((None, Vec::new()));
    };
    let mut person_id = person_id.unwrap_or(0);
    if person_id <= 0 && !name.is_empty() {
        person_id = people::search_person_id(&config, name).await?.unwrap_or(0);
    }
    if person_id <= 0 {
        return Ok((None, Vec::new()));
    }
    let person = people::person_details(&config, person_id).await?.map(|person| Person {
        name: text(&person, "name").unwrap_or_default(),
        photo: text(&person, "photo"),
        bio: text(&person, "bio"),
    });
    Ok((person, people::combined_credits(&config, person_id).await?))
}

/// A playlist's series and movies by TMDB id, as the id of the first of each.
pub(in crate::http::handlers::ui) type LocalTitles = (HashMap<i64, i64>, HashMap<i64, i64>);

/// The credits, only those the playlist has (its series and movies by TMDB id) when scoped to
/// one, each linking to `url(is_tv, id)` (`filterFilmographyToPlaylist()`).
pub(in crate::http::handlers::ui) fn filmography(
    credits: &[Value],
    local: Option<&LocalTitles>,
    url: impl Fn(bool, i64) -> String,
) -> Vec<Credit> {
    credits
        .iter()
        .filter_map(|item| {
            let tmdb_id = item.get("tmdb_id").map_or(0, json::int);
            let media_type = text(item, "media_type").unwrap_or_else(|| "movie".to_owned());
            let url = match local {
                // Only what the playlist has
                Some((series, _)) if media_type == "tv" => Some(url(true, *series.get(&tmdb_id)?)),
                Some((_, movies)) => Some(url(false, *movies.get(&tmdb_id)?)),
                None => None,
            };
            Some(Credit {
                tmdb_id,
                title: text(item, "title").unwrap_or_default(),
                media_type,
                character: text(item, "character"),
                year: text(item, "year"),
                poster_url: text(item, "poster_url"),
                url,
            })
        })
        .collect()
}
