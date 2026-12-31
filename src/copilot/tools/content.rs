//! `VodContentSearchTool`, `NetworkContentBulkAddTool` and `NetworkContentPinTool`: finding the
//! user's movies for a network, adding them to it, and pinning a network's item to a weekly time.

use std::collections::HashSet;

use futures_util::future::BoxFuture;
use laravel::db::{self, AssertSqlSafe, Expr, Values, col};
use serde_json::{Value, json};

use crate::copilot::{Context, Tool, integer, schema, string};
use crate::http::handlers::ui::networks::content::{item_title, regenerate_after_change};
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::models::NetworkContent;
use laravel::lang;

const CHANNEL_CLASS: &str = "App\\Models\\Channel";

/// A list argument's text items (`array_filter((array) $value)`): a list, or one value.
fn texts(arguments: &Value, name: &str) -> Vec<String> {
    let values = match &arguments[name] {
        Value::Array(values) => values.clone(),
        Value::Null => Vec::new(),
        other => vec![other.clone()],
    };
    values
        .iter()
        .filter_map(|value| string(&json!({ "value": value }), "value"))
        .collect()
}

/// `info->>'key'`, as `''` when it's missing.
fn info(key: &str) -> Expr {
    Expr::from(db::raw!(AssertSqlSafe(format!("COALESCE(info->>'{key}', '')"))))
}

/// The `rating` text as a number, where it is one.
fn rating() -> Expr {
    Expr::from(db::raw!(
        "CASE WHEN rating ~ '^[0-9]+(\\.[0-9]+)?$' THEN rating::numeric END"
    ))
}

/// A movie's id, name, year, rating, group and info.
type MovieRow = (
    i64,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<Value>,
);

pub struct VodSearch;

impl Tool for VodSearch {
    fn name(&self) -> &'static str {
        "vod_content_search"
    }

    fn label(&self) -> &'static str {
        "Search movies"
    }

    fn description(&self, _: &Context) -> String {
        "Search for VOD movies and content by genre, year range, minimum rating, and keyword. Use this when the user wants to find content for a network playlist - for example \"family-friendly movies from the last 5 years\" or \"animated films rated above 7\". Pass genres as an array (e.g. [\"Animation\", \"Family\", \"Adventure\"]) - the search matches against both the IPTV group field and the TMDB genre, so broad arrays give better recall. Use exclude_genres to filter out mature content (e.g. [\"Horror\", \"Thriller\", \"War\"]). Use year_min for temporal filters. Returns a list of matching titles with IDs - pass those IDs to network_content_bulk_add after the user confirms. If zero results are returned, the response includes available_genres from the library; use those to adjust and retry.".to_owned()
    }

    fn parameters(&self, _: &Context) -> Value {
        schema(
            json!({
                "genres": {"type": "array", "items": {"type": "string"}, "description": "Genres to include. Matched against IPTV group and TMDB genre (case-insensitive, partial match). Examples: [\"Animation\", \"Family\", \"Adventure\", \"Comedy\"]."},
                "exclude_genres": {"type": "array", "items": {"type": "string"}, "description": "Genres to exclude. Use to filter out mature content. Examples: [\"Horror\", \"Thriller\", \"War\", \"Crime\"]."},
                "year_min": {"type": "integer", "description": "Minimum release year (inclusive). For \"recent\" use current_year - 2; for \"last 5 years\" use current_year - 5."},
                "year_max": {"type": "integer", "description": "Maximum release year (inclusive). Usually omit to include up to the present."},
                "min_rating": {"type": "number", "description": "Minimum TMDB numeric rating (0 to 10). Use 6 for decent quality, 7 for well-rated, 8 for top picks. Omit to include all."},
                "keyword": {"type": "string", "description": "Keyword to search in the movie title, plot, cast, or director. Optional - combine with genre filters for precision."},
                "limit": {"type": "integer", "description": "Maximum number of results to return (default: 30, max: 50)."},
            }),
            &[],
        )
    }

    fn run<'a>(&'a self, context: &'a Context, arguments: Value) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move {
            let user_id = context.user.id;
            let genres = texts(&arguments, "genres");
            let exclude = texts(&arguments, "exclude_genres");
            let limit = integer(&arguments, "limit").unwrap_or(30).clamp(1, 50) as u64;
            let library = || col("is_vod").eq(true) & col("user_id").eq(user_id);

            let mut condition = library();
            if !genres.is_empty() {
                let any = genres
                    .iter()
                    .map(|genre| col("group").contains(genre) | info("genre").contains(genre))
                    .reduce(|any, matched| any | matched);
                condition &= any.unwrap_or_else(library);
            }
            // A null group counts as not matching, rather than `NOT LIKE`'s null excluding it
            for genre in &exclude {
                condition &= (col("group").is_null() | !col("group").contains(genre)) & !info("genre").contains(genre);
            }
            if let Some(year) = integer(&arguments, "year_min") {
                condition &= col("year").ge(year.to_string());
            }
            if let Some(year) = integer(&arguments, "year_max") {
                condition &= col("year").le(year.to_string());
            }
            if let Some(minimum) = arguments["min_rating"]
                .as_f64()
                .or_else(|| string(&arguments, "min_rating").and_then(|text| text.parse().ok()))
            {
                condition &= rating().ge(minimum);
            }
            if let Some(keyword) = string(&arguments, "keyword") {
                condition &= col("name").contains(&keyword)
                    | info("plot").contains(&keyword)
                    | info("cast").contains(&keyword)
                    | info("director").contains(&keyword);
            }

            let rows: Vec<MovieRow> = db::table("channels")
                .select(["id", "name", "year", "rating", "group", "info"])
                .filter(condition)
                // Rated first, as numbers (the column is text)
                .order_by(Expr::from(db::raw!("CASE WHEN rating ~ '^[0-9]+(\\.[0-9]+)?$' THEN 0 ELSE 1 END")).asc())
                .order_by(rating().desc())
                .order_by(col("year").desc())
                .limit(limit)
                .get()
                .await?;

            if rows.is_empty() {
                let groups: Vec<String> = db::table("channels")
                    .filter(library() & col("group").is_not_null() & col("group").ne(""))
                    .distinct()
                    .order_by(col("group").asc())
                    .pluck("group")
                    .await?;
                return Ok(format!(
                    "No VOD content found matching the given criteria.\n\nAvailable genres in this library: {}\n\nTip: Adjust your genre names to match those above and retry.",
                    groups.join(", ")
                ));
            }

            let mut lines = vec![format!("VOD Search - {} result(s)", rows.len()), String::new()];
            for (id, name, year, rating, group, info) in &rows {
                let field = |key: &str| {
                    info.as_ref()
                        .and_then(|info| info.get(key))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                };
                let genre = field("genre")
                    .or_else(|| group.clone())
                    .unwrap_or_else(|| "Unknown".into());
                let plot = field("plot").or_else(|| field("description")).unwrap_or_default();
                let plot = if plot.chars().count() > 100 {
                    format!("{}...", plot.chars().take(97).collect::<String>())
                } else {
                    plot
                };
                let rating = rating
                    .as_deref()
                    .filter(|rating| !rating.is_empty() && *rating != "0")
                    .map_or_else(
                        || "N/A".to_owned(),
                        |rating| format!("{:.1}", rating.parse::<f64>().unwrap_or(0.0)),
                    );
                let year = year
                    .as_deref()
                    .filter(|year| !year.is_empty() && *year != "0")
                    .unwrap_or("Unknown");
                lines.push(format!(
                    "ID: {id} | {} ({year}) | {genre} | Rating: {rating}",
                    name.as_deref().unwrap_or_default()
                ));
                if !plot.is_empty() {
                    lines.push(format!("  └─ {plot}"));
                }
            }
            lines.push(String::new());
            lines.push("Present this list to the user. Get their confirmation on which titles to add, then ask which network to add them to, and call network_content_bulk_add with the approved channel IDs.".into());
            Ok(lines.join("\n"))
        })
    }
}

/// The answer to a user who may not open the networks' pages.
const NOT_PERMITTED: &str = "The user doesn't have the permission to use Networks.";

/// The user's network `id`: its name and schedule type.
async fn network(id: i64, user_id: i64) -> laravel::Result<Option<(String, String, bool)>> {
    db::table("networks")
        .select(["name", "schedule_type", "auto_regenerate_schedule"])
        .filter(col("id").eq(id) & col("user_id").eq(user_id))
        .first()
        .await
}

pub struct NetworkBulkAdd;

const MAX_CHANNELS: usize = 200;

impl Tool for NetworkBulkAdd {
    fn name(&self) -> &'static str {
        "network_content_bulk_add"
    }

    fn label(&self) -> &'static str {
        "Add to a network"
    }

    fn description(&self, _: &Context) -> String {
        "Bulk-add VOD channels to a media network playlist. Use this after the user has confirmed a list of channel IDs from vod_content_search. Duplicate entries are detected and skipped automatically. Returns a summary of added vs skipped items. Always confirm with the user which network to add content to, and which titles they want - do not call this speculatively. Use the records tools on the Network resource if you need to find the network_id.".to_owned()
    }

    fn parameters(&self, _: &Context) -> Value {
        schema(
            json!({
                "network_id": {"type": "integer", "description": "The ID of the media network (playlist) to add content to."},
                "channel_ids": {"type": "array", "items": {"type": "integer"}, "description": "Array of channel IDs to add. Obtain these from vod_content_search results. Maximum 200 per call."},
                "weight": {"type": "integer", "description": "Scheduling weight for each item (default: 1). Higher values make the item play more often in weighted schedules."},
            }),
            &["network_id", "channel_ids"],
        )
    }

    fn approval(&self, _: &Value) -> Option<String> {
        Some(lang::get!("This adds content to a network playlist."))
    }

    fn run<'a>(&'a self, context: &'a Context, arguments: Value) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move {
            if !context.user.has_permission("use_integrations") {
                return Ok(NOT_PERMITTED.into());
            }
            let user_id = context.user.id;
            let network_id = integer(&arguments, "network_id").unwrap_or(0);
            let channel_ids: Vec<i64> = match &arguments["channel_ids"] {
                Value::Array(values) => values
                    .iter()
                    .filter_map(|value| integer(&json!({ "id": value }), "id"))
                    .filter(|id| *id != 0)
                    .collect(),
                Value::Null => Vec::new(),
                other => integer(&json!({ "id": other }), "id").into_iter().collect(),
            };
            let weight = integer(&arguments, "weight").unwrap_or(1).max(1);
            if channel_ids.is_empty() {
                return Ok("No channel IDs provided.".into());
            }
            if channel_ids.len() > MAX_CHANNELS {
                return Ok(format!(
                    "Too many channel IDs - maximum is {MAX_CHANNELS} per call. Split your list into batches."
                ));
            }
            let Some((name, schedule_type, _)) = network(network_id, user_id).await? else {
                return Ok(format!("Network #{network_id} not found or does not belong to you."));
            };

            let channels: Vec<(i64, Option<String>)> = db::table("channels")
                .select(["id", "name"])
                .filter(col("id").is_in(channel_ids.clone()) & col("user_id").eq(user_id))
                .get()
                .await?;
            let present: HashSet<i64> = db::table("network_content")
                .filter(col("network_id").eq(network_id) & col("contentable_type").eq(CHANNEL_CLASS))
                .filter(col("contentable_id").is_in(channels.iter().map(|(id, _)| *id).collect::<Vec<_>>()))
                .pluck::<i64>("contentable_id")
                .await?
                .into_iter()
                .collect();
            // `max('sort_order') ?? 0`
            let max = db::table("network_content")
                .filter(col("network_id").eq(network_id))
                .order_by(col("sort_order").desc())
                .value::<i32>("sort_order")
                .await?
                .unwrap_or(0);

            let (mut added, mut skipped, mut not_found) = (Vec::new(), Vec::new(), Vec::new());
            let mut seen = HashSet::new();
            for channel_id in &channel_ids {
                let Some((id, channel_name)) = channels.iter().find(|(id, _)| id == channel_id) else {
                    not_found.push(channel_id.to_string());
                    continue;
                };
                let channel_name = channel_name.clone().unwrap_or_default();
                if present.contains(id) || !seen.insert(*id) {
                    skipped.push(channel_name);
                    continue;
                }
                let now = fresh_timestamp().await?;
                db::table("network_content")
                    .insert(
                        Values::new()
                            .set("network_id", network_id)
                            .set("contentable_type", CHANNEL_CLASS)
                            .set("contentable_id", *id)
                            .set("sort_order", max + added.len() as i32 + 1)
                            .set("weight", weight)
                            .set("created_at", now)
                            .set("updated_at", now),
                    )
                    .await?;
                regenerate_after_change(network_id).await?;
                added.push(channel_name);
            }

            let mut lines = vec![
                format!("Network \"{name}\" updated."),
                String::new(),
                format!("Added: {} item(s)", added.len()),
            ];
            lines.extend(added.iter().map(|name| format!("  + {name}")));
            if !skipped.is_empty() {
                lines.push(String::new());
                lines.push(format!("Skipped (already in network): {}", skipped.len()));
                lines.extend(skipped.iter().map(|name| format!("  = {name}")));
            }
            if !not_found.is_empty() {
                lines.push(String::new());
                lines.push(format!("Not found (ID not in your library): {}", not_found.join(", ")));
            }
            if !added.is_empty() && matches!(schedule_type.as_str(), "sequential" | "shuffle") {
                lines.push(String::new());
                lines.push("A schedule regeneration has been queued automatically.".into());
            }
            Ok(lines.join("\n"))
        })
    }
}

pub struct NetworkPin;

const DAYS: [&str; 7] = [
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
];

impl Tool for NetworkPin {
    fn name(&self) -> &'static str {
        "network_content_pin"
    }

    fn label(&self) -> &'static str {
        "Pin to a timeslot"
    }

    fn description(&self, _: &Context) -> String {
        "Pin or unpin a content item in a network playlist to a specific day of the week and time. Use this to schedule \"play X every Friday at 8pm\" - the schedule generator will always place the content at that time. To clear a pin, omit pin_day_of_week and pin_time_of_day (or pass null). You must provide the network_content_id, which you can get by listing the network's content items.".to_owned()
    }

    fn parameters(&self, _: &Context) -> Value {
        schema(
            json!({
                "network_content_id": {"type": "integer", "description": "The ID of the NetworkContent record to pin. List the network's content to find this."},
                "pin_day_of_week": {"type": "string", "description": "Day of the week: monday, tuesday, wednesday, thursday, friday, saturday, sunday. Omit or null to clear the pin."},
                "pin_time_of_day": {"type": "string", "description": "Time in 24-hour HH:MM format, e.g. \"20:00\" for 8pm. Required when setting a pin."},
            }),
            &[],
        )
    }

    fn approval(&self, _: &Value) -> Option<String> {
        Some(lang::get!("This changes when content airs in a network schedule."))
    }

    fn run<'a>(&'a self, context: &'a Context, arguments: Value) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move {
            if !context.user.has_permission("use_integrations") {
                return Ok(NOT_PERMITTED.into());
            }
            let id = integer(&arguments, "network_content_id").unwrap_or(0);
            // `isset()`: a present value, even an empty one, sets the pin
            let present = |name: &str| !arguments[name].is_null();
            let day = present("pin_day_of_week")
                .then(|| string(&arguments, "pin_day_of_week").unwrap_or_default().to_lowercase());
            let time = present("pin_time_of_day").then(|| string(&arguments, "pin_time_of_day").unwrap_or_default());
            if id == 0 {
                return Ok("Error: network_content_id is required.".into());
            }
            if let Some(day) = &day
                && !DAYS.contains(&day.as_str())
            {
                return Ok(format!("Error: pin_day_of_week must be one of: {}.", DAYS.join(", ")));
            }
            let valid_time = |time: &str| {
                let bytes = time.as_bytes();
                bytes.len() == 5 && bytes[2] == b':' && [0, 1, 3, 4].iter().all(|index| bytes[*index].is_ascii_digit())
            };
            if day.is_some() && !time.as_deref().is_some_and(valid_time) {
                return Ok(
                    "Error: pin_time_of_day is required when setting a pin. Use HH:MM format, e.g. \"20:00\".".into(),
                );
            }
            let Some(item) = NetworkContent::query()
                .filter(NetworkContent::id.eq(id))
                .first()
                .await?
            else {
                return Ok(format!("Error: Network content item {id} not found."));
            };
            let Some((name, _, auto_regenerate)) = network(item.network_id, context.user.id).await? else {
                return Ok("Error: Network not found or you do not have access to it.".into());
            };

            let pin = match (day, time) {
                (Some(day), Some(time)) => Some((day, time)),
                _ => None,
            };
            let (pin_day, pin_time) = match &pin {
                Some((day, time)) => (Some(day.clone()), Some(time.clone())),
                None => (None, None),
            };
            let changed = pin_day != item.pin_day_of_week || pin_time != item.pin_time_of_day;
            if changed {
                db::table("network_content")
                    .filter(col("id").eq(item.id))
                    .update(
                        Values::new()
                            .set("pin_day_of_week", pin_day)
                            .set("pin_time_of_day", pin_time)
                            .set("updated_at", fresh_timestamp().await?),
                    )
                    .await?;
                regenerate_after_change(item.network_id).await?;
            }

            let title = item_title(&item).await?;
            let Some((day, time)) = pin else {
                return Ok(format!(
                    "Cleared pin for \"{title}\" in network \"{name}\". It will now play in normal rotation."
                ));
            };
            let note = if auto_regenerate {
                " The schedule will be regenerated automatically."
            } else {
                " The schedule will be regenerated on the next manual generation."
            };
            let mut days = day.clone();
            days[..1].make_ascii_uppercase();
            Ok(format!(
                "Pinned \"{title}\" to {days}s at {time} in network \"{name}\".{note}"
            ))
        })
    }
}
