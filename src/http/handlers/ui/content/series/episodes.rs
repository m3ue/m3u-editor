//! A series' episodes, below its edit page (`EpisodesRelationManager`): the table, its enabled
//! and probing switches, the details dialog, an AIOStreams episode's Rescan, Cache Now, and the
//! bulk enable, disable, probing, Probe Streams and cache actions. Play comes with the player.

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::validation::Sometimes;

use super::actions::probing_started;
use crate::http::handlers::ui::content::channels::actions::probe_items;
use crate::http::handlers::ui::content::channels::limit;
use crate::http::handlers::ui::content::channels::stats_empty;

use crate::http::handlers::ui::resource::list::{Selected, fresh_timestamp, since};
use crate::http::handlers::ui::resource::{
    self, Action, Column, Field, Icon, Row, SummaryChip, SummaryFact, Table, TableQuery, Tone, Variant, toast,
};
use crate::jobs::ResolveAioStreamsEpisode;
use crate::jobs::{CacheNow, QueueCachedContentDownloads};
use crate::media::cached_content_dispatch;
use crate::media::logos::Logos;
use crate::models::{Category, Episode, Season, Series, User};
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
pub(super) async fn table(user: &User, series: &Series, query: &TableQuery, root_url: &str) -> laravel::Result<Table> {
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

    let season_ids: Vec<i64> = records.iter().map(|episode| episode.season_id).collect();
    let seasons: std::collections::HashMap<i64, String> = Season::query()
        .filter(Season::id.is_in(season_ids))
        .get()
        .await?
        .into_iter()
        .map(|season| (season.id, season.name))
        .collect();

    let caching = crate::proxy::cached::is_enabled(&settings);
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
        let mut offered = vec!["play", "details"];
        row = row.action(details_action(
            episode,
            series.name.as_deref().unwrap_or_default(),
            seasons.get(&episode.season_id).map(String::as_str),
        ));
        if episode.is_custom
            && episode.aio_item_id.is_some()
            && episode.aio_resolution_status.as_deref() != Some("scheduled")
        {
            offered.push("rescan");
        }
        if caching && cached_content_dispatch::can_cache_episode(episode.playlist_id, episode.url.as_deref()) {
            offered.push("cache_now");
            row = row.action(cache_now_action(&episode_title(episode)));
        }
        row = row.actions(&offered);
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
        row_actions: vec![
            Action::play("play", "Play Episode", "/player/items/episode/{key}"),
            details_action_base(),
            rescan_action(),
            cache_now_action(""),
        ],
        bulk_actions: bulk_actions(caching),
        empty: "No episodes".to_owned(),
        record_action: None,
        poll: None,
        select_all: None,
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

/// The row's "Episode Details" button; each row draws its own (`details_action`).
fn details_action_base() -> Action {
    Action::post("details", "Episode Details", "")
        .icon(Icon::Eye)
        .icon_only()
        .view_only()
}

/// The episode's details (the panel's `infolist()`), as a summary: its still, where it sits in
/// the series, its runtime, rating and bitrate, plot, IDs and stream URL.
fn details_action(episode: &Episode, series: &str, season: Option<&str>) -> Action {
    let image = info(episode, "movie_image").or_else(|| info(episode, "cover_big"));
    let numbering = match (episode.season, episode.episode_num) {
        (Some(season), Some(number)) => Some(format!("S{season} · E{number}")),
        (None, Some(number)) => Some(format!("E{number}")),
        _ => None,
    };
    let eyebrow = [Some(series.to_owned()).filter(|name| !name.is_empty()), numbering]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");

    let mut chips = Vec::new();
    if let Some(released) = released(info(episode, "release_date")) {
        chips.push(SummaryChip::new(
            released.replacen("Released: ", "", 1),
            Icon::CalendarDays,
        ));
    }
    if let Some(duration) = info(episode, "duration") {
        chips.push(SummaryChip::new(duration, Icon::Clock));
    }
    if let Some(rating) = info(episode, "rating").filter(|rating| rating != "0") {
        chips.push(SummaryChip::new(rating, Icon::Star).tone(Tone::Warning));
    }
    if let Some(bitrate) = info(episode, "bitrate").filter(|bitrate| bitrate != "0") {
        chips.push(SummaryChip::new(format!("{bitrate} kbps"), Icon::Signal));
    }

    let mut facts = Vec::new();
    if let Some(season) = season {
        facts.push(SummaryFact::new("Season", season));
    }
    if let Some(season) = info(episode, "season") {
        facts.push(SummaryFact::new("Season (Metadata)", season));
    }
    if let Some(id) = info(episode, "tmdb_id") {
        facts.push(SummaryFact::new("TMDB ID", id.clone()).url(format!("https://www.themoviedb.org/tv/episode/{id}")));
    }

    let title = episode_title(episode);
    details_action_base()
        .confirm(&title, None, "Close")
        .field(Field::summary(
            "summary",
            image,
            (!eyebrow.is_empty()).then_some(eyebrow),
            chips,
            Some(info(episode, "plot").unwrap_or_else(|| lang::get("No plot information available."))),
            facts,
            episode
                .url
                .clone()
                .filter(|url| !url.is_empty())
                .map(|url| SummaryFact::new("Stream URL", url)),
        ))
}

/// "Rescan for stream candidates" on an AIOStreams episode (`AioStreamsRescanAction`, its
/// Automatic mode; an episode follows its series' match profile).
fn rescan_action() -> Action {
    Action::post(
        "rescan",
        "Rescan for stream candidates",
        format!("{PATH}/{{key}}/rescan"),
    )
    .icon(Icon::RefreshCw)
    .icon_only()
    .confirm("Rescan for stream candidates", None, "Rescan")
    // An episode follows its series' match profile, set from the series' own Rescan
    .with_fields(crate::http::handlers::ui::media::servers::aio::rescan_fields(
        format!("{PATH}/{{key}}/streams"),
        None,
    ))
    .rules_from::<EpisodeRescanForm>()
}

/// The episode's streams for the manual picker.
pub async fn streams(
    user: Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<laravel::http::Json<Vec<crate::media::aiostreams_candidates::CandidateRow>>> {
    let episode = aio_episode(&user, id).await?;
    let rows = match crate::http::handlers::ui::media::servers::aio::episode_item(episode).await? {
        Some((item, integration)) => {
            crate::http::handlers::ui::media::servers::aio::manual_candidates(&item, integration).await?
        }
        None => Vec::new(),
    };
    Ok(laravel::http::Json(rows))
}

async fn aio_episode(user: &User, id: i64) -> laravel::Result<Episode> {
    owned(user)
        .filter(Episode::id.eq(id))
        .filter(Episode::aio_item_id.is_not_null())
        .first()
        .await?
        .or_abort(404)
}

#[laravel::input]
#[validate(anyone)]
pub struct EpisodeRescanForm {
    #[validate(required, label = "Mode")]
    mode: Sometimes<Option<String>>,
    /// The picked streams' keys, in order (Manual).
    #[serde(default)]
    candidates: Vec<String>,
}

/// "Rescan": the picked streams stored (Manual), or (`rescanAutomatically()`) the manual pick
/// dropped, then the episode resolved again.
pub async fn rescan(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<EpisodeRescanForm>,
) -> laravel::Result<Redirect> {
    let episode = aio_episode(&user, id).await?;
    if crate::http::handlers::ui::media::servers::aio::is_manual_rescan(
        input.mode.present().and_then(|mode| mode.as_deref()),
    ) {
        if let Some((item, integration)) = crate::http::handlers::ui::media::servers::aio::episode_item(episode).await?
        {
            crate::http::handlers::ui::media::servers::aio::apply_manual(&item, integration, &input.candidates).await?;
        }
        return Ok(Redirect::back());
    }
    let mut values = Values::new()
        .set("aio_resolution_status", "pending")
        .set("updated_at", fresh_timestamp().await?);
    if let Some(info) = episode.info.clone().and_then(|mut info| {
        info.get_mut("aiostreams")?.as_object_mut()?.remove("manual_keys")?;
        Some(info)
    }) {
        values = values.set("info", info);
    }
    Episode::query()
        .filter(Episode::id.eq(episode.id))
        .update_values(values)
        .await?;
    ResolveAioStreamsEpisode::queue(episode.id).await?;
    crate::http::handlers::ui::media::servers::aio::notify(
        Vec::new(),
        vec![episode.id],
        user.id,
        episode.title.clone().unwrap_or_default(),
    )
    .await?;
    toast("success", "Rescanning stream, check back shortly", None)?;
    Ok(Redirect::back())
}

/// "Cache Now" on one episode, its confirmation naming it (its title, else its number).
fn cache_now_action(title: &str) -> Action {
    Action::post("cache_now", "Cache Now", format!("{PATH}/{{key}}/cache-now"))
        .icon(Icon::Download)
        .icon_only()
        .confirm(
            "Cache this episode?",
            Some(&lang::trans(
                "Dispatch a background job to download \":title\" to local storage for offline playback, or request it from Sonarr if Sonarr is set up for caching.",
                &[("title", &title)],
            )),
            "Cache now",
        )
}

/// `$record->title ?: __('Episode :seasonx:episode')`.
fn episode_title(episode: &Episode) -> String {
    episode
        .title
        .clone()
        .filter(|title| !title.is_empty() && title != "0")
        .unwrap_or_else(|| {
            lang::trans(
                "Episode :seasonx:episode",
                &[
                    ("season", &episode.season.unwrap_or(0)),
                    ("episode", &episode.episode_num.unwrap_or(0)),
                ],
            )
        })
}

/// The bulk actions (`toolbarActions()`), with Cache selected episodes while caching is on.
fn bulk_actions(caching: bool) -> Vec<Action> {
    let url = |path: &str| format!("{PATH}/{path}");
    let mut actions = vec![Action::group(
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
    )];
    if caching {
        actions.push(Action::group(
            "caching",
            "Caching",
            vec![
                Action::post("cache_selected", "Cache selected episodes", url("cache-now"))
                    .icon(Icon::Download)
                    .confirm(
                        "Cache selected episodes?",
                        Some("Queue background downloads of the selected episodes to local storage, or request them from Sonarr if Sonarr is set up for caching. Episodes that are already cached, queued, or have no cacheable source URL are skipped."),
                        "Cache episodes",
                    ),
            ],
        ));
    }
    actions
}

/// "Cache Now" on one episode (`CacheNow`, queued).
pub async fn cache_now(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let episode = owned(&user).filter(Episode::id.eq(id)).first().await?.or_abort(404)?;
    CacheNow {
        kind: "episode".to_owned(),
        id: episode.id,
        user_id: user.id,
    }
    .dispatch()
    .await?;
    caching_started()
}

/// "Cache selected episodes" (`QueueCacheDownloads`, `episodes`).
pub async fn cache_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let ids = ids(&user, &input.keys).await?;
    QueueCachedContentDownloads {
        kind: "episodes".to_owned(),
        ids,
        user_id: user.id,
        seasons: None,
    }
    .dispatch()
    .await?;
    caching_started()
}

fn caching_started() -> laravel::Result<Redirect> {
    toast(
        "success",
        "Caching started",
        Some(&lang::get(
            "Cache downloads are being queued in the background. You will be notified once the process is complete.",
        )),
    )?;
    Ok(Redirect::back())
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
