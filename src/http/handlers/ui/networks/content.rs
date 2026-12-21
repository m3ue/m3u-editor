//! A network's content (`NetworkContentRelationManager`), the table below its edit form: the
//! movies and episodes it plays, added from its media server's playlist (`NetworkMoviesTable`,
//! `NetworkEpisodesTable`), with their order, weight, pins, chains and track preferences, and
//! the model's hooks (a debounced schedule regeneration, and the cleanup when the last item
//! goes).

use std::collections::{BTreeMap, HashMap};

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::time::ToSpan;
use laravel::validation::{InvalidInput, Sometimes};
use serde_json::Value;

use super::{NetworkRow, PATH, access, control, find};
use crate::http::handlers::ui::resource::list::{Selected, fresh_timestamp};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Icon, Picked, Row, Table, TableQuery, TableSelectColumn, TableSelectPage,
    TableSelectQuery, TableSelectRow, Tone, Variant, toast,
};
use crate::jobs::GenerateNetworkSchedule;
use crate::models::{Channel, Episode, NetworkContent, Series, User};
use crate::support::{json as php_json, lang, php_cache};

const CHANNEL_CLASS: &str = "App\\Models\\Channel";
const EPISODE_CLASS: &str = "App\\Models\\Episode";
/// `RegenerateNetworkSchedule::CONTENT_CHANGE_DELAY_SECONDS`.
const CONTENT_CHANGE_DELAY_SECONDS: i64 = 3;

const DAYS: &[(&str, &str)] = &[
    ("monday", "Monday"),
    ("tuesday", "Tuesday"),
    ("wednesday", "Wednesday"),
    ("thursday", "Thursday"),
    ("friday", "Friday"),
    ("saturday", "Saturday"),
    ("sunday", "Sunday"),
];

/// The content's routes.
pub(super) fn routes(route: &mut Router) {
    route.post("/networks/{record}/content/movies", add_movies);
    route.post("/networks/{record}/content/episodes", add_episodes);
    route.post("/networks/{record}/content/pick/movies", pick_movies);
    route.post("/networks/{record}/content/pick/episodes", pick_episodes);
    route.post("/networks/{record}/content/chain", chain);
    route.post("/networks/{record}/content/unchain", unchain);
    route.delete("/networks/{record}/content", destroy_selected);
    route.put("/networks/{record}/content/{item}", update);
    route.put("/networks/{record}/content/{item}/weight", weight);
    route.put("/networks/{record}/content/{item}/tracks", tracks);
    route.get("/networks/{record}/content/{item}/tracks/{kind}", track_options);
    route.delete("/networks/{record}/content/{item}", destroy);
}

/// The network's media server: its playlist, name and kind.
struct Server {
    playlist_id: Option<i64>,
    name: String,
    kind: String,
}

#[derive(db::FromRow)]
struct ServerRow {
    playlist_id: Option<i64>,
    name: String,
    kind: String,
}

async fn server(network: &NetworkRow) -> laravel::Result<Server> {
    let found = match network.media_server_integration_id {
        Some(id) => {
            db::table("media_server_integrations")
                .filter(col("id").eq(id))
                .select(["playlist_id", "name"])
                .add_select([col("type").alias("kind")])
                .first::<ServerRow>()
                .await?
        }
        None => None,
    };
    Ok(match found {
        Some(row) => Server {
            playlist_id: row.playlist_id,
            name: row.name,
            kind: row.kind,
        },
        None => Server {
            playlist_id: None,
            name: "Unknown".to_owned(),
            kind: String::new(),
        },
    })
}

/// A content item's movie or episode, for its title and duration.
enum Contentable {
    Movie(Box<Channel>),
    Episode(Box<Episode>, Option<String>),
}

impl Contentable {
    /// `getTitleAttribute()`.
    fn title(&self) -> String {
        match self {
            Contentable::Episode(episode, Some(series)) => format!(
                "{series} S{}E{} - {}",
                episode.season.unwrap_or(1),
                episode.episode_num.unwrap_or(1),
                episode.title.clone().unwrap_or_default()
            ),
            Contentable::Episode(episode, None) => episode.title.clone().unwrap_or_default(),
            Contentable::Movie(channel) => channel
                .name
                .clone()
                .or_else(|| channel.title.clone())
                .unwrap_or_else(|| "Unknown".to_owned()),
        }
    }

    /// `getDurationSecondsAttribute()`: 0 when it isn't known.
    fn duration_seconds(&self) -> i64 {
        let at = |value: Option<&Value>, path: &[&str]| {
            path.iter()
                .try_fold(value?, |value, key| value.get(*key))
                .filter(|value| !value.is_null())
                .cloned()
        };
        let numeric = |value: &Option<Value>| value.as_ref().is_some_and(php_json::is_numeric);
        let parse = |value: Option<Value>| match value {
            Some(value) if php_json::truthy(&value) => crate::network::schedule::parse_duration(Some(&value)),
            _ => 0,
        };
        match self {
            Contentable::Episode(episode, _) => {
                let info = episode.info.as_ref();
                let seconds = at(info, &["duration_secs"]);
                if numeric(&seconds) {
                    return seconds.as_ref().map(php_json::int).unwrap_or(0);
                }
                parse(at(info, &["duration"]))
            }
            Contentable::Movie(channel) => {
                let info = channel.info.as_ref();
                let seconds = at(info, &["duration_secs"]);
                if numeric(&seconds) {
                    return seconds.as_ref().map(php_json::int).unwrap_or(0);
                }
                let duration = at(info, &["duration"]);
                if duration.as_ref().is_some_and(php_json::truthy) {
                    return parse(duration);
                }
                let movie_data = channel.movie_data.as_ref();
                let seconds = at(movie_data, &["info", "duration_secs"]);
                if seconds.as_ref().is_some_and(php_json::truthy) && numeric(&seconds) {
                    return seconds.as_ref().map(php_json::int).unwrap_or(0);
                }
                parse(at(movie_data, &["info", "duration"]))
            }
        }
    }
}

/// The items' movies and episodes, by class and id (failover clones stay hidden, as the
/// models' scope hides them).
async fn contentables(items: &[NetworkContent]) -> laravel::Result<HashMap<(&'static str, i64), Contentable>> {
    let ids = |class: &str| -> Vec<i64> {
        items
            .iter()
            .filter(|item| item.contentable_type == class)
            .map(|item| item.contentable_id)
            .collect()
    };
    let mut found = HashMap::new();
    let movie_ids = ids(CHANNEL_CLASS);
    if !movie_ids.is_empty() {
        for channel in Channel::query()
            .filter(Channel::id.is_in(movie_ids) & Channel::is_aio_failover_clone.eq(false))
            .get()
            .await?
        {
            found.insert((CHANNEL_CLASS, channel.id), Contentable::Movie(Box::new(channel)));
        }
    }
    let episode_ids = ids(EPISODE_CLASS);
    if !episode_ids.is_empty() {
        let episodes = Episode::query()
            .filter(Episode::id.is_in(episode_ids) & Episode::is_aio_failover_clone.eq(false))
            .get()
            .await?;
        let series = series_names(episodes.iter().filter_map(|episode| episode.series_id).collect()).await?;
        for episode in episodes {
            let name = episode.series_id.and_then(|id| series.get(&id).cloned());
            found.insert(
                (EPISODE_CLASS, episode.id),
                Contentable::Episode(Box::new(episode), name),
            );
        }
    }
    Ok(found)
}

/// An item's `title` (`getTitleAttribute()`), or "Unknown" when its movie or episode is gone.
pub(crate) async fn item_title(item: &NetworkContent) -> laravel::Result<String> {
    let found = contentables(std::slice::from_ref(item)).await?;
    Ok(found
        .values()
        .next()
        .map_or_else(|| "Unknown".to_owned(), Contentable::title))
}

async fn series_names(ids: Vec<i64>) -> laravel::Result<HashMap<i64, String>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(Series::query()
        .filter(Series::id.is_in(ids))
        .get()
        .await?
        .into_iter()
        .map(|series| (series.id, series.name.unwrap_or_default()))
        .collect())
}

/// The duration column: `~30m (default)` while it isn't known.
fn duration_label(seconds: i64) -> String {
    if seconds <= 0 {
        return "~30m (default)".to_owned();
    }
    let (hours, minutes) = (seconds / 3600, seconds % 3600 / 60);
    if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m")
    }
}

/// The track preference selects' options route for an item.
fn tracks_url(network_id: i64, item_id: i64, kind: &str) -> String {
    format!("{PATH}/{network_id}/content/{item_id}/tracks/{kind}")
}

fn track_preferences_action(network_id: i64, item_id: i64, title: &str) -> Action {
    Action::put(
        "tracks",
        "Track Preferences",
        format!("{PATH}/{network_id}/content/{item_id}/tracks"),
    )
    .icon(Icon::Languages)
    .icon_only()
    .confirm(
        &lang::trans("Track Preferences: :title", &[("title", &title)]),
        None,
        "Save changes",
    )
    .field(
        Field::select("preferred_audio_track", "Audio Track", Vec::new())
            .options_from(tracks_url(network_id, item_id, "audio"), &[])
            .placeholder("Use network default"),
    )
    .field(
        Field::select("preferred_subtitle_track", "Subtitle Track", Vec::new())
            .options_from(tracks_url(network_id, item_id, "subtitle"), &[])
            .placeholder("Use network default")
            .help("Only shown if this title has embedded or sidecar subtitle tracks."),
    )
}

/// The table below the edit form.
pub(super) async fn table(network: &NetworkRow, query: &TableQuery) -> laravel::Result<Table> {
    let server = server(network).await?;
    let id = network.id;
    let records = NetworkContent::query()
        .filter(NetworkContent::network_id.eq(id))
        .order_by(NetworkContent::sort_order.asc());
    let (items, sort, pagination) = resource::paginate(records, query, &[], &["sort_order", "weight"], "id").await?;
    let found = contentables(&items).await?;
    let mut chain_sizes: HashMap<i64, u64> = HashMap::new();
    for chain in items.iter().filter_map(|item| item.chain_id) {
        if let std::collections::hash_map::Entry::Vacant(entry) = chain_sizes.entry(chain) {
            entry.insert(
                db::table("network_content")
                    .filter(col("network_id").eq(id) & col("chain_id").eq(chain))
                    .count()
                    .await?,
            );
        }
    }
    // `supportsTrackPreferences()`: servers that list an item's real streams
    let tracks = matches!(server.kind.as_str(), "emby" | "jellyfin" | "plex");
    let mut rows = Vec::with_capacity(items.len());
    for item in &items {
        let content = found.get(&(
            if item.contentable_type == EPISODE_CLASS {
                EPISODE_CLASS
            } else {
                CHANNEL_CLASS
            },
            item.contentable_id,
        ));
        let content = content.filter(|_| matches!(item.contentable_type.as_str(), CHANNEL_CLASS | EPISODE_CLASS));
        let title = content.map_or_else(|| "Unknown".to_owned(), Contentable::title);
        let kind = match item.contentable_type.as_str() {
            EPISODE_CLASS => "Episode",
            CHANNEL_CLASS => "Movie",
            _ => "Unknown",
        };
        let mut offered = vec!["delete", "edit"];
        if tracks {
            offered.push("tracks");
        }
        let mut row = Row::new(item.id.to_string())
            .actions(&offered)
            .cell("sort_order", item.sort_order)
            .cell("type", kind)
            .cell("title", title.clone())
            .cell(
                "duration",
                duration_label(content.map_or(0, Contentable::duration_seconds)),
            )
            .cell("weight", item.weight.to_string())
            .cell("chained", if item.chain_id.is_some() { "yes" } else { "no" })
            .cell(
                "pin_day_of_week",
                item.pin_day_of_week
                    .as_deref()
                    .map_or_else(|| "-".to_owned(), super::schedule_type_label),
            )
            .cell(
                "pin_time_of_day",
                item.pin_time_of_day.clone().unwrap_or_else(|| "-".to_owned()),
            )
            .value("sort_order", item.sort_order.to_string())
            .value("weight", item.weight.to_string())
            .value("pin_day_of_week", item.pin_day_of_week.clone().unwrap_or_default())
            .value("pin_time_of_day", item.pin_time_of_day.clone().unwrap_or_default())
            .value(
                "preferred_audio_track",
                item.preferred_audio_track.clone().unwrap_or_default(),
            )
            .value(
                "preferred_subtitle_track",
                item.preferred_subtitle_track.clone().unwrap_or_default(),
            );
        if let Some(chain) = item.chain_id {
            let others = chain_sizes.get(&chain).copied().unwrap_or(1).saturating_sub(1);
            row = row.tooltip("chained", format!("Chained with {others} other item(s)"));
        }
        if tracks {
            row = row.action(track_preferences_action(id, item.id, &title));
        }
        rows.push(row);
    }

    let base = format!("{PATH}/{id}/content");
    let mut header_actions = Vec::new();
    if server.playlist_id.is_some() {
        header_actions.push(
            Action::post("add_movies", "Add Movies", format!("{base}/movies"))
                .icon(Icon::Film)
                .confirm("Add Movies", None, "Submit")
                .field(
                    Field::table_select(
                        "movies",
                        "Select Movies",
                        format!("{base}/pick/movies"),
                        vec![
                            TableSelectColumn::new("title", "Movie Title").sortable(),
                            TableSelectColumn::new("group", "Group").sortable(),
                            TableSelectColumn::new("duration", "Duration"),
                            TableSelectColumn::new("rating", "Rating"),
                        ],
                        BTreeMap::new(),
                        &format!("Select Movies from {}", server.name),
                        "Search and Select Movies",
                    )
                    .help("Select movies to add to this network. Once added, you can sort them using drag and drop in the main table."),
                )
                .rules_from::<MoviesForm>(),
        );
        header_actions.push(
            Action::post("add_episodes", "Add Episodes", format!("{base}/episodes"))
                .icon(Icon::Play)
                .confirm("Add Episodes", None, "Submit")
                .field(
                    Field::table_select(
                        "episodes",
                        "Select Episodes",
                        format!("{base}/pick/episodes"),
                        vec![
                            TableSelectColumn::new("title", "Episode Title").sortable(),
                            TableSelectColumn::new("series", "Series"),
                            TableSelectColumn::new("category", "Category"),
                            TableSelectColumn::new("season", "Season #").sortable(),
                            TableSelectColumn::new("episode_num", "Ep #").sortable(),
                            TableSelectColumn::new("duration", "Duration"),
                        ],
                        BTreeMap::new(),
                        &format!("Select Episodes from {}", server.name),
                        "Search and Select Episodes",
                    )
                    .help("Select episodes to add to this network. Once added, you can sort them using drag and drop in the main table."),
                )
                .rules_from::<EpisodesForm>(),
        );
    }
    let days: Vec<(String, String)> = DAYS
        .iter()
        .map(|(value, label)| ((*value).to_owned(), (*label).to_owned()))
        .collect();
    Ok(Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("sort_order", "#").sortable(),
            Column::badge("type", "Type").colors(&[("Episode", Tone::Info), ("Movie", Tone::Success)]),
            Column::text("title", "Title"),
            Column::text("duration", "Duration"),
            Column::text_input("weight", "Weight", format!("{base}/{{key}}/weight"))
                .sortable()
                .toggleable()
                .hidden(),
            Column::icon(
                "chained",
                "Chained",
                &[("yes", Icon::Link, Tone::Warning), ("no", Icon::CircleMinus, Tone::Gray)],
            )
            .toggleable()
            .hidden(),
            Column::text("pin_day_of_week", "Pin Day").toggleable().hidden(),
            Column::text("pin_time_of_day", "Pin Time").toggleable().hidden(),
        ],
        rows,
        search: None,
        searchable: false,
        sort,
        pagination,
        header_actions,
        row_actions: vec![
            Action::delete("delete", "Delete", format!("{base}/{{key}}"))
                .icon(Icon::CircleX)
                .icon_only()
                .confirm("Delete", Some("Are you sure you would like to do this?"), "Delete"),
            track_preferences_action(id, 0, ""),
            Action::put("edit", "Edit", format!("{base}/{{key}}"))
                .icon(Icon::Pencil)
                .icon_only()
                .confirm("Edit", None, "Save changes")
                .field(Field::number("sort_order", "Sort Order", None, None))
                .field(
                    Field::number("weight", "Weight (for shuffle)", Some(1), None)
                        .help("Higher weight = more likely to appear when shuffling"),
                )
                .field(
                    Field::select("pin_day_of_week", "Pin Day of Week", days)
                        .placeholder("No pin")
                        .help("Pin this content to a specific day each week"),
                )
                .field(
                    Field::text("pin_time_of_day", "Pin Time (HH:MM)")
                        .placeholder("20:00")
                        .help("Time in 24-hour format, e.g. 20:00 for 8pm"),
                )
                .rules_from::<ItemForm>(),
        ],
        bulk_actions: vec![
            Action::post("chain", "Link as Chain", format!("{base}/chain"))
                .icon(Icon::Link)
                .confirm(
                    "Link as Chain",
                    Some("Selected items will always play consecutively, in their current sort order, as one unit - most impactful in Shuffle mode."),
                    "Confirm",
                ),
            Action::post("unchain", "Unlink Chain", format!("{base}/unchain"))
                .icon(Icon::Unlink)
                .confirm("Unlink Chain", Some("Are you sure you would like to do this?"), "Confirm"),
            Action::delete("delete", "Delete selected", base.clone())
                .variant(Variant::Destructive)
                .confirm(
                    "Delete selected",
                    Some("Are you sure you would like to do this?"),
                    "Delete",
                ),
        ],
        record_action: None,
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: if server.playlist_id.is_some() {
            lang::trans("No content added yet", &[])
        } else {
            lang::trans("No media server linked", &[])
        },
    })
}

/// The network's item, else a 404.
async fn item(network: &NetworkRow, id: i64) -> laravel::Result<NetworkContent> {
    NetworkContent::query()
        .filter(NetworkContent::id.eq(id) & NetworkContent::network_id.eq(network.id))
        .first()
        .await?
        .or_abort(404)
}

async fn items(network: &NetworkRow, keys: &[String]) -> laravel::Result<Vec<NetworkContent>> {
    let ids: Vec<i64> = keys.iter().filter_map(|key| key.parse().ok()).collect();
    NetworkContent::query()
        .filter(NetworkContent::id.is_in(ids) & NetworkContent::network_id.eq(network.id))
        .order_by(NetworkContent::sort_order.asc())
        .order_by(NetworkContent::id.asc())
        .get()
        .await
}

/// `RegenerateNetworkSchedule::queueAfterContentChange()` for a sequential or shuffled network
/// that regenerates itself: one regeneration a few seconds on, however many changes land
/// before it.
pub(crate) async fn regenerate_after_change(network_id: i64) -> laravel::Result<()> {
    let Some(network) = db::table("networks")
        .filter(col("id").eq(network_id))
        .select(["schedule_type", "auto_regenerate_schedule"])
        .first::<(String, bool)>()
        .await?
    else {
        return Ok(());
    };
    if !matches!(network.0.as_str(), "sequential" | "shuffle") || !network.1 {
        return Ok(());
    }
    if !php_cache::add_number(
        &format!("network-schedule:regenerate:{network_id}"),
        1,
        CONTENT_CHANGE_DELAY_SECONDS,
    )
    .await
    {
        return Ok(());
    }
    tracing::info!(network_id, "Regenerating network schedule after content change");
    GenerateNetworkSchedule::requested_quietly(network_id)
        .dispatch()
        .delay(CONTENT_CHANGE_DELAY_SECONDS.seconds())
        .await?;
    Ok(())
}

/// `$network->networkContent()->create()` for each picked item of `class` on the media server's
/// playlist, after the current last (an item already in the network is skipped, where PHP's
/// unique key failed the whole request).
async fn add(network: &NetworkRow, class: &str, ids: &[String]) -> laravel::Result<usize> {
    let server = server(network).await?;
    let playlist_id = server.playlist_id.or_abort(404)?;
    let ids: Vec<i64> = ids.iter().filter_map(|id| id.parse().ok()).collect();
    let table = if class == CHANNEL_CLASS { "channels" } else { "episodes" };
    let existing: Vec<i64> = db::table(table)
        .filter(col("id").is_in(ids.clone()) & col("playlist_id").eq(playlist_id))
        .pluck("id")
        .await?;
    let present: Vec<i64> = db::table("network_content")
        .filter(col("network_id").eq(network.id) & col("contentable_type").eq(class))
        .pluck("contentable_id")
        .await?;
    // `max('sort_order') ?? 0`
    let max: i32 = db::table("network_content")
        .filter(col("network_id").eq(network.id))
        .order_by(col("sort_order").desc())
        .value::<i32>("sort_order")
        .await?
        .unwrap_or(0);
    let now = fresh_timestamp().await?;
    let mut added = 0;
    for (index, id) in ids.iter().enumerate() {
        if !existing.contains(id) || present.contains(id) {
            continue;
        }
        db::table("network_content")
            .insert(
                Values::new()
                    .set("network_id", network.id)
                    .set("contentable_type", class)
                    .set("contentable_id", *id)
                    .set("sort_order", max + index as i32 + 1)
                    .set("weight", 1)
                    .set("created_at", now)
                    .set("updated_at", now),
            )
            .await?;
        added += 1;
        regenerate_after_change(network.id).await?;
    }
    Ok(added)
}

#[laravel::input]
#[validate(anyone)]
pub struct MoviesForm {
    #[validate(required, label = "Select Movies")]
    movies: Vec<String>,
}

#[laravel::input]
#[validate(anyone)]
pub struct EpisodesForm {
    #[validate(required, label = "Select Episodes")]
    episodes: Vec<String>,
}

pub async fn add_movies(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<MoviesForm>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let network = find(&user, id).await?;
    let added = add(&network, CHANNEL_CLASS, &input.movies).await?;
    toast(
        "success",
        "Movies added",
        Some(&format!("{added} movie(s) have been added to the network.")),
    )?;
    Ok(Redirect::back())
}

pub async fn add_episodes(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<EpisodesForm>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let network = find(&user, id).await?;
    let added = add(&network, EPISODE_CLASS, &input.episodes).await?;
    toast(
        "success",
        "Episodes added",
        Some(&format!("{added} episode(s) have been added to the network.")),
    )?;
    Ok(Redirect::back())
}

/// A text cell of a JSON value (`$info['duration'] ?? null`).
fn info_text(info: Option<&Value>, key: &str) -> String {
    info.and_then(|info| info.get(key))
        .filter(|value| !value.is_null())
        .map(php_json::to_string)
        .unwrap_or_default()
}

/// `NetworkMoviesTable`: the media server playlist's VOD, searched and sorted by title.
pub async fn pick_movies(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(query): Valid<TableSelectQuery>,
) -> laravel::Result<Json<TableSelectPage>> {
    access(&user)?;
    let network = find(&user, id).await?;
    let playlist_id = server(&network).await?.playlist_id.or_abort(404)?;
    let mut builder = Channel::query().filter(
        Channel::playlist_id.eq(playlist_id) & Channel::is_vod.eq(true) & Channel::is_aio_failover_clone.eq(false),
    );
    if let Some(search) = query.search() {
        builder = builder.filter(col("title").contains(search) | col("group").contains(search));
    }
    let picked: Vec<i64> = query.picked.iter().filter_map(|id| id.parse().ok()).collect();
    builder = match query.picked() {
        Picked::Only => builder.filter(Channel::id.is_in(picked)),
        Picked::Not => builder.filter(Channel::id.is_not_in(picked)),
        Picked::All => builder,
    };
    let column = query.sort_by(&["title", "group"]).unwrap_or("title");
    builder = builder.order_by(if query.descending && query.sort.is_some() {
        col(column).desc()
    } else {
        col(column).asc()
    });
    let page = builder
        .order_by(Channel::id.asc())
        .paginate(query.per_page())
        .page(Some(query.page))
        .await?;
    let total = page.total() as u64;
    let rows = page
        .into_items()
        .into_iter()
        .map(|channel| {
            let title = channel.title.clone().unwrap_or_default();
            TableSelectRow {
                value: channel.id.to_string(),
                label: title.clone(),
                cells: BTreeMap::from([
                    ("title".to_owned(), title),
                    ("group".to_owned(), channel.group.clone().unwrap_or_default()),
                    ("duration".to_owned(), info_text(channel.info.as_ref(), "duration")),
                    ("rating".to_owned(), info_text(channel.info.as_ref(), "rating")),
                ]),
            }
        })
        .collect();
    Ok(Json(TableSelectPage { rows, total }))
}

/// `NetworkEpisodesTable`: the media server playlist's enabled episodes, searched by title or
/// series, in series order.
pub async fn pick_episodes(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(query): Valid<TableSelectQuery>,
) -> laravel::Result<Json<TableSelectPage>> {
    access(&user)?;
    let network = find(&user, id).await?;
    let playlist_id = server(&network).await?.playlist_id.or_abort(404)?;
    let mut builder = Episode::query().filter(
        Episode::playlist_id.eq(playlist_id) & Episode::enabled.eq(true) & Episode::is_aio_failover_clone.eq(false),
    );
    if let Some(search) = query.search() {
        let series = db::table("series").filter(col("name").contains(search)).select(["id"]);
        builder = builder.filter(col("title").contains(search) | col("series_id").is_in(series));
    }
    let picked: Vec<i64> = query.picked.iter().filter_map(|id| id.parse().ok()).collect();
    builder = match query.picked() {
        Picked::Only => builder.filter(Episode::id.is_in(picked)),
        Picked::Not => builder.filter(Episode::id.is_not_in(picked)),
        Picked::All => builder,
    };
    builder = match query.sort_by(&["title", "season", "episode_num"]) {
        Some(column) if query.descending => builder.order_by(col(column).desc()),
        Some(column) => builder.order_by(col(column).asc()),
        None => builder
            .order_by(Episode::series_id.asc())
            .order_by(Episode::season.asc())
            .order_by(Episode::episode_num.asc()),
    };
    let page = builder
        .order_by(Episode::id.asc())
        .paginate(query.per_page())
        .page(Some(query.page))
        .await?;
    let total = page.total() as u64;
    let episodes = page.into_items();
    let series_ids: Vec<i64> = episodes.iter().filter_map(|episode| episode.series_id).collect();
    #[derive(db::FromRow)]
    struct SeriesRow {
        id: i64,
        name: Option<String>,
        category: Option<String>,
    }
    let series: HashMap<i64, SeriesRow> = db::table("series")
        .left_join("categories", col("categories.id").eq(col("series.category_id")))
        .filter(col("series.id").is_in(series_ids))
        .select(["series.id", "series.name"])
        .add_select([col("categories.name").alias("category")])
        .get::<SeriesRow>()
        .await?
        .into_iter()
        .map(|row| (row.id, row))
        .collect();
    let rows = episodes
        .into_iter()
        .map(|episode| {
            let title = episode.title.clone().unwrap_or_default();
            let parent = episode.series_id.and_then(|id| series.get(&id));
            TableSelectRow {
                value: episode.id.to_string(),
                label: title.clone(),
                cells: BTreeMap::from([
                    ("title".to_owned(), title),
                    (
                        "series".to_owned(),
                        parent.and_then(|row| row.name.clone()).unwrap_or_default(),
                    ),
                    (
                        "category".to_owned(),
                        parent.and_then(|row| row.category.clone()).unwrap_or_default(),
                    ),
                    (
                        "season".to_owned(),
                        episode.season.map(|season| season.to_string()).unwrap_or_default(),
                    ),
                    (
                        "episode_num".to_owned(),
                        episode.episode_num.map(|number| number.to_string()).unwrap_or_default(),
                    ),
                    ("duration".to_owned(), info_text(episode.info.as_ref(), "duration")),
                ]),
            }
        })
        .collect();
    Ok(Json(TableSelectPage { rows, total }))
}

/// `$record->update($values)` of an item, with the model's `updated` hook: a new pin or chain
/// regenerates the schedule.
async fn save_item(item: &NetworkContent, values: Values, rescheduled: bool) -> laravel::Result<()> {
    db::table("network_content")
        .filter(col("id").eq(item.id))
        .update(values.set("updated_at", fresh_timestamp().await?))
        .await?;
    if rescheduled {
        regenerate_after_change(item.network_id).await?;
    }
    Ok(())
}

/// The chains left with one member after `chains` lost some: that member unchained too.
async fn clear_single_member_chains(network_id: i64, chains: &[i64]) -> laravel::Result<()> {
    for chain in chains {
        let remaining = NetworkContent::query()
            .filter(NetworkContent::network_id.eq(network_id) & NetworkContent::chain_id.eq(*chain))
            .get()
            .await?;
        if let [only] = remaining.as_slice() {
            save_item(only, Values::new().set("chain_id", None::<i64>), true).await?;
        }
    }
    Ok(())
}

#[laravel::input]
#[validate(anyone)]
pub struct ItemForm {
    #[validate(required, label = "Sort Order")]
    sort_order: Option<i64>,
    #[validate(min_value(1), label = "Weight (for shuffle)")]
    weight: Option<i64>,
    #[validate(
        one_of(["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"]),
        label = "Pin Day of Week"
    )]
    pin_day_of_week: Option<String>,
    #[validate(regex(r"^\d{2}:\d{2}$"), label = "Pin Time (HH:MM)")]
    pin_time_of_day: Option<String>,
}

/// The item's edit form: its order, weight and pin (a day and a time together).
pub async fn update(
    Authenticated(user): Authenticated<User>,
    Params((id, item_id)): Params<(i64, i64)>,
    Valid(input): Valid<ItemForm>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let network = find(&user, id).await?;
    let item = item(&network, item_id).await?;
    let day = input.pin_day_of_week.filter(|day| !day.is_empty());
    let time = input.pin_time_of_day.filter(|time| !time.is_empty());
    let mut errors = InvalidInput::new();
    let required_with = |label: &str, other: &str| {
        lang::trans(
            "The :attribute field is required when :values is present.",
            &[
                ("attribute", &lang::trans(label, &[])),
                ("values", &lang::trans(other, &[])),
            ],
        )
    };
    if day.is_none() && time.is_some() {
        errors.add("pin_day_of_week", required_with("Pin Day of Week", "Pin Time (HH:MM)"));
    }
    if time.is_none() && day.is_some() {
        errors.add("pin_time_of_day", required_with("Pin Time (HH:MM)", "Pin Day of Week"));
    }
    if !errors.is_empty() {
        return Err(errors.into());
    }
    let sort_order = input.sort_order.unwrap_or(0) as i32;
    let weight = input.weight.map_or(item.weight, |weight| weight as i32);
    let changed = sort_order != item.sort_order
        || weight != item.weight
        || day != item.pin_day_of_week
        || time != item.pin_time_of_day;
    if changed {
        let pinned = day != item.pin_day_of_week || time != item.pin_time_of_day;
        save_item(
            &item,
            Values::new()
                .set("sort_order", sort_order)
                .set("weight", weight)
                .set("pin_day_of_week", day)
                .set("pin_time_of_day", time),
            pinned,
        )
        .await?;
    }
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct WeightCell {
    weight: Sometimes<Option<String>>,
}

/// The Weight cell (`TextInputColumn`, `required|integer|min:1`).
pub async fn weight(
    Authenticated(user): Authenticated<User>,
    Params((id, item_id)): Params<(i64, i64)>,
    Valid(input): Valid<WeightCell>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let network = find(&user, id).await?;
    let item = item(&network, item_id).await?;
    if let Sometimes::Present(value) = input.weight {
        let parsed = value
            .as_deref()
            .map(str::trim)
            .and_then(|value| value.parse::<i32>().ok());
        let Some(weight) = parsed.filter(|weight| *weight >= 1) else {
            let mut errors = InvalidInput::new();
            errors.add(
                "weight",
                lang::trans(
                    "The :attribute field must be at least :min.",
                    &[("attribute", &lang::trans("Weight", &[])), ("min", &1)],
                ),
            );
            return Err(errors.into());
        };
        if weight != item.weight {
            save_item(&item, Values::new().set("weight", weight), false).await?;
        }
    }
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct TracksForm {
    #[validate(max_length(255))]
    preferred_audio_track: Option<String>,
    #[validate(max_length(255))]
    preferred_subtitle_track: Option<String>,
}

/// Track Preferences: the item's own audio and subtitle picks over the network's.
pub async fn tracks(
    Authenticated(user): Authenticated<User>,
    Params((id, item_id)): Params<(i64, i64)>,
    Valid(input): Valid<TracksForm>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let network = find(&user, id).await?;
    let item = item(&network, item_id).await?;
    let audio = input.preferred_audio_track.filter(|track| !track.is_empty());
    let subtitle = input.preferred_subtitle_track.filter(|track| !track.is_empty());
    if audio != item.preferred_audio_track || subtitle != item.preferred_subtitle_track {
        save_item(
            &item,
            Values::new()
                .set("preferred_audio_track", audio)
                .set("preferred_subtitle_track", subtitle),
            false,
        )
        .await?;
    }
    toast("success", "Track preferences updated", None)?;
    Ok(Redirect::back())
}

/// The Track Preferences selects' options: the item's real streams on its media server
/// (`getAvailableTracksFor()`), fetched when the dialog opens.
pub async fn track_options(
    Authenticated(user): Authenticated<User>,
    Params((id, item_id, kind)): Params<(i64, i64, String)>,
) -> laravel::Result<Json<Vec<Choice>>> {
    access(&user)?;
    let network = find(&user, id).await?;
    let item = item(&network, item_id).await?;
    let Some(server_id) = network.media_server_integration_id else {
        return Ok(Json(Vec::new()));
    };
    let Some(integration) = crate::proxy::media_server::Integration::query()
        .filter(crate::proxy::media_server::Integration::id.eq(server_id))
        .first()
        .await?
    else {
        return Ok(Json(Vec::new()));
    };
    let found = contentables(std::slice::from_ref(&item)).await?;
    let item_id = match found.values().next() {
        Some(Contentable::Movie(channel)) => crate::network::broadcast::item_id_of(
            channel.info.as_ref().unwrap_or(&Value::Null),
            None,
            channel.movie_data.as_ref().unwrap_or(&Value::Null),
        ),
        Some(Contentable::Episode(episode, _)) => crate::network::broadcast::item_id_of(
            episode.info.as_ref().unwrap_or(&Value::Null),
            episode.source_episode_id,
            &Value::Null,
        ),
        None => None,
    };
    let Some(item_id) = item_id else {
        return Ok(Json(Vec::new()));
    };
    let tracks = integration.available_tracks(&item_id).await;
    let list = if kind == "subtitle" {
        tracks.subtitle
    } else {
        tracks.audio
    };
    Ok(Json(
        list.into_iter()
            .map(|(value, label)| Choice::new(&value, &label))
            .collect(),
    ))
}

/// `$record->delete()` of items, with the model's `deleted` hook: the last item gone stops the
/// broadcast and clears the schedule, and a chain left with one member is undone.
async fn delete(network: &NetworkRow, items: &[NetworkContent]) -> laravel::Result<()> {
    for item in items {
        db::table("network_content")
            .filter(col("id").eq(item.id))
            .delete()
            .await?;
        let remaining = db::table("network_content")
            .filter(col("network_id").eq(network.id))
            .count()
            .await?;
        if remaining == 0 {
            tracing::info!(
                network_id = network.id,
                "Last content removed from network, triggering cleanup"
            );
            let current = find_fresh(network.id).await?;
            if current.broadcast_enabled && current.broadcast_pid.is_some() {
                control(&current, "stop", false).await?;
            }
            db::table("network_programmes")
                .filter(col("network_id").eq(network.id))
                .delete()
                .await?;
            if current.schedule_generated_at.is_some() {
                db::table("networks")
                    .filter(col("id").eq(network.id))
                    .update(
                        Values::new()
                            .set("schedule_generated_at", None::<String>)
                            .set("updated_at", fresh_timestamp().await?),
                    )
                    .await?;
            }
        }
        if let Some(chain) = item.chain_id {
            clear_single_member_chains(network.id, &[chain]).await?;
        }
    }
    Ok(())
}

async fn find_fresh(id: i64) -> laravel::Result<NetworkRow> {
    super::owned()
        .filter(col("id").eq(id))
        .first::<NetworkRow>()
        .await?
        .or_abort(404)
}

pub async fn destroy(
    Authenticated(user): Authenticated<User>,
    Params((id, item_id)): Params<(i64, i64)>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let network = find(&user, id).await?;
    let item = item(&network, item_id).await?;
    delete(&network, &[item]).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let network = find(&user, id).await?;
    let picked = items(&network, &input.keys).await?;
    delete(&network, &picked).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// Link as Chain: the picked items (two at least, none pinned) always play together, in their
/// order, under the first one's id; chains they left with one member are undone.
pub async fn chain(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let network = find(&user, id).await?;
    let picked = items(&network, &input.keys).await?;
    if picked.len() < 2 {
        toast("warning", "Select at least 2 items to chain", None)?;
        return Ok(Redirect::back());
    }
    let pinned: Vec<&NetworkContent> = picked
        .iter()
        .filter(|item| item.pin_day_of_week.is_some() && item.pin_time_of_day.is_some())
        .collect();
    if !pinned.is_empty() {
        let found = contentables(&picked).await?;
        let titles: Vec<String> = pinned
            .iter()
            .map(|item| {
                let class = if item.contentable_type == EPISODE_CLASS {
                    EPISODE_CLASS
                } else {
                    CHANNEL_CLASS
                };
                found
                    .get(&(class, item.contentable_id))
                    .map_or_else(|| "Unknown".to_owned(), Contentable::title)
            })
            .collect();
        toast(
            "danger",
            "Cannot chain pinned items",
            Some(&format!(
                "{}{}",
                lang::get("Unpin the selected item(s) first: "),
                titles.join(", ")
            )),
        )?;
        return Ok(Redirect::back());
    }
    let chain_id = picked[0].id;
    let mut vacated: Vec<i64> = picked
        .iter()
        .filter_map(|item| item.chain_id)
        .filter(|chain| *chain != chain_id)
        .collect();
    vacated.sort_unstable();
    vacated.dedup();
    db::transaction(async |_| {
        for item in &picked {
            if item.chain_id != Some(chain_id) {
                save_item(item, Values::new().set("chain_id", chain_id), true).await?;
            }
        }
        clear_single_member_chains(network.id, &vacated).await
    })
    .await?;
    toast(
        "success",
        "Items chained",
        Some(&format!("{} item(s) will now play consecutively.", picked.len())),
    )?;
    Ok(Redirect::back())
}

/// Unlink Chain: the picked items unchained, and chains left with one member undone.
pub async fn unchain(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let network = find(&user, id).await?;
    let chained: Vec<NetworkContent> = items(&network, &input.keys)
        .await?
        .into_iter()
        .filter(|item| item.chain_id.is_some())
        .collect();
    if chained.is_empty() {
        toast("warning", "No chained items selected", None)?;
        return Ok(Redirect::back());
    }
    let mut affected: Vec<i64> = chained.iter().filter_map(|item| item.chain_id).collect();
    affected.sort_unstable();
    affected.dedup();
    db::transaction(async |_| {
        for item in &chained {
            save_item(item, Values::new().set("chain_id", None::<i64>), true).await?;
        }
        clear_single_member_chains(network.id, &affected).await
    })
    .await?;
    toast("success", "Chain(s) unlinked", None)?;
    Ok(Redirect::back())
}
