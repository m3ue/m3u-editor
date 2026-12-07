//! The manual TMDB search's pick (`App\Panel\Tmdb\ApplyTmdbMatch`): links a VOD channel or a
//! series to the TMDB title the user chose and applies its full metadata.

use laravel::time::Timestamp;
use serde_json::{Map, Value, json};

use super::ids::{at, bag, category, gmdate_time, joined, primary_genre, text, vod_group};
use super::matching::{Tmdb, empty, int_cast};
use crate::models::{Category, Channel, Group, Series};
use crate::support::strings;

/// `$value ?? null` for a details field.
fn field<'a>(details: &'a Value, name: &str) -> Option<&'a Value> {
    details.get(name).filter(|value| !value.is_null())
}

/// A column PHP's `empty()` holds blank (`null`, `""` or `"0"`).
fn blank(column: Option<&str>) -> bool {
    column.is_none_or(strings::falsy)
}

/// `applyVodMetadata()`: the action's answer, or none when TMDB couldn't be read.
pub async fn apply_vod(
    tmdb: &Tmdb,
    mut channel: Channel,
    tmdb_id: i64,
    now: Timestamp,
) -> laravel::Result<Option<Value>> {
    let Some(metadata) = tmdb.apply_movie_selection(tmdb_id).await else {
        return Ok(None);
    };
    let selected_tmdb = metadata["tmdb_id"].clone();
    let mut info = bag(&channel.info);
    let mut imdb_id = field(&metadata, "imdb_id").filter(|id| !empty(Some(id))).cloned();
    info.insert("tmdb_id".into(), selected_tmdb.clone());
    if let Some(imdb) = &imdb_id {
        info.insert("imdb_id".into(), imdb.clone());
    }

    let mut group_change: Option<(String, i64)> = None;
    let mut year: Option<String> = None;
    let details = tmdb.movie_details(tmdb_id).await;
    if let Some(details) = &details {
        let detail = |name: &str| field(details, name).filter(|value| !empty(Some(value))).cloned();
        if let Some(imdb) = detail("imdb_id")
            && imdb_id.is_none()
        {
            info.insert("imdb_id".into(), imdb.clone());
            imdb_id = Some(imdb);
        }
        if let Some(poster) = detail("poster_url") {
            info.insert("cover_big".into(), poster);
        }
        if let Some(overview) = detail("overview") {
            info.insert("plot".into(), overview);
        }
        if let Some(genres) = detail("genres")
            && (empty(info.get("genre")) || info.get("genre") == Some(&json!("Uncategorized")))
        {
            info.insert("genre".into(), genres.clone());
            if let Some(primary) = primary_genre(&genres)
                && (channel.group.as_deref() == Some("Uncategorized")
                    || channel.group_internal.as_deref() == Some("Uncategorized"))
            {
                let group_id = vod_group(channel.playlist_id, channel.user_id, &primary, now).await?;
                group_change = Some((primary, group_id));
            }
        }
        if let Some(date) = detail("release_date") {
            info.insert("release_date".into(), date.clone());
            if blank(channel.year.as_deref()) {
                let date = text(&date);
                year = Some(String::from_utf8_lossy(&date.as_bytes()[..date.len().min(4)]).into_owned());
            }
        }
        if let Some(vote) = detail("vote_average") {
            info.insert("rating".into(), vote);
            info.insert(
                "vote_count".into(),
                field(details, "vote_count").cloned().unwrap_or(Value::Null),
            );
        }
        if let Some(backdrop) = detail("backdrop_url") {
            info.insert("backdrop_path".into(), json!([backdrop]));
        }
        if let Some(logo) = detail("logo_url") {
            info.insert("clearlogo".into(), logo);
        }
        if let Some(cast) = detail("cast") {
            info.insert("cast".into(), joined(&cast));
        }
        if let Some(cast_list) = detail("cast_list") {
            info.insert("cast_list".into(), cast_list);
        }
        info.insert(
            "related_tmdb".into(),
            field(details, "recommendations").cloned().unwrap_or_else(|| json!([])),
        );
        if let Some(director) = detail("director") {
            info.insert("director".into(), joined(&director));
        }
        if let Some(trailer) = detail("youtube_trailer") {
            info.insert("youtube_trailer".into(), trailer);
        }
        if let Some(certification) = detail("certification") {
            info.insert("mpaa_rating".into(), certification);
        }
        info.insert(
            "tmdb_certification".into(),
            field(details, "certification").cloned().unwrap_or(Value::Null),
        );
        let studios = detail("studios")
            .or_else(|| at(&info, "studios").cloned())
            .unwrap_or_else(|| json!([]));
        info.insert("studios".into(), studios);
        if let Some(runtime) = detail("runtime")
            && empty(info.get("duration_secs"))
        {
            let minutes = int_cast(&runtime);
            let seconds = minutes * 60;
            info.insert("duration_secs".into(), json!(seconds));
            info.insert("duration".into(), json!(gmdate_time(seconds)));
            info.insert("episode_run_time".into(), json!(minutes));
        }
    }

    let cover = at(&info, "cover_big").filter(|value| !empty(Some(value))).map(text);
    let logo = cover.clone().filter(|_| blank(channel.logo.as_deref()));
    let logo_internal = cover.filter(|_| blank(channel.logo_internal.as_deref()));
    let title = details
        .as_ref()
        .and_then(|details| field(details, "title"))
        .or_else(|| field(&metadata, "title"))
        .cloned()
        .unwrap_or(Value::Null);
    let title_custom = Some(text(&title)).filter(|title| !strings::falsy(title));

    // ChannelObserver::saving(): a channel never joins a merged group
    if let Some((_, group_id)) = &group_change
        && channel.group_id != Some(*group_id)
        && Group::query()
            .filter(Group::id.eq(*group_id))
            .value(Group::is_merged)
            .await?
            .unwrap_or(false)
    {
        return Err(laravel::abort_with(500, "Server Error"));
    }

    let name = title_custom
        .clone()
        .or_else(|| channel.title_custom.clone())
        .filter(|name| !strings::falsy(name))
        .or_else(|| channel.title.clone().filter(|name| !strings::falsy(name)))
        .or_else(|| channel.name.clone());
    let mut update = channel
        .update()
        .tmdb_id(Some(text(&selected_tmdb)))
        .info(Some(Value::Object(info)))
        .last_metadata_fetch(Some(now));
    if let Some(imdb) = imdb_id {
        update = update.imdb_id(Some(text(&imdb)));
    }
    if let Some((group, group_id)) = group_change {
        update = update
            .group(Some(group.clone()))
            .group_internal(Some(group))
            .group_id(Some(group_id));
    }
    if let Some(year) = year {
        update = update.year(Some(year));
    }
    if let Some(logo) = logo {
        update = update.logo(Some(logo));
    }
    if let Some(logo) = logo_internal {
        update = update.logo_internal(Some(logo));
    }
    if let Some(title) = title_custom {
        update = update.title_custom(Some(title));
    }
    update.updated_at(Some(now)).await?;
    tracing::info!(tmdb_id, "Manual TMDB search: Applied full metadata to VOD");

    Ok(Some(
        json!({ "applied": true, "name": name, "title": title, "tmdb_id": selected_tmdb }),
    ))
}

/// `applySeriesMetadata()`: the action's answer, or none when TMDB couldn't be read.
pub async fn apply_series(
    tmdb: &Tmdb,
    mut series: Series,
    tmdb_id: i64,
    now: Timestamp,
) -> laravel::Result<Option<Value>> {
    let Some(selection) = tmdb.apply_tv_series_selection(tmdb_id).await else {
        return Ok(None);
    };
    let selected_tmdb = selection["tmdb_id"].clone();
    let picked = |name: &str| field(&selection, name).filter(|value| !empty(Some(value))).cloned();
    let mut tvdb_id = picked("tvdb_id");
    let mut imdb_id = picked("imdb_id");
    let mut metadata: Map<String, Value> = bag(&series.metadata);
    metadata.insert("tmdb_id".into(), selected_tmdb.clone());
    if let Some(tvdb) = &tvdb_id {
        metadata.insert("tvdb_id".into(), tvdb.clone());
    }
    if let Some(imdb) = &imdb_id {
        metadata.insert("imdb_id".into(), imdb.clone());
    }

    let mut columns = Columns::default();
    let details = tmdb.tv_details(tmdb_id).await;
    if let Some(details) = &details {
        let detail = |name: &str| field(details, name).filter(|value| !empty(Some(value))).cloned();
        if let Some(tvdb) = detail("tvdb_id")
            && tvdb_id.is_none()
        {
            metadata.insert("tvdb_id".into(), tvdb.clone());
            tvdb_id = Some(tvdb);
        }
        if let Some(imdb) = detail("imdb_id")
            && imdb_id.is_none()
        {
            metadata.insert("imdb_id".into(), imdb.clone());
            imdb_id = Some(imdb);
        }
        columns.cover = detail("poster_url").map(|poster| text(&poster));
        columns.plot = detail("overview").map(|overview| text(&overview));
        if let Some(genres) = detail("genres")
            && (blank(series.genre.as_deref()) || series.genre.as_deref() == Some("Uncategorized"))
        {
            columns.genre = Some(text(&genres));
            if let Some(primary) = primary_genre(&genres) {
                let current = match series.category_id {
                    Some(id) if id != 0 => Category::query().filter(Category::id.eq(id)).first().await?,
                    _ => None,
                };
                if current.is_none_or(|current| current.name.as_deref() == Some("Uncategorized")) {
                    columns.category_id = Some(category(series.playlist_id, series.user_id, &primary, now).await?);
                }
            }
        }
        if let Some(date) = detail("first_air_date")
            && blank(series.release_date.as_deref())
        {
            columns.release_date = Some(text(&date));
        }
        if let Some(vote) = detail("vote_average")
            && blank(series.rating.as_deref())
        {
            columns.rating = Some(text(&vote));
            metadata.insert(
                "vote_count".into(),
                field(details, "vote_count").cloned().unwrap_or(Value::Null),
            );
        }
        // A list in the array-cast column (PHP stored the JSON text of one, as a string)
        columns.backdrop_path = detail("backdrop_url").map(|backdrop| json!([backdrop]));
        if let Some(logo) = detail("logo_url") {
            metadata.insert("clearlogo".into(), logo);
        }
        columns.cast = detail("cast").map(|cast| text(&joined(&cast)));
        if let Some(cast_list) = detail("cast_list") {
            metadata.insert("cast_list".into(), cast_list);
        }
        metadata.insert(
            "content_rating".into(),
            field(details, "certification").cloned().unwrap_or(Value::Null),
        );
        let networks = detail("networks")
            .or_else(|| at(&metadata, "networks").cloned())
            .unwrap_or_else(|| json!([]));
        metadata.insert("networks".into(), networks);
        metadata.insert(
            "related_tmdb".into(),
            field(details, "recommendations").cloned().unwrap_or_else(|| json!([])),
        );
        columns.director = detail("director").map(|director| text(&joined(&director)));
        columns.youtube_trailer = detail("youtube_trailer").map(|trailer| text(&trailer));
    }

    let title = details
        .as_ref()
        .and_then(|details| field(details, "name"))
        .or_else(|| field(&selection, "name"))
        .cloned()
        .unwrap_or(Value::Null);
    let new_name = Some(text(&title)).filter(|name| !strings::falsy(name));
    let name = new_name.clone().or_else(|| series.name.clone());

    let mut update = series
        .update()
        .tmdb_id(Some(text(&selected_tmdb)))
        .last_metadata_fetch(Some(now))
        .metadata(Some(Value::Object(metadata)));
    if let Some(tvdb) = tvdb_id {
        update = update.tvdb_id(Some(text(&tvdb)));
    }
    if let Some(imdb) = imdb_id {
        update = update.imdb_id(Some(text(&imdb)));
    }
    if let Some(cover) = columns.cover {
        update = update.cover(Some(cover));
    }
    if let Some(plot) = columns.plot {
        update = update.plot(Some(plot));
    }
    if let Some(genre) = columns.genre {
        update = update.genre(Some(genre));
    }
    if let Some(category_id) = columns.category_id {
        update = update
            .category_id(Some(category_id))
            .source_category_id(Some(category_id as i32));
    }
    if let Some(date) = columns.release_date {
        update = update.release_date(Some(date));
    }
    if let Some(rating) = columns.rating {
        update = update.rating(Some(rating));
    }
    if let Some(backdrop) = columns.backdrop_path {
        update = update.backdrop_path(Some(backdrop));
    }
    if let Some(cast) = columns.cast {
        update = update.cast(Some(cast));
    }
    if let Some(director) = columns.director {
        update = update.director(Some(director));
    }
    if let Some(trailer) = columns.youtube_trailer {
        update = update.youtube_trailer(Some(trailer));
    }
    if let Some(name) = new_name {
        update = update.name(Some(name));
    }
    update.updated_at(Some(now)).await?;
    tracing::info!(tmdb_id, "Manual TMDB search: Applied full metadata to series");

    Ok(Some(
        json!({ "applied": true, "name": name, "title": title, "tmdb_id": selected_tmdb }),
    ))
}

/// The series columns a pick fills from TMDB's details.
#[derive(Default)]
struct Columns {
    cover: Option<String>,
    plot: Option<String>,
    genre: Option<String>,
    category_id: Option<i64>,
    release_date: Option<String>,
    rating: Option<String>,
    backdrop_path: Option<Value>,
    cast: Option<String>,
    director: Option<String>,
    youtube_trailer: Option<String>,
}
