//! A VOD channel's form (`VodResource::getForm()`): the custom VOD's create page (`ListVod`'s
//! "Create Custom Channel" and `createCustomChannel()`) and the edit page (the table's Edit
//! action), over the Live Channels' form (`channels::form`). Its own sections are here: VOD
//! Settings (the metadata in `info`, as `info_*` fields merged back into it on save, keeping
//! its other keys) and Stream file settings.

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel::validation::{Sometimes, invalid};
use serde_json::{Value, json};

use crate::http::handlers::ui::content::channels::form::{
    self, Changes, ChannelForm, GroupsQuery, Kind, Search, id_of,
};
use crate::http::handlers::ui::resource::{Choice, Field, FormSection};
use crate::models::{Channel, StreamFileSetting, User};
use laravel::lang;

/// How a metadata field is drawn and stored.
#[derive(Clone, Copy)]
enum Input {
    Text,
    Integer,
    /// A text area, across the form when `true`.
    Textarea(bool),
    /// A list of values (`Repeater::simple()`).
    List,
}

/// The `info` keys the form edits: key, label, help, placeholder (a list's add label) and input.
const INFO: &[(&str, &str, &str, &str, Input)] = &[
    (
        "name",
        "Title (Info)",
        "The title from metadata info.",
        "Movie Title",
        Input::Text,
    ),
    (
        "o_name",
        "Original Title",
        "The original title in the source language.",
        "Original Movie Title",
        Input::Text,
    ),
    (
        "release_date",
        "Release Date",
        "The release date of the content.",
        "YYYY-MM-DD",
        Input::Text,
    ),
    (
        "releasedate",
        "Release Date (Alt)",
        "Alternative release date field.",
        "YYYY or YYYY-MM-DD",
        Input::Text,
    ),
    (
        "duration",
        "Duration",
        "Duration in HH:MM:SS format.",
        "01:30:00",
        Input::Text,
    ),
    (
        "duration_secs",
        "Duration (Seconds)",
        "Duration in seconds.",
        "5400",
        Input::Integer,
    ),
    (
        "episode_run_time",
        "Episode Runtime",
        "Episode runtime in minutes.",
        "45",
        Input::Integer,
    ),
    ("bitrate", "Bitrate", "Video bitrate in kbps.", "5000", Input::Integer),
    (
        "genre",
        "Genre",
        "Genre of the content.",
        "Action, Drama, Comedy",
        Input::Text,
    ),
    ("country", "Country", "Country of origin.", "USA, UK, etc.", Input::Text),
    (
        "age",
        "Age Rating",
        "Age rating or classification.",
        "12+, 16+, 18+",
        Input::Text,
    ),
    (
        "mpaa_rating",
        "MPAA Rating",
        "MPAA rating classification.",
        "PG, PG-13, R, NC-17",
        Input::Text,
    ),
    (
        "rating_count_kinopoisk",
        "Kinopoisk Rating Count",
        "Number of ratings on Kinopoisk.",
        "15000",
        Input::Integer,
    ),
    ("tmdb_id", "TMDB ID", "The Movie Database ID.", "123456", Input::Integer),
    (
        "kinopoisk_url",
        "Kinopoisk URL",
        "URL to Kinopoisk page.",
        "https://www.kinopoisk.ru/film/123456/",
        Input::Text,
    ),
    (
        "youtube_trailer",
        "YouTube Trailer",
        "YouTube trailer URL or ID.",
        "https://www.youtube.com/watch?v=abc123",
        Input::Text,
    ),
    (
        "cover_big",
        "Cover Image (Large)",
        "URL to large cover image.",
        "https://example.com/cover.jpg",
        Input::Text,
    ),
    (
        "movie_image",
        "Movie Image",
        "URL to movie poster/image.",
        "https://example.com/poster.jpg",
        Input::Text,
    ),
    (
        "director",
        "Director",
        "Director(s) of the content.",
        "John Doe, Jane Smith",
        Input::Textarea(false),
    ),
    (
        "actors",
        "Actors",
        "Main actors in the content.",
        "Actor 1, Actor 2, Actor 3",
        Input::Textarea(false),
    ),
    (
        "cast",
        "Cast",
        "Full cast information.",
        "Complete cast list",
        Input::Textarea(true),
    ),
    (
        "description",
        "Description",
        "Short description of the content.",
        "Brief description...",
        Input::Textarea(true),
    ),
    (
        "plot",
        "Plot",
        "Detailed plot summary.",
        "Detailed plot summary...",
        Input::Textarea(true),
    ),
    (
        "backdrop_path",
        "Backdrop Images",
        "Add backdrop/poster image URLs for this content.",
        "Add backdrop image",
        Input::List,
    ),
    (
        "subtitles",
        "Subtitles",
        "Add available subtitle languages for this content.",
        "Add subtitle language",
        Input::List,
    ),
];

pub async fn create(user: Authenticated<User>, Query(query): Query<form::CreateQuery>) -> laravel::Result<Response> {
    form::create_page(&user, Kind::Vod, query).await
}

pub async fn edit(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Response> {
    form::edit_page(&user, Kind::Vod, id).await
}

pub async fn store(user: Authenticated<User>, request: Request) -> laravel::Result<Redirect> {
    form::store_kind(&user, Kind::Vod, &request).await
}

pub async fn update(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<ChannelForm>,
) -> laravel::Result<Redirect> {
    form::update_kind(&user, Kind::Vod, id, input).await
}

/// The group select's options: the playlist's VOD groups.
pub async fn groups(user: Authenticated<User>, Query(query): Query<GroupsQuery>) -> laravel::Result<Json<Vec<Choice>>> {
    form::group_choices(&user, Kind::Vod, query).await
}

pub async fn failover_channels(
    user: Authenticated<User>,
    Params(record): Params<String>,
    Query(query): Query<Search>,
) -> laravel::Result<Json<Vec<Choice>>> {
    form::failover_choices(&user, Kind::Vod, &record, query).await
}

/// The VOD's own sections: VOD Settings and Stream file settings.
pub(in crate::http::handlers::ui::content) async fn sections(
    user: &User,
    _channel: Option<&Channel>,
) -> laravel::Result<Vec<FormSection>> {
    let mut settings = vec![
        Field::text("container_extension", "Container Extension")
            .placeholder("mp4")
            .help("The file extension of the VOD container (e.g., mp4, mkv, etc.)."),
        Field::number("year", "Year", None, None)
            .placeholder("2000")
            .help("The year of the VOD content."),
        Field::text("rating", "Rating")
            .placeholder("8.7")
            .help("10 based rating of the VOD content."),
        Field::text("rating_5based", "Rating (5-based)")
            .placeholder("5")
            .help("The rating of the VOD content on a scale of 0 to 5."),
    ];
    for (key, label, help, placeholder, input) in INFO {
        let name = format!("info_{key}");
        settings.push(match input {
            Input::Text => Field::text(&name, label).placeholder(placeholder).help(help),
            Input::Integer => Field::number(&name, label, Some(0), None)
                .placeholder(placeholder)
                .help(help),
            Input::Textarea(full) => {
                let field = Field::textarea(&name, label).placeholder(placeholder).help(help);
                if *full { field.column_span_full() } else { field }
            }
            Input::List => Field::list(&name, label, placeholder, None)
                .column_span_full()
                .help(help),
        });
    }
    let location = Field::text("sync_location", "Location Override")
        .column_span_full()
        .placeholder("/VOD/movies")
        .help("Override the sync location from the profile. Leave empty to use profile location.");
    Ok(vec![
        FormSection::new(Some("VOD Settings"), settings).columns(2),
        FormSection::new(
            Some("Stream file settings"),
            vec![
                Field::select(
                    "stream_file_setting_id",
                    "Stream File Setting Profile",
                    StreamFileSetting::choices(user.id, "vod").await?,
                )
                .column_span_full()
                .help("Select a Stream File Setting profile to override global/group settings for this VOD channel. Leave empty to use group or global settings. Priority: VOD > Group > Global."),
            ]
            .into_iter()
            .chain(user.has_permission("use_stream_file_sync").then_some(location))
            .collect(),
        ),
    ])
}

/// The VOD sections' values: the columns, and the metadata from `info`.
pub(in crate::http::handlers::ui::content) fn values(channel: Option<&Channel>) -> Vec<(String, Value)> {
    let Some(channel) = channel else {
        return INFO
            .iter()
            .filter(|(.., input)| matches!(input, Input::List))
            .map(|(key, ..)| (format!("info_{key}"), json!([])))
            .collect();
    };
    let info = channel.info.as_ref().filter(|info| info.is_object());
    let mut values = vec![
        ("container_extension".to_owned(), json!(channel.container_extension)),
        (
            "year".to_owned(),
            json!(channel.year.as_deref().and_then(|year| year.trim().parse::<i64>().ok())),
        ),
        ("rating".to_owned(), json!(channel.rating)),
        (
            "rating_5based".to_owned(),
            json!(
                channel
                    .rating_5based
                    .map(|rating| crate::support::json::to_string(&json!(rating)))
            ),
        ),
        (
            "stream_file_setting_id".to_owned(),
            json!(channel.stream_file_setting_id.map(|id| id.to_string())),
        ),
        ("sync_location".to_owned(), json!(channel.sync_location)),
    ];
    for (key, _, _, _, input) in INFO {
        let value = info.and_then(|info| info.get(*key)).filter(|value| !value.is_null());
        let value = match input {
            Input::List => json!(
                value
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .map(crate::support::json::to_string)
                            .filter(|item| !item.trim().is_empty())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            ),
            Input::Integer => json!(value.and_then(|value| {
                value
                    .as_i64()
                    .or_else(|| value.as_str().and_then(|value| value.trim().parse().ok()))
            })),
            Input::Text | Input::Textarea(_) => json!(value.map(crate::support::json::to_string)),
        };
        values.push((format!("info_{key}"), value));
    }
    values
}

fn blank(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}

/// A decimal rating within its range (`numeric`, `min`, `max`).
fn rating(field: &str, label: &str, value: &str, max: f64) -> laravel::Result<f64> {
    let attribute = lang::get!(label);
    let Ok(rating) = value.trim().parse::<f64>() else {
        invalid!(field => lang::get!("The :attribute field must be a number.", attribute = attribute));
    };
    if rating < 0.0 && field == "rating_5based" {
        invalid!(field => lang::get!("The :attribute field must be at least :min.", attribute = attribute, min = "0"));
    }
    if rating > max {
        let max = max.to_string();
        invalid!(field => lang::get!("The :attribute field must not be greater than :max.", attribute = attribute, max = max));
    }
    Ok(rating)
}

/// The VOD sections' values as the columns that change.
pub(in crate::http::handlers::ui::content) async fn prepare(
    user: &User,
    channel: Option<&Channel>,
    input: &mut ChannelForm,
    changes: &mut Changes,
) -> laravel::Result<()> {
    let current = |read: fn(&Channel) -> Option<String>| channel.and_then(read);
    if let Sometimes::Present(extension) = std::mem::replace(&mut input.container_extension, Sometimes::Missing) {
        changes.set(
            "container_extension",
            blank(extension),
            current(|channel| channel.container_extension.clone()),
        );
    }
    if let Sometimes::Present(year) = std::mem::replace(&mut input.year, Sometimes::Missing) {
        changes.set(
            "year",
            year.map(|year| year.to_string()),
            current(|channel| channel.year.clone()),
        );
    }
    if let Sometimes::Present(value) = std::mem::replace(&mut input.rating, Sometimes::Missing) {
        let value = blank(value);
        if let Some(value) = value.as_deref() {
            rating("rating", "Rating", value, 10.0)?;
        }
        changes.set(
            "rating",
            value.map(|value| value.trim().to_owned()),
            current(|channel| channel.rating.clone()),
        );
    }
    if let Sometimes::Present(value) = std::mem::replace(&mut input.rating_5based, Sometimes::Missing) {
        let value = match blank(value) {
            Some(value) => Some(rating("rating_5based", "Rating (5-based)", &value, 5.0)?),
            None => None,
        };
        changes.set(
            "rating_5based",
            value,
            channel.and_then(|channel| channel.rating_5based),
        );
    }
    if let Sometimes::Present(setting) = std::mem::replace(&mut input.stream_file_setting_id, Sometimes::Missing) {
        let setting = id_of(setting);
        if let Some(id) = setting
            && !StreamFileSetting::owned_by(id, user.id, "vod").await?
        {
            invalid!(stream_file_setting_id => lang::get!("The selected :attribute is invalid.", attribute = lang::get!("Stream File Setting Profile")));
        }
        changes.set(
            "stream_file_setting_id",
            setting,
            channel.and_then(|channel| channel.stream_file_setting_id),
        );
    }
    if let Sometimes::Present(location) = std::mem::replace(&mut input.sync_location, Sometimes::Missing)
        && user.has_permission("use_stream_file_sync")
    {
        let location = blank(location);
        // `CheckIfUrlOrLocalPath(localOnly: true, isDirectory: true)`
        if let Some(location) = location.as_deref() {
            if location.starts_with("http") {
                invalid!(sync_location => "Must be a valid local file path");
            }
            if !std::path::Path::new(location).is_dir() {
                invalid!(sync_location => "Must be a valid directory path, unable to locate directory at the provided path.");
            }
        }
        changes.set(
            "sync_location",
            location,
            current(|channel| channel.sync_location.clone()),
        );
    }

    // The metadata, merged into the stored `info`
    let current_info = channel.and_then(|channel| channel.info.clone());
    let mut info = current_info
        .clone()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let mut touched = false;
    for (key, value) in info_inputs(input) {
        info[key] = value;
        touched = true;
    }
    if touched {
        changes.set("info", Some(info), current_info);
    }
    Ok(())
}

/// The sent metadata fields, as the values `info` stores: empty text is null, and a list keeps
/// its filled items.
fn info_inputs(input: &mut ChannelForm) -> Vec<(&'static str, Value)> {
    fn text(field: &mut Sometimes<Option<String>>) -> Option<Value> {
        match std::mem::replace(field, Sometimes::Missing) {
            Sometimes::Present(value) => Some(blank(value).map_or(Value::Null, Value::String)),
            Sometimes::Missing => None,
        }
    }
    fn integer(field: &mut Sometimes<Option<i64>>) -> Option<Value> {
        match std::mem::replace(field, Sometimes::Missing) {
            Sometimes::Present(value) => Some(json!(value)),
            Sometimes::Missing => None,
        }
    }
    fn list(field: &mut Sometimes<Vec<String>>) -> Option<Value> {
        match std::mem::replace(field, Sometimes::Missing) {
            Sometimes::Present(items) => Some(json!(
                items
                    .into_iter()
                    .filter(|item| !item.trim().is_empty())
                    .collect::<Vec<_>>()
            )),
            Sometimes::Missing => None,
        }
    }
    [
        ("name", text(&mut input.info_name)),
        ("o_name", text(&mut input.info_o_name)),
        ("release_date", text(&mut input.info_release_date)),
        ("releasedate", text(&mut input.info_releasedate)),
        ("duration", text(&mut input.info_duration)),
        ("duration_secs", integer(&mut input.info_duration_secs)),
        ("episode_run_time", integer(&mut input.info_episode_run_time)),
        ("bitrate", integer(&mut input.info_bitrate)),
        ("genre", text(&mut input.info_genre)),
        ("country", text(&mut input.info_country)),
        ("age", text(&mut input.info_age)),
        ("mpaa_rating", text(&mut input.info_mpaa_rating)),
        (
            "rating_count_kinopoisk",
            integer(&mut input.info_rating_count_kinopoisk),
        ),
        ("tmdb_id", integer(&mut input.info_tmdb_id)),
        ("kinopoisk_url", text(&mut input.info_kinopoisk_url)),
        ("youtube_trailer", text(&mut input.info_youtube_trailer)),
        ("cover_big", text(&mut input.info_cover_big)),
        ("movie_image", text(&mut input.info_movie_image)),
        ("director", text(&mut input.info_director)),
        ("actors", text(&mut input.info_actors)),
        ("cast", text(&mut input.info_cast)),
        ("description", text(&mut input.info_description)),
        ("plot", text(&mut input.info_plot)),
        ("backdrop_path", list(&mut input.info_backdrop_path)),
        ("subtitles", list(&mut input.info_subtitles)),
    ]
    .into_iter()
    .filter_map(|(key, value)| value.map(|value| (key, value)))
    .collect()
}
