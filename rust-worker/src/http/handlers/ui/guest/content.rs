//! The playlist viewer's VOD and Series (`VodResource` and `SeriesResource` of the guest
//! panel): the playlist's enabled movies and series, each with its view page. Play waits for
//! the in-app player, as the main UI's does.

use std::collections::HashMap;

use laravel::db::{self, Condition, col};
use laravel::prelude::*;
use laravel::session::Session;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;

use super::{Guest, GuestShell};
use crate::http::handlers::ui::content::actor_filmography::{self, Credit, Person, PersonQuery};
use crate::http::handlers::ui::content::channels::limit;
use crate::http::handlers::ui::content::detail::{self, MediaDetail, SeasonView};
use crate::http::handlers::ui::content::vods;
use crate::http::handlers::ui::resource::{self, Action, Column, Icon, Row, Table, TableQuery, Tone};
use crate::media::logos::Logos;
use crate::models::{Channel, Series};
use crate::playlist::output::alias::ContentType;
use crate::playlist::output::{Kind, Playlist};
use crate::support::lang;
use crate::support::php_date_format;
use crate::support::settings::GeneralSettings;

pub(super) fn routes(route: &mut Router) {
    route.get("/playlist/v/{uuid}/vod", vod_index);
    route.get("/playlist/v/{uuid}/vod/{record}", vod_show);
    route.get("/playlist/v/{uuid}/series", series_index);
    route.get("/playlist/v/{uuid}/series/{record}", series_show);
    route.get("/playlist/v/{uuid}/actor-filmography", filmography);
}

/// A guest list page (`ListVod`, `ListSeries`, `ListGuestDvrRules`).
#[derive(Page)]
#[page("guest/List")]
pub struct List {
    pub(super) shell: GuestShell,
    pub(super) title: String,
    pub(super) table: Table,
}

/// A guest view page (`ViewVod`, `ViewSeries`): the main UI's hero, with Back.
#[derive(Page)]
#[page("guest/Show")]
pub struct Show {
    shell: GuestShell,
    title: String,
    back: GuestBack,
    media: MediaDetail,
    seasons: Vec<SeasonView>,
}

#[typescript]
#[derive(Serialize)]
pub struct GuestBack {
    pub(super) label: String,
    pub(super) href: String,
}

/// Matches no row: an alias with no target (PHP's fell through to every user's records).
fn nothing(table: &str) -> Condition {
    col(format!("{table}.id")).is_null()
}

/// The ids of a merged playlist's sources that contribute this content
/// (`MergedPlaylist::sourcePlaylistIds()`).
fn merged_sources(merged_playlist_id: i64, include: &str) -> db::Builder {
    db::table("merged_playlist_playlist")
        .select(["merged_playlist_playlist.playlist_id"])
        .filter(
            col("merged_playlist_playlist.merged_playlist_id").eq(merged_playlist_id)
                & col(format!("merged_playlist_playlist.{include}")).eq(true),
        )
}

/// What a guest's records belong to: the playlist's own, a custom playlist's members, or a
/// merged playlist's contributing sources (an alias's target, in PHP's order of checks).
fn owner_condition(playlist: &Playlist, table: &str, pivot: &str, include: &str) -> Condition {
    let own = |id: i64| col(format!("{table}.playlist_id")).eq(id);
    let custom = |id: i64| {
        let foreign = format!("{pivot}.{}_id", table.trim_end_matches('s'));
        col(format!("{table}.id")).is_in(
            db::table(pivot)
                .select([foreign.as_str()])
                .filter(col(format!("{pivot}.custom_playlist_id")).eq(id)),
        )
    };
    let merged = |id: i64| col(format!("{table}.playlist_id")).is_in(merged_sources(id, include));
    match (playlist.kind, playlist.alias.as_ref()) {
        (Kind::Standard, _) => own(playlist.id),
        (Kind::Custom, _) => custom(playlist.id),
        (Kind::Merged, _) => merged(playlist.id),
        (Kind::Alias, Some(alias)) => {
            if let Some(id) = alias.playlist_id {
                own(id)
            } else if let Some(id) = alias.custom_playlist_id {
                custom(id)
            } else if let Some(id) = alias.merged_playlist_id {
                merged(id)
            } else {
                nothing(table)
            }
        }
        (Kind::Alias, None) => nothing(table),
    }
}

/// `VodResource::getEloquentQuery()`: the playlist's enabled movies, an alias's filtered.
async fn vod_scope(playlist: &Playlist) -> laravel::Result<db::Builder<Channel>> {
    let mut records = Channel::query()
        .filter(Channel::enabled.eq(true) & Channel::is_vod.eq(true) & Channel::is_aio_failover_clone.eq(false))
        .filter(owner_condition(
            playlist,
            "channels",
            "channel_custom_playlist",
            "include_vod",
        ));
    if let Some(alias) = &playlist.alias
        && alias.is_content_filtered(ContentType::Vod)
    {
        records = records.filter(alias.content_condition(ContentType::Vod).await?);
    }
    Ok(records)
}

/// `SeriesResource::getEloquentQuery()`: the playlist's enabled series, an alias's filtered.
async fn series_scope(playlist: &Playlist) -> laravel::Result<db::Builder<Series>> {
    let mut records = Series::query().filter(Series::enabled.eq(true)).filter(owner_condition(
        playlist,
        "series",
        "series_custom_playlist",
        "include_series",
    ));
    if let Some(alias) = &playlist.alias
        && let Some(condition) = alias.series_condition().await?
    {
        records = records.filter(condition);
    }
    Ok(records)
}

/// The created and updated times in the date format setting (`DateFormatService::format()`).
async fn date_formatter() -> laravel::Result<impl Fn(Option<Timestamp>) -> Option<String>> {
    let settings = GeneralSettings::load().await?;
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());
    // The columns hold the editor's wall clock, which reads back as UTC
    Ok(move |at: Option<Timestamp>| {
        at.map(|at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), &date_format))
    })
}

/// A page other than Live TV sends a guest who isn't signed in back there.
fn sign_in_first(guest: &Guest) -> Option<Response> {
    guest
        .login
        .is_none()
        .then(|| Redirect::to(guest.path("live")).into_response())
}

const VOD_SEARCHABLE: &[&str] = &["group", "lang", "country", "stream_id", "title", "name", "url"];
const VOD_SORTABLE: &[&str] = &[
    "group",
    "lang",
    "country",
    "stream_id",
    "title",
    "name",
    "url",
    "created_at",
    "updated_at",
];

async fn vod_index(
    Params(uuid): Params<String>,
    session: Session,
    Query(query): Query<TableQuery>,
    request: Request,
) -> laravel::Result<Response> {
    let guest = Guest::load(&session, &uuid).await?;
    if let Some(redirect) = sign_in_first(&guest) {
        return Ok(redirect);
    }
    let mut records = vod_scope(&guest.playlist).await?;
    let mut page_query = query.clone();
    let sort = query.sort(&[VOD_SORTABLE, &["release_date"]].concat());
    if sort.as_ref().is_some_and(|sort| sort.column == "release_date") {
        let sort = sort.as_ref().expect("checked above");
        records = vods::sorted(records, "release_date", sort.direction);
        page_query.sort = None;
    }
    let (records, plain_sort, pagination) =
        resource::paginate(records, &page_query, VOD_SEARCHABLE, VOD_SORTABLE, "id").await?;

    let environment = detail::logos_environment(&request).await?;
    let logos = Logos {
        environment: &environment,
    };
    let formatted = date_formatter().await?;
    let mut rows = Vec::with_capacity(records.len());
    for channel in &records {
        let title = channel
            .title_custom
            .clone()
            .filter(|title| !title.is_empty())
            .or_else(|| channel.title.clone())
            .unwrap_or_default();
        let has_metadata = channel.info.as_ref().is_some_and(crate::support::json::truthy)
            || channel.movie_data.as_ref().is_some_and(crate::support::json::truthy);
        let mut row = Row::new(channel.id.to_string())
            .cell("logo", logos.channel_logo_url(channel).await?)
            .cell("info", title)
            .cell("has_metadata", if has_metadata { "yes" } else { "no" })
            .cell("group", channel.group.clone())
            .cell("lang", channel.lang.clone())
            .cell("country", channel.country.clone())
            .cell("stream_id", channel.stream_id.clone())
            .cell("title", channel.title.clone())
            .cell("name", channel.name.clone())
            .cell("url", channel.url.clone())
            .cell("release_date", vods::release_date(channel))
            .cell("created_at", formatted(channel.created_at))
            .cell("updated_at", formatted(channel.updated_at));
        if let Some(description) = vods::info_description(channel) {
            row = row.description("info", description);
        }
        rows.push(row);
    }

    let table = Table {
        columns: vec![
            Column::image("logo", "Cover").toggleable(),
            Column::text("info", "Info").toggleable(),
            Column::icon(
                "has_metadata",
                "Metadata",
                &[
                    ("yes", Icon::CircleCheck, Tone::Success),
                    ("no", Icon::Minus, Tone::Gray),
                ],
            ),
            Column::badge("group", "Category").sortable().toggleable(),
            Column::text("lang", "Lang").sortable().hidden(),
            Column::text("country", "Country").sortable().hidden(),
            Column::text("stream_id", "Default ID").sortable().hidden(),
            Column::text("title", "Default Title").sortable().hidden(),
            Column::text("name", "Default Name").sortable().hidden(),
            Column::text("url", "Default URL").sortable().hidden(),
            Column::text("release_date", "Release Date").sortable().toggleable(),
            Column::text("created_at", "Created at").sortable().hidden(),
            Column::text("updated_at", "Updated at").sortable().hidden(),
        ],
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort: sort.or(plain_sort),
        pagination,
        header_actions: Vec::new(),
        row_actions: vec![view_action(&guest, "vod")],
        bulk_actions: Vec::new(),
        empty: "No VOD channels".to_owned(),
        record_action: None,
        poll: None,
        filters: Vec::new(),
        tabs: Vec::new(),
        active_tab: None,
    }
    .offer_every_row_action();
    Ok(List {
        shell: guest.shell().await?,
        title: lang::get("VOD"),
        table,
    }
    .render()
    .into_response())
}

fn view_action(guest: &Guest, page: &str) -> Action {
    Action::visit("view", "View", format!("{}/{{key}}", guest.path(page)))
        .icon(Icon::Eye)
        .icon_only()
}

async fn vod_show(
    Params((uuid, record)): Params<(String, i64)>,
    session: Session,
    request: Request,
) -> laravel::Result<Response> {
    let guest = Guest::load(&session, &uuid).await?;
    if let Some(redirect) = sign_in_first(&guest) {
        return Ok(redirect);
    }
    let channel = vod_scope(&guest.playlist)
        .await?
        .filter(Channel::id.eq(record))
        .first()
        .await?
        .or_abort(404)?;
    let environment = detail::logos_environment(&request).await?;
    let mut media = detail::vod_media(&channel, &environment).await?;
    media.link_cast(&guest.path("actor-filmography"), None);
    Ok(Show {
        shell: guest.shell().await?,
        title: media.name.clone(),
        back: GuestBack {
            label: lang::get("Back to VOD"),
            href: guest.path("vod"),
        },
        media,
        seasons: Vec::new(),
    }
    .render()
    .into_response())
}

const SERIES_SEARCHABLE: &[&str] = &["cover", "name", "genre", "release_date", "rating"];
const SERIES_SORTABLE: &[&str] = &["release_date", "rating_5based", "created_at", "updated_at"];
/// Sorted by a count or the category's name rather than a column.
const SERIES_SORTED_BY_QUERY: &[&str] = &["seasons_count", "episodes_count", "category"];

async fn series_index(
    Params(uuid): Params<String>,
    session: Session,
    Query(query): Query<TableQuery>,
    request: Request,
) -> laravel::Result<Response> {
    let guest = Guest::load(&session, &uuid).await?;
    if let Some(redirect) = sign_in_first(&guest) {
        return Ok(redirect);
    }
    let mut records = series_scope(&guest.playlist)
        .await?
        .with(Series::category)
        .with_count((Series::seasons, Series::episodes));
    let mut page_query = query.clone();
    let sort = query.sort(&[SERIES_SORTABLE, SERIES_SORTED_BY_QUERY].concat());
    if let Some(sort) = sort
        .as_ref()
        .filter(|sort| SERIES_SORTED_BY_QUERY.contains(&sort.column.as_str()))
    {
        let asc = sort.direction == resource::Direction::Asc;
        records = match sort.column.as_str() {
            "seasons_count" => records.order_by(if asc {
                Series::seasons.count().asc()
            } else {
                Series::seasons.count().desc()
            }),
            "episodes_count" => records.order_by(if asc {
                Series::episodes.count().asc()
            } else {
                Series::episodes.count().desc()
            }),
            _ => {
                let expression =
                    db::raw!("(SELECT categories.name FROM categories WHERE categories.id = series.category_id)");
                records.order_by(if asc { expression.asc() } else { expression.desc() })
            }
        };
        page_query.sort = None;
    }
    let (records, plain_sort, pagination) =
        resource::paginate(records, &page_query, SERIES_SEARCHABLE, SERIES_SORTABLE, "id").await?;

    let environment = detail::logos_environment(&request).await?;
    let logos = Logos {
        environment: &environment,
    };
    let formatted = date_formatter().await?;
    let mut rows = Vec::with_capacity(records.len());
    for series in &records {
        let trailer = series.youtube_trailer.clone().filter(|trailer| !trailer.is_empty());
        let mut row = Row::new(series.id.to_string())
            .cell("cover", logos.series_logo_url(series).await?)
            .cell("name", series.name.clone())
            .cell("seasons_count", series.seasons.count() as i64)
            .cell("episodes_count", series.episodes.count() as i64)
            .cell(
                "category",
                series.category.as_ref().and_then(|category| category.name.clone()),
            )
            .cell("genre", series.genre.clone())
            .cell("youtube_trailer", trailer.clone())
            .placeholder("youtube_trailer", lang::get("No trailer ID set."))
            .cell("release_date", series.release_date.clone())
            .cell("rating", series.rating.clone())
            .cell("rating_5based", series.rating_5based.map(|rating| rating.to_string()))
            .cell("created_at", formatted(series.created_at))
            .cell("updated_at", formatted(series.updated_at));
        if let Some(trailer) = trailer {
            row = row.url("youtube_trailer", format!("https://www.youtube.com/watch?v={trailer}"));
        }
        let plot = limit(series.plot.as_deref().unwrap_or_default(), 200);
        if !plot.is_empty() {
            row = row.description("name", plot);
        }
        rows.push(row);
    }

    let table = Table {
        columns: vec![
            Column::image("cover", "Cover"),
            Column::text("name", "Info"),
            Column::badge("seasons_count", "Seasons").sortable().toggleable(),
            Column::badge("episodes_count", "Episodes").sortable().toggleable(),
            Column::badge("category", "Category").sortable(),
            Column::text("genre", "Genre"),
            Column::link("youtube_trailer", "YouTube Trailer"),
            Column::text("release_date", "Release date").sortable(),
            Column::badge("rating", "Rating").colors(&[("*", Tone::Success)]),
            Column::badge("rating_5based", "Rating 5based")
                .colors(&[("*", Tone::Success)])
                .sortable(),
            Column::text("created_at", "Created at").sortable().hidden(),
            Column::text("updated_at", "Updated at").sortable().hidden(),
        ],
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort: sort.or(plain_sort),
        pagination,
        header_actions: Vec::new(),
        row_actions: vec![view_action(&guest, "series")],
        bulk_actions: Vec::new(),
        empty: "No series".to_owned(),
        record_action: None,
        poll: None,
        filters: Vec::new(),
        tabs: Vec::new(),
        active_tab: None,
    }
    .offer_every_row_action();
    Ok(List {
        shell: guest.shell().await?,
        title: lang::get("Series"),
        table,
    }
    .render()
    .into_response())
}

async fn series_show(
    Params((uuid, record)): Params<(String, i64)>,
    session: Session,
    request: Request,
) -> laravel::Result<Response> {
    let guest = Guest::load(&session, &uuid).await?;
    if let Some(redirect) = sign_in_first(&guest) {
        return Ok(redirect);
    }
    let series = series_scope(&guest.playlist)
        .await?
        .filter(Series::id.eq(record))
        .first()
        .await?
        .or_abort(404)?;
    let environment = detail::logos_environment(&request).await?;
    let (mut media, seasons) = detail::series_media(&series, &environment).await?;
    media.link_cast(&guest.path("actor-filmography"), None);
    Ok(Show {
        shell: guest.shell().await?,
        title: media.name.clone(),
        back: GuestBack {
            label: lang::get("Back to series"),
            href: guest.path("series"),
        },
        media,
        seasons,
    }
    .render()
    .into_response())
}

/// Actor Filmography (`GuestActorFilmography`): the actor's credits the playlist has, each
/// opening its VOD or Series page here.
#[derive(Page)]
#[page("guest/ActorFilmography")]
pub struct ActorFilmography {
    shell: GuestShell,
    title: String,
    name: String,
    person: Option<Person>,
    filmography: Vec<Credit>,
}

/// The first of the scope's records with each of these TMDB ids, by id.
fn first_by_tmdb_id(records: impl IntoIterator<Item = (i64, Option<String>)>) -> HashMap<i64, i64> {
    let mut found = HashMap::new();
    for (id, tmdb_id) in records {
        let tmdb_id = tmdb_id.as_deref().map_or(0, crate::support::numbers::int);
        if tmdb_id > 0 {
            found.entry(tmdb_id).or_insert(id);
        }
    }
    found
}

/// `filterFilmographyToPlaylist()` over what the guest's VOD and Series pages show, so each
/// credit opens a page the guest can see.
async fn filmography(
    Params(uuid): Params<String>,
    session: Session,
    Query(query): Query<PersonQuery>,
) -> laravel::Result<Response> {
    let guest = Guest::load(&session, &uuid).await?;
    if let Some(redirect) = sign_in_first(&guest) {
        return Ok(redirect);
    }
    let name = query.name().to_owned();
    let (person, credits) = actor_filmography::lookup(query.person_id(), &name).await?;
    let wanted = |tv: bool| -> Vec<String> {
        credits
            .iter()
            .filter(|item| (item.get("media_type").and_then(serde_json::Value::as_str) == Some("tv")) == tv)
            .filter_map(|item| item.get("tmdb_id").map(crate::support::json::int))
            .filter(|id| *id > 0)
            .map(|id| id.to_string())
            .collect()
    };
    let series = series_scope(&guest.playlist)
        .await?
        .filter(Series::tmdb_id.is_in(wanted(true)))
        .order_by(Series::id.asc())
        .get()
        .await?;
    let movies = vod_scope(&guest.playlist)
        .await?
        .filter(Channel::tmdb_id.is_in(wanted(false)))
        .order_by(Channel::id.asc())
        .get()
        .await?;
    let local = (
        first_by_tmdb_id(series.into_iter().map(|series| (series.id, series.tmdb_id))),
        first_by_tmdb_id(movies.into_iter().map(|channel| (channel.id, channel.tmdb_id))),
    );
    let filmography = actor_filmography::filmography(&credits, Some(&local), |tv, id| {
        guest.path(&format!("{}/{id}", if tv { "series" } else { "vod" }))
    });
    Ok(ActorFilmography {
        shell: guest.shell().await?,
        title: actor_filmography::page_title(&name),
        name,
        person,
        filmography,
    }
    .render()
    .into_response())
}
