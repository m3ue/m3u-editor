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
    name: String,
    person: Option<Person>,
    filmography: Vec<Credit>,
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
    let settings = GeneralSettings::load().await?;
    let mut person = None;
    let mut credits = Vec::new();
    if let Some(config) = tmdb_config(&settings) {
        let mut person_id = query.person_id.unwrap_or(0);
        if person_id <= 0 && !name.is_empty() {
            person_id = people::search_person_id(&config, &name).await?.unwrap_or(0);
        }
        if person_id > 0 {
            person = people::person_details(&config, person_id).await?;
            credits = people::combined_credits(&config, person_id).await?;
        }
    }

    let text = |item: &Value, key: &str| {
        item.get(key)
            .filter(|value| !value.is_null())
            .map(json::to_string)
            .filter(|value| !value.is_empty())
    };
    let playlist_id = scoped_playlist(&user, query.playlist_id).await?;
    let (series, movies) = match playlist_id {
        Some(id) => (local(id, "series").await?, local(id, "channels").await?),
        None => (HashMap::new(), HashMap::new()),
    };
    let filmography = credits
        .iter()
        .filter_map(|item| {
            let tmdb_id = item.get("tmdb_id").map_or(0, json::int);
            let media_type = text(item, "media_type").unwrap_or_else(|| "movie".to_owned());
            let url = match playlist_id {
                // Only what the playlist has
                Some(_) if media_type == "tv" => Some(format!("/series/{}/edit", series.get(&tmdb_id)?)),
                Some(_) => Some(format!("/vods/{}/edit", movies.get(&tmdb_id)?)),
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
        .collect();
    let person = person.map(|person| Person {
        name: text(&person, "name").unwrap_or_default(),
        photo: text(&person, "photo"),
        bio: text(&person, "bio"),
    });
    Ok(ActorFilmography {
        title: if name.is_empty() {
            crate::support::lang::get("Actor Filmography")
        } else {
            name.clone()
        },
        name,
        person,
        filmography,
    }
    .render())
}
