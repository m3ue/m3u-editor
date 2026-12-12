//! A series' episodes, below its edit page (`EpisodesRelationManager`): the table, its enabled
//! and probing switches, and the bulk enable, disable, probing and Probe Streams actions. Play,
//! the details slide-over, AIOStreams rescan and the cache actions come later.

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::time::Timestamp;

use super::actions::probing_started;
use crate::http::handlers::ui::content::channels::actions::probe_items;
use crate::http::handlers::ui::content::channels::limit;
use crate::http::handlers::ui::content::channels::stats_empty;

use crate::http::handlers::ui::resource::list::{Selected, fresh_timestamp, since};
use crate::http::handlers::ui::resource::{self, Action, Column, Icon, Row, Table, TableQuery, Tone, Variant, toast};
use crate::media::logos::Logos;
use crate::models::{Category, Episode, Series, User};
use crate::playlist::output::m3u::Environment;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, lang};

const PATH: &str = "/episodes";

/// The columns sorted as they are.
const SORTABLE: &[&str] = &["season", "episode_num", "probe_enabled", "stream_stats_probed_at"];

/// The user's episodes (the global scope leaves out AIOStreams' failover clones).
fn owned(user: &User) -> db::Builder<Episode> {
    Episode::query()
        .filter(Episode::user_id.eq(user.id))
        .filter(Episode::is_aio_failover_clone.eq(false))
}

/// `info.$key`, as text.
fn info(episode: &Episode, key: &str) -> Option<String> {
    episode
        .info
        .as_ref()
        .and_then(|info| info.get(key))
        .filter(|value| !value.is_null())
        .map(crate::support::json::to_string)
        .filter(|value| !value.is_empty())
}

/// `Str::limit($text, 50)`.
fn limited(text: &str) -> String {
    limit(text, 50)
}

/// The release date as `->date()` shows it ("M j, Y"), with its prefix.
fn released(value: Option<String>) -> Option<String> {
    let value = value?;
    let date = value
        .get(..10)
        .and_then(|date| chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").ok())?;
    Some(format!("Released: {}", date.format("%b %-d, %Y")))
}

/// The table: the series' episodes by season, then number (`defaultGroup('season')`).
pub(in crate::http::handlers::ui::content) async fn table(
    user: &User,
    series: &Series,
    query: &TableQuery,
    root_url: &str,
) -> laravel::Result<Table> {
    let mut records = owned(user)
        .filter(Episode::series_id.eq(series.id))
        .order_by(Episode::season.asc())
        .order_by(Episode::episode_num.asc());
    let mut page_query = query.clone();
    // Its searchable columns: the season and episode numbers, as text, and the category's name
    if let Some(search) = page_query.search() {
        let category = match series.category_id {
            Some(id) => Category::query().find(id).await?.and_then(|category| category.name),
            None => None,
        };
        let category_matches = category.is_some_and(|name| name.to_lowercase().contains(&search.to_lowercase()));
        if !category_matches {
            // Filament searches a number column as text (`LIKE %1%` matches 10), which the
            // builder can't cast
            let pattern = format!("%{search}%");
            let same = pattern.clone();
            records = records.filter(db::raw!(
                "(season::text ILIKE {pattern} OR episode_num::text ILIKE {same})"
            ));
        }
        page_query.search = None;
    }
    let (records, sort, pagination) = resource::paginate(records, &page_query, &[], SORTABLE, "id").await?;

    let settings = GeneralSettings::load().await?;
    let timezone = app_time::timezone(Some(&settings.timezone_name()));
    let now = Timestamp::now();
    let environment = Environment::new(root_url.to_owned(), settings.clone());
    let logos = Logos {
        environment: &environment,
    };
    let category = match series.category_id {
        Some(id) => Category::query().find(id).await?.and_then(|category| category.name),
        None => None,
    };

    let mut rows = Vec::with_capacity(records.len());
    for episode in &records {
        let title = episode.title.clone().unwrap_or_default();
        let plot = episode
            .plot
            .clone()
            .filter(|plot| !plot.is_empty())
            .or_else(|| info(episode, "plot"));
        let mut row = Row::new(episode.id.to_string())
            .cell("cover", logos.episode_logo_url(episode).await?)
            .cell("title", limited(&title))
            .tooltip("title", title)
            .cell("dvr_source", episode.dvr_recording_id.map(|_| lang::get("DVR")))
            .cell("enabled", episode.enabled)
            .cell("plot", plot.as_deref().map(limited))
            .placeholder("plot", lang::get("No description available"))
            .cell("category", category.clone())
            .cell("season", episode.season)
            .cell("episode_num", episode.episode_num)
            .cell("duration", info(episode, "duration"))
            .cell("rating", info(episode, "rating"))
            .cell("release_date", released(info(episode, "release_date")))
            .cell("probe_enabled", episode.probe_enabled);
        if let Some(plot) = plot {
            row = row.tooltip("plot", plot);
        }
        if episode.dvr_recording_id.is_some() {
            row = row.tooltip("dvr_source", lang::get("Added to the library from a DVR recording"));
        }
        if episode.aio_item_id.is_some() {
            row = row.disable("probe_enabled").tooltip(
                "probe_enabled",
                lang::get("AIOStreams-added episodes cannot be probed."),
            );
        }

        // `ProbeStatusColumn`
        let (probe, probe_tooltip) = match episode.stream_stats_probed_at {
            None => ("never", lang::get("Not probed yet")),
            Some(at) if stats_empty(&episode.stream_stats) => (
                "failed",
                format!(
                    "{} ({})",
                    lang::get("Probe ran but returned no stream info"),
                    since(at, now, &timezone)
                ),
            ),
            Some(at) if episode.stream_stats_inferred_from_id.is_some() => (
                "inferred",
                format!(
                    "{} ({})",
                    lang::get("Stream info reused from a probed episode of the same season or series"),
                    since(at, now, &timezone)
                ),
            ),
            Some(at) => ("ok", format!("{} {}", lang::get("Probed"), since(at, now, &timezone))),
        };
        rows.push(
            row.cell("stream_stats_probed_at", probe)
                .tooltip("stream_stats_probed_at", probe_tooltip),
        );
    }

    Ok(Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: columns(),
        rows,
        search: query.search.clone().filter(|search| !search.trim().is_empty()),
        searchable: true,
        sort,
        pagination,
        header_actions: Vec::new(),
        row_actions: Vec::new(),
        bulk_actions: bulk_actions(),
        empty: "No episodes".to_owned(),
        record_action: None,
        poll: None,
        filters: Vec::new(),
    })
}

fn columns() -> Vec<Column> {
    let flags = format!("{PATH}/{{key}}/flags");
    vec![
        Column::image("cover", "Cover"),
        Column::text("title", "Title"),
        Column::badge("dvr_source", "Source").colors(&[("DVR", Tone::Danger)]),
        Column::toggle("enabled", "Enabled", &flags),
        Column::text("plot", "Plot"),
        Column::text("category", "Category").toggleable(),
        Column::text("season", "Season #").sortable(),
        Column::text("episode_num", "Ep #").sortable(),
        Column::badge("duration", "Duration").colors(&[("*", Tone::Primary)]),
        Column::badge("rating", "Rating").colors(&[("*", Tone::Success)]),
        Column::text("release_date", "Release Date"),
        Column::toggle("probe_enabled", "Probe Enabled", &flags)
            .sortable()
            .toggleable(),
        Column::icon(
            "stream_stats_probed_at",
            "Probed",
            &[
                ("ok", Icon::CircleCheck, Tone::Success),
                ("inferred", Icon::Copy, Tone::Info),
                ("failed", Icon::TriangleAlert, Tone::Warning),
                ("never", Icon::CircleX, Tone::Gray),
            ],
        )
        .sortable()
        .toggleable(),
    ]
}

/// The bulk actions (`toolbarActions()`). Cache selected episodes comes later.
fn bulk_actions() -> Vec<Action> {
    let url = |path: &str| format!("{PATH}/{path}");
    vec![Action::group(
        "actions",
        "Actions",
        vec![
            Action::post("enable", "Enable selected", url("enable"))
                .icon(Icon::CircleCheck)
                .confirm(
                    "Enable selected",
                    Some("Enable the selected channel(s) now?"),
                    "Yes, enable now",
                ),
            Action::post("disable", "Disable selected", url("disable"))
                .icon(Icon::CircleX)
                .confirm(
                    "Disable selected",
                    Some("Disable the selected channel(s) now?"),
                    "Yes, disable now",
                ),
            Action::post("enable_probing", "Enable Probing", url("enable-probing"))
                .icon(Icon::Signal)
                .confirm(
                    "Enable Probing",
                    Some("Enable stream probing for the selected episodes. They will be included in stream probing jobs."),
                    "Enable now",
                ),
            Action::post("disable_probing", "Disable Probing", url("disable-probing"))
                .icon(Icon::Signal)
                .variant(Variant::Destructive)
                .confirm(
                    "Disable Probing",
                    Some("Disable stream probing for the selected episodes. They will be excluded from stream probing jobs."),
                    "Disable now",
                ),
            Action::post("probe", "Probe Streams", url("probe"))
                .icon(Icon::Signal)
                .confirm(
                    "Probe Streams",
                    Some("Probe the selected episodes with ffprobe to collect stream metadata (codec, resolution, bitrate, HDR). This data enables Trash Guide naming with stream-stat-based detection."),
                    "Start probing",
                ),
        ],
    )]
}

/// The selected keys that are the user's episodes.
async fn ids(user: &User, keys: &[String]) -> laravel::Result<Vec<i64>> {
    let keys: Vec<i64> = keys.iter().filter_map(|key| key.parse().ok()).collect();
    let mut ids = Vec::with_capacity(keys.len());
    for chunk in keys.chunks(1000) {
        ids.extend(
            owned(user)
                .filter(Episode::id.is_in(chunk.iter().copied()))
                .order_by(Episode::id.asc())
                .pluck(Episode::id)
                .await?,
        );
    }
    Ok(ids)
}

/// `UpdateEpisodes` over the selection: only the episodes that differ change, and probing is
/// never turned on for an AIOStreams one.
async fn update(ids: &[i64], column: &'static str, value: bool) -> laravel::Result<()> {
    let now = fresh_timestamp().await?;
    for chunk in ids.chunks(100) {
        let mut query = Episode::query().filter(Episode::id.is_in(chunk.iter().copied()));
        if column == "probe_enabled" && value {
            query = query.filter(Episode::aio_item_id.is_null());
        } else {
            query = query.filter(col(column).ne(value));
        }
        query
            .update_values(Values::new().set(column, value).set("updated_at", now))
            .await?;
    }
    Ok(())
}

pub async fn enable(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    update(&ids(&user, &input.keys).await?, "enabled", true).await?;
    toast(
        "success",
        "Selected episodes enabled",
        Some(&lang::get("The selected episodes have been enabled.")),
    )?;
    Ok(Redirect::back())
}

pub async fn disable(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    update(&ids(&user, &input.keys).await?, "enabled", false).await?;
    toast(
        "success",
        "Selected episodes disabled",
        Some(&lang::get("The selected episodes have been disabled.")),
    )?;
    Ok(Redirect::back())
}

pub async fn enable_probing(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    update(&ids(&user, &input.keys).await?, "probe_enabled", true).await?;
    toast(
        "success",
        "Stream probing enabled",
        Some(&lang::get("Stream probing has been enabled for the selected episodes.")),
    )?;
    Ok(Redirect::back())
}

pub async fn disable_probing(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    update(&ids(&user, &input.keys).await?, "probe_enabled", false).await?;
    toast(
        "success",
        "Stream probing disabled",
        Some(&lang::get(
            "Stream probing has been disabled for the selected episodes.",
        )),
    )?;
    Ok(Redirect::back())
}

/// `ProbeEpisodes`: the selected episodes, as they are.
pub async fn probe(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let ids = ids(&user, &input.keys).await?;
    if !ids.is_empty() {
        probe_items(&user, Vec::new(), ids).await?;
    }
    probing_started()?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct Flags {
    enabled: Option<bool>,
    probe_enabled: Option<bool>,
}

/// The enabled and probing switches (`ToggleColumn`); probing stays off for an AIOStreams
/// episode, whose switch is disabled.
pub async fn flags(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Flags>,
) -> laravel::Result<Redirect> {
    let episode = owned(&user).filter(Episode::id.eq(id)).first().await?.or_abort(404)?;
    let mut values = Values::new();
    let mut dirty = false;
    if let Some(enabled) = input.enabled
        && enabled != episode.enabled
    {
        values = values.set("enabled", enabled);
        dirty = true;
    }
    if let Some(probe_enabled) = input.probe_enabled
        && probe_enabled != episode.probe_enabled
        && episode.aio_item_id.is_none()
    {
        values = values.set("probe_enabled", probe_enabled);
        dirty = true;
    }
    if dirty {
        Episode::query()
            .filter(Episode::id.eq(episode.id))
            .update_values(values.set("updated_at", fresh_timestamp().await?))
            .await?;
    }
    Ok(Redirect::back())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_the_release_date_as_filament_does() {
        assert_eq!(
            released(Some("2019-05-03".to_owned())).as_deref(),
            Some("Released: May 3, 2019")
        );
        assert_eq!(
            released(Some("2019-05-03 10:00:00".to_owned())).as_deref(),
            Some("Released: May 3, 2019")
        );
        assert_eq!(released(Some("soon".to_owned())), None);
        assert_eq!(released(None), None);
    }
}
