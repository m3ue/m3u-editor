//! A series' edit page (`EditSeries`, over `SeriesResource::getForm()`): the details, the
//! stream file settings and the failover series, with the header's metadata, .strm, episode
//! and delete actions. The create page is the Import Series wizard, which comes later.

use std::collections::{BTreeMap, HashSet};

use laravel::auth::Authenticated;
use laravel::db::{self, Values};
use laravel::model::create;
use laravel::prelude::*;
use laravel::validation::{Sometimes, invalid};
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use super::actions::process_series;
use super::{PATH, find};
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::http::handlers::ui::resource::{
    Action, Choice, Field, Form, FormSection, FormTab, Icon, Method, Table, TableQuery, toast,
};
use crate::models::{Category, Episode, Playlist, Series, SeriesFailover, StreamFileSetting, User};
use crate::playlist::series_merge::{link_episodes_for_series, unlink_episodes};
use crate::support::settings::GeneralSettings;
use laravel::lang;

/// A series' edit page.
#[derive(Page)]
#[page("series/Edit")]
pub struct Edit {
    title: String,
    actions: Vec<Action>,
    form: Form,
    /// The episodes (`EpisodesRelationManager`), named `table` as the table reloads it.
    table: Table,
}

/// The header's menu (`EditSeries::getHeaderActions()`), with Cache seasons while caching is
/// on and the series has episodes to cache.
async fn header_actions(series: &Series) -> laravel::Result<Vec<Action>> {
    let one = format!("{PATH}/{}", series.id);
    let mut actions = vec![Action::visit("view", "View Series", one.clone()).icon(Icon::Eye)];
    actions.extend(super::actions::cache_seasons_header(series).await?);
    actions.push(
        Action::group(
            "actions",
            "Actions",
            vec![
                Action::post("process", "Fetch Provider Metadata", format!("{one}/fetch-metadata"))
                    .icon(Icon::Download)
                    .confirm(
                        "Fetch Provider Metadata",
                        Some("Process series now? This will fetch all episodes and seasons for this series."),
                        "Yes, process now",
                    ),
                Action::post("sync", "Sync Series .strm files", format!("{one}/sync-strm"))
                    .icon(Icon::FileDown)
                    .confirm(
                        "Sync Series .strm files",
                        Some("Sync series .strm files now? This will generate .strm files for this series at the path set for this series."),
                        "Yes, sync now",
                    ),
                Action::post("enable", "Enable all episodes", format!("{one}/enable-episodes"))
                    .icon(Icon::CircleCheck)
                    .confirm(
                        "Enable all episodes",
                        Some("Enable the series episodes now?"),
                        "Yes, enable now",
                    ),
                Action::post("disable", "Disable all episodes", format!("{one}/disable-episodes"))
                    .icon(Icon::CircleX)
                    .confirm(
                        "Disable all episodes",
                        Some("Disable the series episodes now?"),
                        "Yes, disable now",
                    ),
                Action::delete("delete", "Delete", format!("{one}?to=index")).confirm(
                    "Delete",
                    Some("Are you sure you want to delete this series? This will delete all episodes and seasons for this series. This action cannot be undone."),
                    "Yes, delete series",
                ),
            ],
        )
        .icon(Icon::Ellipsis),
    );
    Ok(actions)
}

/// The edit page, with the series' episodes below the form.
pub async fn edit(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<TableQuery>,
    request: Request,
) -> laravel::Result<Response> {
    let series = find(&user, id).await?;
    let root_url = crate::http::base_url::root_url(&request);
    Ok(Edit {
        title: series.name.clone().unwrap_or_default(),
        actions: header_actions(&series).await?,
        form: form(&user, &series).await?,
        table: super::episodes::table(&user, &series, &query, &root_url).await?,
    }
    .render()
    .into_response())
}

/// "Series name [Playlist name]" (`failoverSeriesOptions()`).
async fn failover_label(series: &Series) -> laravel::Result<String> {
    let playlist = match series.playlist_id {
        Some(id) => Playlist::query().find(id).await?.map(|playlist| playlist.name),
        None => None,
    };
    Ok(format!(
        "{} [{}]",
        series.name.as_deref().unwrap_or_default(),
        playlist.unwrap_or_else(|| lang::get!("Unknown"))
    ))
}

/// The release date as the date picker shows it (`formatStateUsing()`): its first
/// `YYYY-MM-DD`, else the date it parses as.
fn release_date(value: Option<&str>) -> Option<String> {
    let value = value?.trim();
    let bytes = value.as_bytes();
    let first = (0..bytes.len().saturating_sub(9)).find_map(|start| {
        let candidate = value.get(start..start + 10)?;
        let digits = |range: std::ops::Range<usize>| candidate[range].bytes().all(|byte| byte.is_ascii_digit());
        (digits(0..4) && &candidate[4..5] == "-" && digits(5..7) && &candidate[7..8] == "-" && digits(8..10))
            .then(|| candidate.to_owned())
    });
    first.or_else(|| parse_date(value))
}

/// A date Carbon would parse, as `YYYY-MM-DD` (the date picker's `dehydrateStateUsing()`).
fn parse_date(value: &str) -> Option<String> {
    let value = value.trim();
    if let Ok(date) = chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        return Some(date.format("%Y-%m-%d").to_string());
    }
    for format in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S"] {
        if let Ok(datetime) = chrono::NaiveDateTime::parse_from_str(value, format) {
            return Some(datetime.format("%Y-%m-%d").to_string());
        }
    }
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|datetime| datetime.format("%Y-%m-%d").to_string())
}

/// The stored backdrop images: a list of URLs.
fn backdrops(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .map(crate::support::json::to_string)
            .filter(|item| !item.trim().is_empty())
            .collect(),
        Some(Value::String(item)) if !item.trim().is_empty() => vec![item.clone()],
        _ => Vec::new(),
    }
}

/// The form, filled with the series' values.
async fn form(user: &User, series: &Series) -> laravel::Result<Form> {
    let path = format!("{PATH}/{}", series.id);
    let mut category_labels = BTreeMap::new();
    if let Some(id) = series.category_id
        && let Some(category) = Category::query().find(id).await?
    {
        category_labels.insert(id.to_string(), category.name.unwrap_or_default());
    }

    let location = Field::text("sync_location", "Location Override")
        .placeholder("/Series")
        .help("Override the sync location from the profile. Leave empty to use profile location.");
    let mut sections = vec![
        FormSection::new(
            Some("Series Details"),
            vec![
                Field::text("name", "Name"),
                Field::toggle("enabled", "Enabled"),
                Field::search_select(
                    "category_id",
                    "Category",
                    format!("{path}/move-targets"),
                    &[],
                    category_labels,
                )
                .single(),
                Field::text("cover", "Cover").asset_picker(),
                Field::textarea("plot", "Plot").column_span_full(),
                Field::text("genre", "Genre"),
                Field::date("release_date", "Release Date"),
                Field::text("rating", "Rating"),
                Field::number("rating_5based", "Rating (5 based)", None, None),
                Field::textarea("cast", "Cast").column_span_full(),
                Field::text("director", "Director"),
                Field::text("youtube_trailer", "YouTube Trailer ID"),
                Field::list("backdrop_path", "Backdrop path", "Add backdrop image", None).column_span_full(),
            ],
        )
        .description("Edit or add the series details")
        .columns(2),
        FormSection::new(
            Some("Stream file settings"),
            vec![
                Field::select(
                    "stream_file_setting_id",
                    "Stream File Setting Profile",
                    StreamFileSetting::choices(user.id, "series").await?,
                )
                .help("Select a Stream File Setting profile to override global/category settings for this series. Leave empty to use category or global settings."),
            ]
            .into_iter()
            .chain(user.has_permission("use_stream_file_sync").then_some(location))
            .collect(),
        )
        .description("Override global .strm file generation settings for this series."),
    ];

    // Failover Series, which an AIOStreams series manages itself from its ranked candidates
    let mut failover_ids = Vec::new();
    let mut failover_labels = BTreeMap::new();
    let aio = series.aio_integration_id.is_some();
    if !aio {
        for link in SeriesFailover::query()
            .filter(SeriesFailover::series_id.eq(series.id))
            .order_by(SeriesFailover::sort.asc())
            .get()
            .await?
        {
            let id = link.series_failover_id.to_string();
            if let Some(failover) = Series::query().find(link.series_failover_id).await? {
                failover_labels.insert(id.clone(), failover_label(&failover).await?);
            }
            failover_ids.push(id);
        }
        sections.push(
            FormSection::new(
                Some("Failover Series"),
                vec![
                    Field::search_select(
                        "failovers",
                        "Failover Series",
                        format!("{path}/failover-series"),
                        &["failovers"],
                        failover_labels,
                    )
                    .reorderable()
                    .column_span_full()
                    .placeholder("Add failover series"),
                ],
            )
            .description("The same series in other sources, tried in order when an episode fails. Episodes are linked by TMDB ID, or by season and episode number."),
        );
    }

    let mut values = BTreeMap::from([
        ("name".to_owned(), json!(series.name)),
        ("enabled".to_owned(), json!(series.enabled.unwrap_or(false))),
        (
            "category_id".to_owned(),
            json!(series.category_id.map(|id| vec![id.to_string()]).unwrap_or_default()),
        ),
        ("cover".to_owned(), json!(series.cover)),
        ("plot".to_owned(), json!(series.plot)),
        ("genre".to_owned(), json!(series.genre)),
        (
            "release_date".to_owned(),
            json!(release_date(series.release_date.as_deref())),
        ),
        ("rating".to_owned(), json!(series.rating)),
        // `rating_5based` casts to an integer
        (
            "rating_5based".to_owned(),
            json!(series.rating_5based.map(|rating| rating.trunc() as i64)),
        ),
        ("cast".to_owned(), json!(series.cast)),
        ("director".to_owned(), json!(series.director)),
        ("youtube_trailer".to_owned(), json!(series.youtube_trailer)),
        (
            "backdrop_path".to_owned(),
            json!(backdrops(series.backdrop_path.as_ref())),
        ),
        (
            "stream_file_setting_id".to_owned(),
            json!(series.stream_file_setting_id.map(|id| id.to_string())),
        ),
        ("sync_location".to_owned(), json!(series.sync_location)),
    ]);
    if !aio {
        values.insert("failovers".to_owned(), json!(failover_ids));
    }
    Ok(Form {
        url: path,
        method: Method::Put,
        tabs: vec![FormTab::new("general", "General", sections)],
        values,
        submit_label: "Save changes".to_owned(),
    }
    .rules_from::<SeriesForm>())
}

/// The form's fields, each sent only while it's drawn.
#[laravel::input]
#[validate(anyone)]
pub struct SeriesForm {
    #[validate(required, max_length(255), label = "Name")]
    name: Sometimes<Option<String>>,
    enabled: Sometimes<bool>,
    category_id: Sometimes<Vec<String>>,
    #[validate(max_length(255), label = "Cover")]
    cover: Sometimes<Option<String>>,
    plot: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "Genre")]
    genre: Sometimes<Option<String>>,
    release_date: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "Rating")]
    rating: Sometimes<Option<String>>,
    rating_5based: Sometimes<Option<f64>>,
    cast: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "Director")]
    director: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "YouTube Trailer ID")]
    youtube_trailer: Sometimes<Option<String>>,
    backdrop_path: Sometimes<Vec<String>>,
    stream_file_setting_id: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "Location Override")]
    sync_location: Sometimes<Option<String>>,
    failovers: Sometimes<Vec<String>>,
}

/// The columns a save changes.
#[derive(Default)]
struct Changes {
    values: Values,
    dirty: bool,
}

impl Changes {
    fn set<T: PartialEq + db::IntoExpr>(&mut self, column: &'static str, value: T, current: T) {
        if value != current {
            self.values = std::mem::take(&mut self.values).set(column, value);
            self.dirty = true;
        }
    }
}

fn blank(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}

fn id_of(value: Option<String>) -> Option<i64> {
    value.and_then(|value| value.trim().parse().ok())
}

/// Save the edit, then sync the failover series in their order.
pub async fn update(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<SeriesForm>,
) -> laravel::Result<Redirect> {
    let series = find(&user, id).await?;
    let mut changes = Changes::default();

    if let Sometimes::Present(name) = input.name {
        changes.set("name", blank(name), series.name.clone());
    }
    if let Sometimes::Present(enabled) = input.enabled {
        changes.set("enabled", enabled, series.enabled.unwrap_or(false));
    }
    if let Sometimes::Present(category) = input.category_id {
        let category = id_of(category.into_iter().next());
        // `assignableTarget()`: one of the user's categories on the series' playlist, not merged
        if let Some(id) = category
            && !Category::query()
                .filter(Category::id.eq(id))
                .filter(Category::user_id.eq(user.id))
                .filter(Category::playlist_id.eq(series.playlist_id))
                .filter(Category::is_merged.eq(false))
                .exists()
                .await?
        {
            invalid!(category_id => lang::get!("The selected :attribute is invalid.", attribute = lang::get!("Category")));
        }
        changes.set("category_id", category, series.category_id);
    }
    for (column, value, current) in [
        ("cover", input.cover, &series.cover),
        ("plot", input.plot, &series.plot),
        ("genre", input.genre, &series.genre),
        ("rating", input.rating, &series.rating),
        ("cast", input.cast, &series.cast),
        ("director", input.director, &series.director),
        ("youtube_trailer", input.youtube_trailer, &series.youtube_trailer),
    ] {
        if let Sometimes::Present(value) = value {
            changes.set(column, blank(value), current.clone());
        }
    }
    if let Sometimes::Present(date) = input.release_date {
        let date = blank(date).and_then(|date| parse_date(&date));
        // Unchanged while it still shows as the stored value
        if date != release_date(series.release_date.as_deref()) {
            changes.set("release_date", date, series.release_date.clone());
        }
    }
    if let Sometimes::Present(rating) = input.rating_5based {
        let shown = series.rating_5based.map(f64::trunc);
        if rating != shown {
            changes.set("rating_5based", rating, series.rating_5based);
        }
    }
    if let Sometimes::Present(images) = input.backdrop_path {
        let images: Vec<String> = images.into_iter().filter(|image| !image.trim().is_empty()).collect();
        if images != backdrops(series.backdrop_path.as_ref()) {
            changes.set("backdrop_path", Some(json!(images)), series.backdrop_path.clone());
        }
    }
    if let Sometimes::Present(setting) = input.stream_file_setting_id {
        let setting = id_of(setting);
        if let Some(id) = setting
            && !StreamFileSetting::owned_by(id, user.id, "series").await?
        {
            invalid!(stream_file_setting_id => lang::get!("The selected :attribute is invalid.", attribute = lang::get!("Stream File Setting Profile")));
        }
        changes.set("stream_file_setting_id", setting, series.stream_file_setting_id);
    }
    if let Sometimes::Present(location) = input.sync_location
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
        changes.set("sync_location", location, series.sync_location.clone());
    }
    let mut failovers = None;
    if series.aio_integration_id.is_none()
        && let Sometimes::Present(picked) = input.failovers
    {
        // `distinct()`, and the user's own series other than this one
        let ids: Vec<i64> = picked.into_iter().filter_map(|id| id.parse().ok()).collect();
        let mut seen = HashSet::new();
        if ids.iter().any(|id| !seen.insert(*id)) {
            invalid!(failovers => lang::get!("The :attribute field has a duplicate value.", attribute = lang::get!("Failover Series")));
        }
        let owned = Series::query()
            .filter(Series::user_id.eq(user.id))
            .filter(Series::id.ne(series.id))
            .filter(Series::id.is_in(ids.clone()))
            .count()
            .await?;
        if owned != ids.len() as u64 {
            invalid!(failovers => lang::get!("The selected :attribute is invalid.", attribute = lang::get!("Failover Series")));
        }
        failovers = Some(ids);
    }

    if changes.dirty {
        Series::query()
            .filter(Series::id.eq(series.id))
            .update_values(changes.values.set("updated_at", fresh_timestamp().await?))
            .await?;
    }
    if let Some(ids) = failovers {
        sync_failovers(&user, &series, &ids).await?;
    }
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

/// The failover series in their order (the repeater's `orderColumn('sort')`), replacing the
/// old ones, then `SeriesFailover`'s hooks: the episode links of a removed series go, and the
/// episodes are linked again when a link was added or moved.
async fn sync_failovers(user: &User, series: &Series, ids: &[i64]) -> laravel::Result<()> {
    let now = fresh_timestamp().await?;
    let existing = SeriesFailover::query()
        .filter(SeriesFailover::series_id.eq(series.id))
        .get()
        .await?;
    let removed: Vec<&SeriesFailover> = existing
        .iter()
        .filter(|link| !ids.contains(&link.series_failover_id))
        .collect();
    if !removed.is_empty() {
        SeriesFailover::query()
            .filter(SeriesFailover::id.is_in(removed.iter().map(|link| link.id).collect::<Vec<_>>()))
            .delete()
            .await?;
        unlink_episodes(
            series.id,
            &removed.iter().map(|link| link.series_failover_id).collect::<Vec<_>>(),
        )
        .await?;
    }
    let mut relink = false;
    for (index, failover_id) in ids.iter().enumerate() {
        let sort = index as i32 + 1;
        match existing.iter().find(|link| link.series_failover_id == *failover_id) {
            Some(link) if link.sort == Some(sort) => {}
            Some(link) => {
                SeriesFailover::query()
                    .filter(SeriesFailover::id.eq(link.id))
                    .update_values(Values::new().set("sort", sort).set("updated_at", now))
                    .await?;
                relink = true;
            }
            None => {
                create!(SeriesFailover {
                    user_id: user.id,
                    series_id: series.id,
                    series_failover_id: *failover_id,
                    sort: Some(sort),
                    created_at: Some(now),
                    updated_at: Some(now),
                })
                .await?;
                relink = true;
            }
        }
    }
    if relink {
        link_episodes_for_series(series, &GeneralSettings::load().await?.timezone()).await?;
    }
    Ok(())
}

/// The failover picker's search (`getSearchResultsUsing()`): the user's other series, less the
/// ones picked, by name.
pub async fn failover_series(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<FailoverSearch>,
) -> laravel::Result<Json<Vec<Choice>>> {
    let series = find(&user, id).await?;
    let picked: Vec<i64> = query.failovers.iter().filter_map(|id| id.parse().ok()).collect();
    let mut search = Series::query()
        .filter(Series::user_id.eq(user.id))
        .filter(Series::id.ne(series.id))
        .limit(50);
    if !picked.is_empty() {
        search = search.filter(Series::id.is_not_in(picked));
    }
    if let Some(term) = query.search.as_deref().map(str::trim).filter(|term| !term.is_empty()) {
        search = search.filter(db::col("name").contains(term));
    }
    let mut choices = Vec::new();
    for candidate in search.get().await? {
        choices.push(Choice::new(
            &candidate.id.to_string(),
            &failover_label(&candidate).await?,
        ));
    }
    Ok(Json(choices))
}

#[laravel::query]
pub struct FailoverSearch {
    search: Option<String>,
    #[serde(default)]
    failovers: Vec<String>,
}

/// "Fetch Provider Metadata" from the edit page (`ProcessSeries::run(['ids' => ...])`), which
/// syncs the .strm files after.
pub async fn fetch_metadata(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let series = find(&user, id).await?;
    process_series(vec![series.id], false, true).await?;
    toast(
        "success",
        "Series is being processed",
        Some(&lang::get!("You will be notified once complete.")),
    )?;
    Ok(Redirect::back())
}

/// `UpdateEpisodes` over the series' episodes.
async fn set_episodes_enabled(series: &Series, enabled: bool) -> laravel::Result<()> {
    Episode::query()
        .filter(Episode::series_id.eq(series.id))
        .update_values(
            Values::new()
                .set("enabled", enabled)
                .set("updated_at", fresh_timestamp().await?),
        )
        .await?;
    Ok(())
}

/// "Enable all episodes".
pub async fn enable_episodes(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let series = find(&user, id).await?;
    set_episodes_enabled(&series, true).await?;
    toast(
        "success",
        "Series episodes enabled",
        Some(&lang::get!("The series episodes have been enabled.")),
    )?;
    Ok(Redirect::back())
}

/// "Disable all episodes".
pub async fn disable_episodes(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let series = find(&user, id).await?;
    set_episodes_enabled(&series, false).await?;
    toast(
        "success",
        "Series episodes disabled",
        Some(&lang::get!("The series episodes have been disabled.")),
    )?;
    Ok(Redirect::back())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_the_first_date_in_a_release_date() {
        assert_eq!(release_date(Some("2019-05-03")).as_deref(), Some("2019-05-03"));
        assert_eq!(
            release_date(Some("Aired 2019-05-03 on TV")).as_deref(),
            Some("2019-05-03")
        );
        assert_eq!(release_date(Some("2019-05-03 12:00:00")).as_deref(), Some("2019-05-03"));
        assert_eq!(release_date(Some("")), None);
        assert_eq!(release_date(None), None);
    }
}
