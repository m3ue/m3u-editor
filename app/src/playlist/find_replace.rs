//! The Find & Replace jobs and their resets, queued from the editor's tables:
//! `ChannelFindAndReplace`, `SeriesFindAndReplace`, `GroupFindAndReplace`,
//! `CategoryFindAndReplace`, `EpgChannelFindAndReplace` and the `*FindAndReplaceReset` jobs.
//! A playlist's saved rules (`RunPlaylistFindReplaceRules`, see `playlist_rules`) run the same
//! replacements over one playlist's rows.

use std::time::Instant;

use futures_util::stream::BoxStream;
use futures_util::{StreamExt, TryStreamExt};
use laravel::db::AssertSqlSafe;
use laravel::db::{Builder, Condition, Values, col};
use laravel::model::Model;
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};

use crate::models::{Category, Channel, EpgChannelCustom, Group, Series};
use crate::playlist::import::sql;
use crate::support::{app_time, json, pcre::Pattern, strings};

/// Rows read (and ids updated) per chunk, as the PHP jobs' `chunkById(1000)` and
/// `array_chunk($ids, 1000)`.
const CHUNK: usize = 1000;

/// The rows a job reads, as its query filters them: each filter left out when `None`, as the
/// PHP jobs' `->when()`s do (the editor resolves them, e.g. no playlist filter for "all
/// playlists"). `ids` is a selection (a bulk action's ids, or the keys of the collection the job
/// was given), read by id 1000 at a time without the other filters, as the PHP jobs do.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Scope {
    #[serde(default)]
    pub ids: Option<Vec<i64>>,
    #[serde(default)]
    pub user_id: Option<i64>,
    #[serde(default)]
    pub playlist_id: Option<i64>,
    #[serde(default)]
    pub epg_id: Option<i64>,
    #[serde(default)]
    pub series_id: Option<i64>,
    #[serde(default)]
    pub is_vod: Option<bool>,
    #[serde(default)]
    pub group_type: Option<String>,
}

impl Scope {
    /// One playlist's rows, as the playlist rules read them.
    pub fn playlist(playlist_id: i64, user_id: i64) -> Self {
        Self {
            user_id: Some(user_id),
            playlist_id: Some(playlist_id),
            ..Self::default()
        }
    }
}

/// What the editor queued: one Find & Replace job (or its reset) and its properties.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    /// `channels`, `series`, `groups`, `categories` or `epg_channels`.
    pub target: String,
    #[serde(default)]
    pub reset: bool,
    /// The column to edit (or reset); groups and categories always edit `name`.
    #[serde(default)]
    pub column: Option<String>,
    #[serde(default)]
    pub use_regex: bool,
    #[serde(default)]
    pub find_replace: String,
    #[serde(default)]
    pub replace_with: String,
    #[serde(default)]
    pub scope: Scope,
}

/// The job's count and duration, for the editor's notification.
#[derive(Debug, Default, Serialize)]
pub struct Counts {
    pub updated: u64,
    pub completed_in: f64,
}

/// Run one Find & Replace job (or its reset).
pub async fn run(options: &Options, timezone: &TimeZone) -> Result<Counts, String> {
    let started = Instant::now();
    let scope = &options.scope;
    let column = options.column.as_deref().unwrap_or("title");

    let updated = if options.reset {
        match options.target.as_str() {
            "channels" => reset_channels(scope, column, timezone).await,
            "groups" => reset_names::<Group>(scope, timezone).await,
            "categories" => reset_names::<Category>(scope, timezone).await,
            "epg_channels" => reset_epg_channels(scope, column, timezone).await,
            target => Err(format!("unknown find & replace reset target: {target}")),
        }
    } else {
        let replacer = Replacer::new(&options.find_replace, &options.replace_with, options.use_regex)?;
        match options.target.as_str() {
            "channels" => channels(scope, column, &replacer, timezone).await,
            "series" => names("series", column, scope, &replacer, true, timezone).await,
            "groups" => names("groups", "name", scope, &replacer, false, timezone).await,
            "categories" => names("categories", "name", scope, &replacer, false, timezone).await,
            "epg_channels" => epg_channels(scope, column, &replacer, timezone).await,
            target => Err(format!("unknown find & replace target: {target}")),
        }
    }?;

    Ok(Counts {
        updated,
        completed_in: (started.elapsed().as_secs_f64() * 100.0).round() / 100.0,
    })
}

/// The replacement a find & replace makes in one value, or `None` to leave it alone.
pub struct Replacer {
    find: String,
    replace: String,
    pattern: Option<Pattern>,
}

impl Replacer {
    /// The job's matcher. An invalid regex fails the job, as PHP's warning does.
    pub fn new(find: &str, replace: &str, use_regex: bool) -> Result<Self, String> {
        let pattern = if use_regex {
            Some(Pattern::from_user_input(find, "ui").map_err(|error| format!("preg_match(): {error}"))?)
        } else {
            None
        };
        Ok(Self {
            find: find.to_string(),
            replace: replace.to_string(),
            pattern,
        })
    }

    /// `preg_match()` + `preg_replace()`, or `stristr()` + `str_ireplace()`. `None` when the
    /// value doesn't match, the replacement fails, or nothing changes.
    pub fn apply(&self, value: &str) -> Option<String> {
        let replaced = match &self.pattern {
            Some(pattern) => {
                if !pattern.is_match(value) {
                    return None;
                }
                pattern.replace_all(value, &self.replace)?
            }
            None => {
                // `stristr()` returns the rest of the value from the match, and a rest of
                // "0" is falsy, so PHP skips that value as if there were no match
                let haystack = value.to_ascii_lowercase();
                let at = haystack.find(&self.find.to_ascii_lowercase())?;
                if strings::falsy(&value[at..]) {
                    return None;
                }
                strings::str_ireplace(&self.find, &self.replace, value)
            }
        };
        (replaced != value).then_some(replaced)
    }
}

/// The scope's rows a page at a time: a selection by id in chunks of 1000 (`array_chunk()` then
/// `whereKey()`), otherwise `chunkById(1000)` over the filtered query.
fn pages<M: Model>(
    query: Builder<M>,
    ids: Option<&[i64]>,
    by_id: fn(Vec<i64>) -> Condition,
) -> BoxStream<'static, laravel::Result<Vec<M>>> {
    match ids {
        Some(ids) => {
            let chunks: Vec<Vec<i64>> = ids.chunks(CHUNK).map(<[i64]>::to_vec).collect();
            futures_util::stream::iter(chunks)
                .then(move |chunk| query.clone().filter(by_id(chunk)).get())
                .boxed()
        }
        None => query.chunk_by_id(CHUNK as u64),
    }
}

/// `Channel::query()` for the scope. The model's `ExcludeAioFailoverClonesScope` applies to the
/// selection too.
fn channel_query(scope: &Scope) -> Builder<Channel> {
    let mut query = Channel::query().filter(Channel::is_aio_failover_clone.eq(false));
    if scope.ids.is_none() {
        if let Some(user_id) = scope.user_id {
            query = query.filter(Channel::user_id.eq(user_id));
        }
        if let Some(playlist_id) = scope.playlist_id {
            query = query.filter(Channel::playlist_id.eq(playlist_id));
        }
        if let Some(is_vod) = scope.is_vod {
            query = query.filter(Channel::is_vod.eq(is_vod));
        }
    }
    query
}

/// The column a channel find & replace writes: `logo` edits the user's override of the
/// provider's `logo_internal`, the `info` keys edit the JSON in place, everything else edits
/// its `_custom` override.
fn channel_custom_column(column: &str) -> String {
    match column {
        "logo" => "logo".to_string(),
        _ if column.starts_with("info->") => column.to_string(),
        _ => format!("{column}_custom"),
    }
}

/// `ChannelFindAndReplace`.
pub async fn channels(scope: &Scope, column: &str, replacer: &Replacer, timezone: &TimeZone) -> Result<u64, String> {
    let json_key = column.strip_prefix("info->");
    let custom_column = channel_custom_column(column);

    let mut updated = 0;
    let mut pages = pages(channel_query(scope), scope.ids.as_deref(), |ids| Channel::id.is_in(ids));
    while let Some(channels) = pages.try_next().await.map_err(|error| error.to_string())? {
        let mut ids = Vec::new();
        let mut values = Vec::new();
        for channel in channels {
            let value = match json_key {
                // `$channel->info['description' or 'genre']`
                Some(key) => {
                    let key = if key == "description" { "description" } else { "genre" };
                    channel
                        .info
                        .as_ref()
                        .and_then(|info| info.get(key))
                        .filter(|value| !value.is_null())
                        .map(json::to_string)
                }
                None => {
                    let (provider, custom) = channel_columns(&channel, column);
                    custom.or(provider)
                }
            };
            let Some(value) = value.filter(|value| !strings::falsy(value)) else {
                continue;
            };
            if let Some(replaced) = replacer.apply(&value) {
                ids.push(channel.id);
                values.push(replaced);
            }
        }
        if !ids.is_empty() {
            let set = match json_key {
                Some(key) => format!(
                    "\"info\" = jsonb_set(coalesce(\"info\", '{{}}'), '{{{}}}', to_jsonb(\"updates\".\"value\"))",
                    key.replace('\'', "''")
                ),
                None => format!("\"{custom_column}\" = \"updates\".\"value\""),
            };
            updated += batch_update("channels", &set, &ids, &values, timezone)
                .await
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(updated)
}

/// A channel's provider value and its override for a find & replace column (`None` for a column
/// the model doesn't have, which PHP reads as null).
fn channel_columns(channel: &Channel, column: &str) -> (Option<String>, Option<String>) {
    match column {
        "title" => (channel.title.clone(), channel.title_custom.clone()),
        "name" => (channel.name.clone(), channel.name_custom.clone()),
        "logo" => (channel.logo_internal.clone(), channel.logo.clone()),
        "url" => (channel.url.clone(), channel.url_custom.clone()),
        _ => (None, None),
    }
}

/// `performBatchUpdate()`: one `UPDATE … SET column = CASE id …` per chunk, which PHP runs with
/// `DB::statement()`; here the ids and values are bound instead of quoted into the SQL.
async fn batch_update(
    table: &str,
    set: &str,
    ids: &[i64],
    values: &[String],
    timezone: &TimeZone,
) -> laravel::Result<u64> {
    sql::connection()?
        .query(AssertSqlSafe(format!(
            "update \"{table}\" set {set}, \"updated_at\" = $3::timestamp \
             from unnest($1::bigint[], $2::text[]) as \"updates\"(\"id\", \"value\") where \"{table}\".\"id\" = \"updates\".\"id\""
        )))
        .bind(sql::int_array(ids))
        .bind(sql::text_array(values.iter().map(Some)))
        // The wall clock as text
        .bind(
            app_time::column(app_time::instant(), timezone)
                .strftime("%Y-%m-%d %H:%M:%S")
                .to_string(),
        )
        .update()
        .await
}

/// `SeriesFindAndReplace`, `GroupFindAndReplace` and `CategoryFindAndReplace`: the column edited
/// in place. Group and category names are never blanked; a series value may be.
pub async fn names(
    table: &str,
    column: &str,
    scope: &Scope,
    replacer: &Replacer,
    allow_empty: bool,
    timezone: &TimeZone,
) -> Result<u64, String> {
    let error = |error: laravel::Error| error.to_string();
    let selection = scope.ids.as_deref();
    let mut updated = 0;

    macro_rules! each_page {
        ($pages:expr, |$row:ident| $value:expr) => {{
            let mut pages = $pages;
            while let Some(page) = pages.try_next().await.map_err(error)? {
                let page = page.into_iter().map(|$row| ($row.id, $value)).collect();
                updated += replace_page(table, column, page, replacer, allow_empty, timezone).await?;
            }
        }};
    }

    match table {
        "series" => {
            let mut query = Series::query();
            if selection.is_none() {
                if let Some(user_id) = scope.user_id {
                    query = query.filter(Series::user_id.eq(user_id));
                }
                if let Some(series_id) = scope.series_id {
                    query = query.filter(Series::id.eq(series_id));
                }
                if let Some(playlist_id) = scope.playlist_id {
                    query = query.filter(Series::playlist_id.eq(playlist_id));
                }
            }
            each_page!(
                pages(query, selection, |ids| Series::id.is_in(ids)),
                |series| match column {
                    "name" => series.name,
                    "genre" => series.genre,
                    "plot" => series.plot,
                    _ => None,
                }
            );
        }
        "groups" => {
            // The model's SoftDeletes scope applies to the selection too
            let mut query = Group::query().filter(Group::deleted_at.is_null());
            if selection.is_none() {
                if let Some(user_id) = scope.user_id {
                    query = query.filter(Group::user_id.eq(user_id));
                }
                if let Some(playlist_id) = scope.playlist_id {
                    query = query.filter(Group::playlist_id.eq(playlist_id));
                }
                if let Some(group_type) = scope.group_type.clone() {
                    query = query.filter(Group::kind.eq(group_type));
                }
            }
            each_page!(pages(query, selection, |ids| Group::id.is_in(ids)), |group| group.name);
        }
        _ => {
            let mut query = Category::query();
            if selection.is_none() {
                if let Some(user_id) = scope.user_id {
                    query = query.filter(Category::user_id.eq(user_id));
                }
                if let Some(playlist_id) = scope.playlist_id {
                    query = query.filter(Category::playlist_id.eq(playlist_id));
                }
            }
            each_page!(pages(query, selection, |ids| Category::id.is_in(ids)), |category| {
                category.name
            });
        }
    }
    Ok(updated)
}

/// One page of (id, value) rows replaced in place.
async fn replace_page(
    table: &str,
    column: &str,
    page: Vec<(i64, Option<String>)>,
    replacer: &Replacer,
    allow_empty: bool,
    timezone: &TimeZone,
) -> Result<u64, String> {
    let mut ids = Vec::new();
    let mut values = Vec::new();
    for (id, value) in page {
        let Some(value) = value.filter(|value| !strings::falsy(value)) else {
            continue;
        };
        if let Some(replaced) = replacer.apply(&value)
            && (allow_empty || !replaced.is_empty())
        {
            ids.push(id);
            values.push(replaced);
        }
    }
    if ids.is_empty() {
        return Ok(0);
    }
    let set = format!("\"{column}\" = \"updates\".\"value\"");
    batch_update(table, &set, &ids, &values, timezone)
        .await
        .map_err(|error| error.to_string())
}

/// `EpgChannelFindAndReplace`: the column's `_custom` override, from the override or else the
/// provider value, on the user's channels (the job names them since every EPG's channels, not
/// every user's, are what "All EPGs" means).
async fn epg_channels(scope: &Scope, column: &str, replacer: &Replacer, timezone: &TimeZone) -> Result<u64, String> {
    let custom_column = epg_custom_column(column)?;
    let query = epg_channel_scope(scope);

    let mut updated = 0;
    let mut pages = pages(query, scope.ids.as_deref(), |ids| EpgChannelCustom::id.is_in(ids));
    while let Some(channels) = pages.try_next().await.map_err(|error| error.to_string())? {
        let mut ids = Vec::new();
        let mut values = Vec::new();
        for channel in channels {
            let (provider, custom) = match column {
                "name" => (Some(channel.name), channel.name_custom),
                "display_name" => (channel.display_name, channel.display_name_custom),
                _ => (channel.icon, channel.icon_custom),
            };
            let Some(value) = custom.or(provider).filter(|value| !strings::falsy(value)) else {
                continue;
            };
            if let Some(replaced) = replacer.apply(&value) {
                ids.push(channel.id);
                values.push(replaced);
            }
        }
        if !ids.is_empty() {
            let set = format!("\"{custom_column}\" = \"updates\".\"value\"");
            updated += batch_update("epg_channels", &set, &ids, &values, timezone)
                .await
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(updated)
}

/// An EPG channel find & replace column's override (the jobs offer icon, name and display name).
fn epg_custom_column(column: &str) -> Result<String, String> {
    match column {
        "icon" | "name" | "display_name" => Ok(format!("{column}_custom")),
        _ => Err(format!("unknown EPG channel column: {column}")),
    }
}

/// `ChannelFindAndReplaceReset`: the column's override cleared. A selection is reset through
/// `DB::table()` (no model scope); otherwise the scope's channels with an override are read by
/// id and reset 1000 at a time.
async fn reset_channels(scope: &Scope, column: &str, timezone: &TimeZone) -> Result<u64, String> {
    let custom_column = match column {
        "logo" => "logo".to_string(),
        "title" | "name" | "url" => format!("{column}_custom"),
        _ => return Err(format!("unknown channel reset column: {column}")),
    };
    let error = |error: laravel::Error| error.to_string();
    let cleared = || {
        Values::new()
            .set(custom_column.as_str(), None::<String>)
            .set("updated_at", app_time::now(timezone))
    };

    let mut updated = 0;
    if let Some(ids) = &scope.ids {
        for chunk in ids.chunks(CHUNK) {
            updated += Channel::query()
                .filter(Channel::id.is_in(chunk.iter().copied()) & col(custom_column.as_str()).is_not_null())
                .update_values(cleared())
                .await
                .map_err(error)?;
        }
        return Ok(updated);
    }

    let mut pages = channel_query(scope)
        .filter(col(custom_column.as_str()).is_not_null())
        .chunk_by_id(CHUNK as u64);
    while let Some(channels) = pages.try_next().await.map_err(error)? {
        let ids: Vec<i64> = channels.iter().map(|channel| channel.id).collect();
        updated += Channel::query()
            .filter(Channel::id.is_in(ids))
            .update_values(cleared())
            .await
            .map_err(error)?;
    }
    Ok(updated)
}

/// The rows `GroupFindAndReplaceReset` and `CategoryFindAndReplaceReset` read, and their reset
/// filter.
trait NameReset: Model {
    fn all() -> Builder<Self>;
    fn query_for(scope: &Scope) -> Builder<Self>;
    fn by_id(ids: Vec<i64>) -> Condition;
    fn key(&self) -> i64;
    /// The collection filter (`! $group->custom && $group->name !== $group->name_internal`).
    fn renamed(&self) -> bool;
    /// The query's filter (`->where('custom', false)->whereColumn('name', '!=', 'name_internal')`).
    fn renamed_filter() -> Condition;
}

impl NameReset for Group {
    fn all() -> Builder<Self> {
        Group::query()
    }

    fn query_for(scope: &Scope) -> Builder<Self> {
        // The model's SoftDeletes scope
        let mut query = Group::query().filter(Group::deleted_at.is_null());
        if scope.ids.is_none() {
            if let Some(user_id) = scope.user_id {
                query = query.filter(Group::user_id.eq(user_id));
            }
            if let Some(playlist_id) = scope.playlist_id {
                query = query.filter(Group::playlist_id.eq(playlist_id));
            }
            if let Some(group_type) = scope.group_type.clone() {
                query = query.filter(Group::kind.eq(group_type));
            }
        }
        query
    }

    fn by_id(ids: Vec<i64>) -> Condition {
        Group::id.is_in(ids)
    }

    fn key(&self) -> i64 {
        self.id
    }

    fn renamed(&self) -> bool {
        !self.custom && self.name != self.name_internal
    }

    fn renamed_filter() -> Condition {
        Group::custom.eq(false) & col("name").ne(col("name_internal"))
    }
}

impl NameReset for Category {
    fn all() -> Builder<Self> {
        Category::query()
    }

    fn query_for(scope: &Scope) -> Builder<Self> {
        let mut query = Category::query();
        if scope.ids.is_none() {
            if let Some(user_id) = scope.user_id {
                query = query.filter(Category::user_id.eq(user_id));
            }
            if let Some(playlist_id) = scope.playlist_id {
                query = query.filter(Category::playlist_id.eq(playlist_id));
            }
        }
        query
    }

    fn by_id(ids: Vec<i64>) -> Condition {
        Category::id.is_in(ids)
    }

    fn key(&self) -> i64 {
        self.id
    }

    fn renamed(&self) -> bool {
        self.name != self.name_internal
    }

    fn renamed_filter() -> Condition {
        col("name").ne(col("name_internal"))
    }
}

/// `GroupFindAndReplaceReset` and `CategoryFindAndReplaceReset`: each renamed row's name set
/// back to its provider name. A selection is filtered as PHP filters the collection (nulls
/// compare with `!==`); otherwise the query filters with SQL (where nulls never differ).
async fn reset_names<M: NameReset>(scope: &Scope, timezone: &TimeZone) -> Result<u64, String> {
    let error = |error: laravel::Error| error.to_string();
    let mut query = M::query_for(scope);
    if scope.ids.is_none() {
        query = query.filter(M::renamed_filter());
    }

    let mut updated = 0;
    let mut pages = pages(query, scope.ids.as_deref(), M::by_id);
    while let Some(rows) = pages.try_next().await.map_err(error)? {
        let ids: Vec<i64> = rows
            .iter()
            .filter(|row| scope.ids.is_none() || row.renamed())
            .map(M::key)
            .collect();
        if ids.is_empty() {
            continue;
        }
        updated += M::all()
            .filter(M::by_id(ids))
            .update_values(
                Values::new()
                    .set("name", col("name_internal"))
                    .set("updated_at", app_time::now(timezone)),
            )
            .await
            .map_err(error)?;
    }
    Ok(updated)
}

/// `EpgChannelFindAndReplaceReset`: the column's override cleared, for the scope's EPG channels
/// that have one (not scoped to the user, as the PHP job isn't).
/// The EPG channels a job reads without a selection: the user's, of one EPG or all of them.
fn epg_channel_scope(scope: &Scope) -> laravel::db::Builder<EpgChannelCustom> {
    let mut query = EpgChannelCustom::query();
    if scope.ids.is_none() {
        if let Some(user_id) = scope.user_id {
            query = query.filter(EpgChannelCustom::user_id.eq(user_id));
        }
        if let Some(epg_id) = scope.epg_id {
            query = query.filter(EpgChannelCustom::epg_id.eq(epg_id));
        }
    }
    query
}

async fn reset_epg_channels(scope: &Scope, column: &str, timezone: &TimeZone) -> Result<u64, String> {
    let custom_column = epg_custom_column(column)?;
    let error = |error: laravel::Error| error.to_string();
    let mut query = epg_channel_scope(scope);
    if scope.ids.is_none() {
        query = query.filter(col(custom_column.as_str()).is_not_null());
    }

    let mut updated = 0;
    let mut pages = pages(query, scope.ids.as_deref(), |ids| EpgChannelCustom::id.is_in(ids));
    while let Some(channels) = pages.try_next().await.map_err(error)? {
        let ids: Vec<i64> = channels
            .iter()
            .filter(|channel| {
                scope.ids.is_none()
                    || match column {
                        "name" => channel.name_custom.is_some(),
                        "display_name" => channel.display_name_custom.is_some(),
                        _ => channel.icon_custom.is_some(),
                    }
            })
            .map(|channel| channel.id)
            .collect();
        if ids.is_empty() {
            continue;
        }
        updated += EpgChannelCustom::query()
            .filter(EpgChannelCustom::id.is_in(ids))
            .update_values(
                Values::new()
                    .set(custom_column.as_str(), None::<String>)
                    .set("updated_at", app_time::now(timezone)),
            )
            .await
            .map_err(error)?;
    }
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_like_the_php_jobs() {
        let plain = Replacer::new("HD", "", false).unwrap();
        assert_eq!(plain.apply("CNN hd").as_deref(), Some("CNN "));
        assert_eq!(plain.apply("CNN"), None);

        // stristr("Channel 10", "1") is "10": truthy, so it replaces
        assert_eq!(
            Replacer::new("1", "X", false).unwrap().apply("Channel 10").as_deref(),
            Some("Channel X0")
        );
        // stristr("Channel 0", "0") is "0": falsy, so PHP skips the value
        assert_eq!(Replacer::new("0", "X", false).unwrap().apply("Channel 0"), None);

        // An empty or "0" replacement is a value to store, not a skip (#1696, #1778, #1861)
        assert_eq!(
            Replacer::new("Unknown", "", false).unwrap().apply("Unknown").as_deref(),
            Some("")
        );
        assert_eq!(
            Replacer::new("Unknown", "0", false)
                .unwrap()
                .apply("Unknown")
                .as_deref(),
            Some("0")
        );
        assert_eq!(
            Replacer::new("^Unknown$", "", true)
                .unwrap()
                .apply("Unknown")
                .as_deref(),
            Some("")
        );
        // A "0" Find runs (the saved-rule runner skips only an empty one, #1753)
        assert_eq!(
            Replacer::new("0", "X", false).unwrap().apply("Zone0 Tail").as_deref(),
            Some("ZoneX Tail")
        );

        let regex = Replacer::new("^US\\| ", "", true).unwrap();
        assert_eq!(regex.apply("us| News").as_deref(), Some("News"));
        assert!(Replacer::new("(", "", true).is_err());
    }

    #[test]
    fn channel_overrides() {
        assert_eq!(channel_custom_column("logo"), "logo");
        assert_eq!(channel_custom_column("info->genre"), "info->genre");
        assert_eq!(channel_custom_column("title"), "title_custom");
        assert!(epg_custom_column("channel_id").is_err());
    }
}
