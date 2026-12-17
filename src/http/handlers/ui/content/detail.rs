//! The Series and VOD view pages (`ViewSeries`, `ViewVod` and their Blade heroes): the backdrop,
//! poster and title, the metadata badges, plot, cast and external links, Back, Edit and the
//! Enable or Disable switch, and a series' episodes below.

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;
use serde_json::Value;

use super::{series, vods};
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::http::handlers::ui::resource::{Action, Icon, Variant, toast};
use crate::media::logos::Logos;
use crate::models::{Episode, Season, User};
use crate::playlist::output::m3u::Environment;
use crate::support::lang;
use crate::support::settings::GeneralSettings;

pub(super) fn routes(route: &mut Router) {
    route.get("/series/{record}", show_series);
    route.post("/series/{record}/toggle-enabled", toggle_series);
    route.get("/vods/{record}", show_vod);
    route.post("/vods/{record}/toggle-enabled", toggle_vod);
}

#[derive(Page)]
#[page("media/Show")]
pub struct Show {
    title: String,
    actions: Vec<Action>,
    media: MediaDetail,
    /// A series' seasons and their episodes, to read (the edit page edits them).
    seasons: Vec<SeasonView>,
}

#[typescript]
#[derive(Serialize)]
pub struct SeasonView {
    number: i64,
    name: String,
    episodes: Vec<EpisodeView>,
}

#[typescript]
#[derive(Serialize)]
pub struct EpisodeView {
    id: i64,
    number: Option<i64>,
    title: String,
    plot: Option<String>,
    image: Option<String>,
    /// The air date, duration and rating, in order.
    badges: Vec<String>,
    enabled: bool,
}

/// What the hero shows.
#[typescript]
#[derive(Serialize, Default)]
pub struct MediaDetail {
    /// `series` or `vod`.
    kind: String,
    pub(crate) name: String,
    poster: Option<String>,
    backdrop: Option<String>,
    clear_logo: Option<String>,
    /// The release date, genre, rating, duration and such, in order.
    badges: Vec<String>,
    enabled: bool,
    plot: Option<String>,
    director: Option<String>,
    cast: Option<String>,
    /// TMDB, TVDB, IMDb and trailer links: (label, url).
    links: Vec<(String, String)>,
    /// `metadata.cast_list` / `info.cast_list`: name, character and photo.
    cast_list: Vec<CastMember>,
}

#[typescript]
#[derive(Serialize)]
pub struct CastMember {
    name: String,
    character: Option<String>,
    photo: Option<String>,
    /// The actor's filmography page, when the member has a TMDB person id.
    url: Option<String>,
    #[serde(skip)]
    person_id: i64,
}

impl MediaDetail {
    /// Links each cast member with a TMDB person id to the filmography page at `base`
    /// (`cast-section`'s `$filmographyPage`), scoped to the playlist when given.
    pub(crate) fn link_cast(&mut self, base: &str, playlist_id: Option<i64>) {
        use crate::support::url::urlencode;
        for member in &mut self.cast_list {
            if member.person_id <= 0 {
                continue;
            }
            let mut url = format!("{base}?personId={}&name={}", member.person_id, urlencode(&member.name));
            if let Some(playlist_id) = playlist_id {
                url.push_str(&format!("&playlistId={playlist_id}"));
            }
            member.url = Some(url);
        }
    }
}

fn text(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) if !text.trim().is_empty() => Some(text.trim().to_owned()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// The first of these keys holding text, looking through each object in turn.
fn first(objects: &[&Value], keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| objects.iter().find_map(|object| text(object.get(key))))
}

/// A backdrop column: a URL, a list of URLs, or a list of `{url}` objects (Emby), any of them
/// possibly held as JSON text (the view's `json_decode()` of a string column).
fn backdrop(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) if text.trim_start().starts_with(['[', '{', '"']) => {
            backdrop(serde_json::from_str::<Value>(text).ok().as_ref())
        }
        Value::String(url) if !url.is_empty() => Some(url.clone()),
        Value::Array(items) => match items.first()? {
            Value::String(url) if !url.is_empty() => Some(url.clone()),
            Value::Object(object) => text(object.get("url")),
            _ => None,
        },
        _ => None,
    }
}

fn cast_list(value: Option<&Value>) -> Vec<CastMember> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|member| {
            Some(CastMember {
                name: text(member.get("name"))?,
                character: text(member.get("character")),
                photo: text(member.get("photo")).filter(|photo| photo.starts_with("http") || photo.starts_with('/')),
                url: None,
                person_id: member.get("id").map_or(0, crate::support::json::int),
            })
        })
        .take(20)
        .collect()
}

fn external_links(
    tmdb: Option<String>,
    tmdb_kind: &str,
    tvdb: Option<String>,
    imdb: Option<String>,
    trailer: Option<String>,
) -> Vec<(String, String)> {
    let mut links = Vec::new();
    if let Some(id) = tmdb {
        links.push((
            "TMDB".to_owned(),
            format!("https://www.themoviedb.org/{tmdb_kind}/{id}"),
        ));
    }
    if let Some(id) = tvdb {
        links.push(("TVDB".to_owned(), format!("https://thetvdb.com/?tab=series&id={id}")));
    }
    if let Some(id) = imdb {
        links.push(("IMDb".to_owned(), format!("https://www.imdb.com/title/{id}")));
    }
    if let Some(trailer) = trailer {
        let url = if trailer.starts_with("http") {
            trailer
        } else {
            format!("https://www.youtube.com/watch?v={trailer}")
        };
        links.push((lang::get("Trailer"), url));
    }
    links
}

fn header(kind: &str, id: i64, enabled: bool) -> Vec<Action> {
    let (path, back, edit, enable, disable) = match kind {
        "series" => (
            "/series",
            "Back to Series",
            "Edit Series",
            "Enable Series",
            "Disable Series",
        ),
        _ => ("/vods", "Back to VOD", "Edit VOD", "Enable VOD", "Disable VOD"),
    };
    let label = if enabled { disable } else { enable };
    let play = (kind != "series").then(|| Action::play("play", "Play", format!("/player/items/channel/{id}")));
    play.into_iter()
        .chain([
            Action::visit("back", back, path).icon(Icon::ArrowLeft),
            Action::visit("edit", edit, format!("{path}/{id}/edit")).icon(Icon::Pencil),
            Action::post("toggle_enabled", label, format!("{path}/{id}/toggle-enabled"))
                .icon(if enabled { Icon::CircleX } else { Icon::CircleCheck })
                .variant(if enabled {
                    Variant::Destructive
                } else {
                    Variant::Default
                })
                .confirm(label, Some("Are you sure you would like to do this?"), "Confirm"),
        ])
        .collect()
}

pub(crate) async fn logos_environment(request: &Request) -> laravel::Result<Environment> {
    Ok(Environment::new(
        crate::http::base_url::root_url(request),
        GeneralSettings::load().await?,
    ))
}

pub async fn show_series(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    let record = series::find(&user, id).await?;
    let environment = logos_environment(&request).await?;
    let (mut media, seasons) = series_media(&record, &environment).await?;
    media.link_cast("/actor-filmography", record.playlist_id);
    let enabled = media.enabled;
    let mut actions = header("series", record.id, enabled);
    actions.extend(super::series::actions::cache_seasons_header(&record).await?);
    Ok(Show {
        title: media.name.clone(),
        actions,
        media,
        seasons,
    }
    .render())
}

/// A series' hero and its seasons, for its view pages (here and the playlist viewer's).
pub(crate) async fn series_media(
    record: &crate::models::Series,
    environment: &Environment,
) -> laravel::Result<(MediaDetail, Vec<SeasonView>)> {
    let poster = Logos { environment }.series_logo_url(record).await?;
    let metadata = record.metadata.clone().unwrap_or(Value::Null);
    let seasons = db::table("seasons")
        .filter(col("series_id").eq(record.id))
        .count()
        .await?;
    let episodes = db::table("episodes")
        .filter(col("series_id").eq(record.id))
        .count()
        .await?;
    let mut badges = Vec::new();
    badges.extend(record.release_date.clone().filter(|date| !date.is_empty()));
    badges.extend(record.genre.clone().filter(|genre| !genre.is_empty()));
    if let Some(rating) = record
        .rating
        .clone()
        .filter(|rating| !rating.is_empty() && rating != "0")
    {
        badges.push(format!("★ {rating}"));
    }
    if seasons > 0 {
        badges.push(lang::choice(":count Season|:count Seasons", seasons as i64, &[]));
    }
    if episodes > 0 {
        badges.push(lang::choice(":count Episode|:count Episodes", episodes as i64, &[]));
    }
    let name = record.name.clone().unwrap_or_default();
    let enabled = record.enabled.unwrap_or(false);
    let media = MediaDetail {
        kind: "series".to_owned(),
        name: name.clone(),
        poster: Some(poster).filter(|poster| !poster.is_empty()),
        backdrop: backdrop(record.backdrop_path.as_ref()),
        clear_logo: text(metadata.get("clearlogo")),
        badges,
        enabled,
        plot: record.plot.clone().filter(|plot| !plot.trim().is_empty()),
        director: record.director.clone().filter(|director| !director.trim().is_empty()),
        cast: record.cast.clone().filter(|cast| !cast.trim().is_empty()),
        links: external_links(
            record.tmdb_id.clone().filter(|id| !id.is_empty()),
            "tv",
            record.tvdb_id.clone().filter(|id| !id.is_empty()),
            record.imdb_id.clone().filter(|id| !id.is_empty()),
            record.youtube_trailer.clone().filter(|trailer| !trailer.is_empty()),
        ),
        cast_list: cast_list(metadata.get("cast_list")),
    };
    let seasons = season_views(record, environment).await?;
    Ok((media, seasons))
}

pub async fn show_vod(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    let channel = vods::find(&user, id).await?;
    let environment = logos_environment(&request).await?;
    let mut media = vod_media(&channel, &environment).await?;
    media.link_cast("/actor-filmography", channel.playlist_id);
    let enabled = media.enabled;
    Ok(Show {
        title: media.name.clone(),
        actions: header("vod", channel.id, enabled),
        media,
        seasons: Vec::new(),
    }
    .render())
}

/// A VOD's hero, for its view pages (here and the playlist viewer's).
pub(crate) async fn vod_media(
    channel: &crate::models::Channel,
    environment: &Environment,
) -> laravel::Result<MediaDetail> {
    let poster = Logos { environment }.channel_logo_url(channel).await?;
    let info = channel.info.clone().unwrap_or(Value::Null);
    let movie_data = channel.movie_data.clone().unwrap_or(Value::Null);
    let movie_info = movie_data.get("info").cloned().unwrap_or(Value::Null);
    let sources = [&info, &movie_info];
    let name = [&channel.title_custom, &channel.title, &channel.name]
        .into_iter()
        .find_map(|value| value.clone().filter(|value| !value.is_empty()))
        .unwrap_or_else(|| "Unknown".to_owned());
    let year = channel
        .year
        .clone()
        .filter(|year| !year.is_empty())
        .or_else(|| text(info.get("releasedate")).map(|date| date.chars().take(4).collect()));
    let duration = first(&sources, &["duration"]).or_else(|| {
        first(&sources, &["duration_secs"])
            .and_then(|seconds| seconds.parse::<i64>().ok())
            .map(|seconds| {
                let (hours, minutes) = (seconds / 3600, seconds % 3600 / 60);
                if hours > 0 {
                    format!("{hours}h {minutes}m")
                } else {
                    format!("{minutes}m")
                }
            })
    });
    let mut badges = Vec::new();
    badges.extend(year);
    badges.extend(first(&sources, &["genre"]));
    if let Some(rating) = first(&sources, &["rating"]).filter(|rating| rating != "0") {
        badges.push(format!("★ {rating}"));
    }
    badges.extend(duration);
    badges.extend(first(&sources, &["country"]));
    let enabled = channel.enabled.unwrap_or(false);
    let media = MediaDetail {
        kind: "vod".to_owned(),
        name: name.clone(),
        poster: Some(poster).filter(|poster| !poster.is_empty()),
        backdrop: backdrop(info.get("backdrop_path"))
            .or_else(|| backdrop(movie_info.get("backdrop_path")))
            .or_else(|| first(&sources, &["cover_big"])),
        clear_logo: first(&sources, &["clearlogo"]),
        badges,
        enabled,
        plot: first(&sources, &["plot", "description"]),
        director: first(&sources, &["director"]),
        cast: first(&sources, &["cast", "actors"]),
        links: external_links(
            channel
                .tmdb_id
                .clone()
                .filter(|id| !id.is_empty())
                .or_else(|| first(&sources, &["tmdb_id"])),
            "movie",
            None,
            channel
                .imdb_id
                .clone()
                .filter(|id| !id.is_empty())
                .or_else(|| first(&sources, &["imdb_id"])),
            first(&sources, &["youtube_trailer"]),
        ),
        cast_list: cast_list(info.get("cast_list").or_else(|| movie_info.get("cast_list"))),
    };
    Ok(media)
}

/// The view page's Enable or Disable (`toggle_enabled`).
pub async fn toggle_series(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let record = series::find(&user, id).await?;
    db::table("series")
        .filter(col("id").eq(record.id))
        .update(
            Values::new()
                .set("enabled", !record.enabled.unwrap_or(false))
                .set("updated_at", fresh_timestamp().await?),
        )
        .await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

pub async fn toggle_vod(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let channel = vods::find(&user, id).await?;
    db::table("channels")
        .filter(col("id").eq(channel.id))
        .update(
            Values::new()
                .set("enabled", !channel.enabled.unwrap_or(false))
                .set("updated_at", fresh_timestamp().await?),
        )
        .await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

/// A duration in seconds as "1h 5m", or the text a provider gave.
fn duration(info: &Value) -> Option<String> {
    if let Some(text) = text(info.get("duration")).filter(|text| text.contains(':') || text.parse::<i64>().is_err()) {
        return Some(text);
    }
    let seconds = text(info.get("duration_secs"))
        .or_else(|| text(info.get("duration")))
        .and_then(|seconds| seconds.parse::<i64>().ok())
        .filter(|seconds| *seconds > 0)?;
    let (hours, minutes) = (seconds / 3600, seconds % 3600 / 60);
    Some(if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m")
    })
}

/// The series' seasons in order, each with its episodes in order (failover clones left out).
async fn season_views(record: &crate::models::Series, environment: &Environment) -> laravel::Result<Vec<SeasonView>> {
    let seasons: Vec<Season> = Season::query()
        .filter(Season::series_id.eq(record.id))
        .order_by(Season::season_number.asc())
        .get()
        .await?;
    let episodes: Vec<Episode> = Episode::query()
        .filter(Episode::series_id.eq(record.id) & Episode::is_aio_failover_clone.eq(false))
        .order_by(Episode::season.asc())
        .order_by(Episode::episode_num.asc())
        .get()
        .await?;
    let logos = Logos { environment };
    let placeholder = environment.placeholder("episode");
    let mut views = Vec::with_capacity(seasons.len());
    for season in &seasons {
        let mut list = Vec::new();
        for episode in episodes.iter().filter(|episode| episode.season_id == season.id) {
            let info = episode.info.clone().unwrap_or(Value::Null);
            let image = logos.episode_logo_url(episode).await?;
            let mut badges = Vec::new();
            badges.extend(text(info.get("air_date")).or_else(|| text(info.get("release_date"))));
            badges.extend(duration(&info));
            if let Some(rating) = text(info.get("rating")).filter(|rating| rating != "0") {
                badges.push(format!("★ {rating}"));
            }
            list.push(EpisodeView {
                id: episode.id,
                number: episode.episode_num.map(i64::from),
                title: episode
                    .title
                    .clone()
                    .filter(|title| !title.trim().is_empty())
                    .unwrap_or_else(|| {
                        lang::trans(
                            "Episode :episode",
                            &[("episode", &episode.episode_num.unwrap_or_default())],
                        )
                    }),
                plot: episode
                    .plot
                    .clone()
                    .or_else(|| text(info.get("plot")))
                    .filter(|plot| !plot.trim().is_empty()),
                image: Some(image).filter(|image| !image.is_empty() && *image != placeholder),
                badges,
                enabled: episode.enabled,
            });
        }
        let number = season.season_number.map_or(0, i64::from);
        views.push(SeasonView {
            number,
            name: Some(season.name.clone())
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| lang::trans("Season :n", &[("n", &number)])),
            episodes: list,
        });
    }
    Ok(views)
}
