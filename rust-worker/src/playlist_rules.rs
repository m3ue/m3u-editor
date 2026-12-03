//! A playlist's saved rules, as the sync pipeline runs them:
//!
//! - `RunPlaylistFindReplaceRules`, through the `ChannelFindAndReplace`,
//!   `SeriesFindAndReplace`, `GroupFindAndReplace` and `CategoryFindAndReplace` jobs.
//! - `RunPlaylistChannelEnableDisableRules`.
//!
//! The editor sends the rules and gets the counts back for its notifications.

use std::time::Instant;

use laravel::db::sqlx::{self, PgPool};
use laravel::model::update;
use laravel::stream::TryStreamExt;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::models::{Category, Channel, Group, Series};
use crate::php;
use crate::php_time;
use crate::playlist_import::sql;
use crate::playlist_import::xtream::wall_clock;
use crate::preg::Pattern;

/// Rows read per chunk, as the PHP jobs' `chunkById(1000)`.
const CHUNK: i64 = 1000;

/// One of the playlist's `find_replace_rules`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FindReplaceRule {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub use_regex: Option<bool>,
    #[serde(default)]
    pub column: Option<String>,
    #[serde(default)]
    pub find_replace: Option<String>,
    #[serde(default)]
    pub replace_with: Option<String>,
}

/// How many rules of each target ran, for the editor's summary notification.
#[derive(Debug, Default, Serialize)]
pub struct FindReplaceCounts {
    pub live_channels: u32,
    pub vod_channels: u32,
    pub series: u32,
    pub live_groups: u32,
    pub vod_groups: u32,
    pub categories: u32,
    pub completed_in: f64,
}

/// The replacement a find & replace rule makes in one value, or `None` to leave it alone.
struct Replacer {
    find: String,
    replace: String,
    pattern: Option<Pattern>,
}

impl Replacer {
    /// A rule's matcher. An invalid regex fails the job, as PHP's warning does.
    fn new(find: &str, replace: &str, use_regex: bool) -> Result<Self, String> {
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
    fn apply(&self, value: &str) -> Option<String> {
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
                if php::falsy(&value[at..]) {
                    return None;
                }
                php::str_ireplace(&self.find, &self.replace, value)
            }
        };
        (replaced != value).then_some(replaced)
    }
}

/// `RunPlaylistFindReplaceRules::handle()` for the playlist's enabled rules, in order.
pub async fn find_replace(
    playlist_id: i64,
    user_id: i64,
    rules: &[FindReplaceRule],
    timezone: &TimeZone,
) -> Result<FindReplaceCounts, String> {
    let pool = sql::pool().await.map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut counts = FindReplaceCounts::default();

    for rule in rules.iter().filter(|rule| rule.enabled) {
        let find = rule.find_replace.clone().unwrap_or_default();
        // "0" is a valid Find value: only an empty one is skipped
        if find.is_empty() {
            continue;
        }
        let replacer = Replacer::new(
            &find,
            rule.replace_with.as_deref().unwrap_or(""),
            rule.use_regex.unwrap_or(true),
        )?;
        let target = rule.target.as_deref().unwrap_or("channels");

        let result = match target {
            "channels" | "vod_channels" => {
                let column = rule.column.as_deref().unwrap_or("title");
                let counted = if target == "channels" {
                    &mut counts.live_channels
                } else {
                    &mut counts.vod_channels
                };
                *counted += 1;
                channels(
                    &pool,
                    playlist_id,
                    user_id,
                    target == "vod_channels",
                    column,
                    &replacer,
                    timezone,
                )
                .await
            }
            "series" => {
                counts.series += 1;
                let column = rule.column.as_deref().unwrap_or("name");
                names(
                    &pool,
                    "series",
                    column,
                    playlist_id,
                    user_id,
                    None,
                    &replacer,
                    true,
                    timezone,
                )
                .await
            }
            "groups" | "vod_groups" => {
                let group_type = if target == "groups" { "live" } else { "vod" };
                let counted = if target == "groups" {
                    &mut counts.live_groups
                } else {
                    &mut counts.vod_groups
                };
                *counted += 1;
                names(
                    &pool,
                    "groups",
                    "name",
                    playlist_id,
                    user_id,
                    Some(group_type),
                    &replacer,
                    false,
                    timezone,
                )
                .await
            }
            "categories" => {
                counts.categories += 1;
                names(
                    &pool,
                    "categories",
                    "name",
                    playlist_id,
                    user_id,
                    None,
                    &replacer,
                    false,
                    timezone,
                )
                .await
            }
            _ => Ok(0),
        };
        result?;
    }

    counts.completed_in = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
    Ok(counts)
}

fn now(timezone: &TimeZone) -> String {
    wall_clock(Timestamp::now(), timezone)
}

/// `ChannelFindAndReplace` for one playlist's live or VOD channels: read through the Channel
/// model 1000 at a time by id, as `Channel::query()->chunkById(1000)` does.
async fn channels(
    pool: &PgPool,
    playlist_id: i64,
    user_id: i64,
    is_vod: bool,
    column: &str,
    replacer: &Replacer,
    timezone: &TimeZone,
) -> Result<u64, String> {
    // `logo` edits the user's override of the provider's `logo_internal`; the `info` keys edit
    // the JSON in place; everything else edits its `_custom` override
    let json_key = column.strip_prefix("info->");
    let custom_column = match (column, json_key) {
        ("logo", _) => "logo".to_string(),
        (_, Some(_)) => column.to_string(),
        _ => format!("{column}_custom"),
    };

    let mut updated = 0;
    let mut pages = Channel::query()
        .filter(
            Channel::user_id.eq(user_id)
                & Channel::playlist_id.eq(playlist_id)
                & Channel::is_vod.eq(is_vod)
                & Channel::is_aio_failover_clone.eq(false),
        )
        .chunk_by_id(CHUNK as u64);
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
                        .map(php::to_string)
                }
                None => {
                    let (provider, custom) = channel_columns(&channel, column);
                    custom.or(provider)
                }
            };
            let Some(value) = value.filter(|value| !php::falsy(value)) else {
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
            updated += batch_update(pool, "channels", &set, &ids, &values, timezone)
                .await
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(updated)
}

/// A channel's provider value and its `_custom` override for a rule column.
fn channel_columns(channel: &Channel, column: &str) -> (Option<String>, Option<String>) {
    match column {
        "title" => (channel.title.clone(), channel.title_custom.clone()),
        "name" => (channel.name.clone(), channel.name_custom.clone()),
        "logo" => (channel.logo_internal.clone(), channel.logo.clone()),
        _ => (None, None),
    }
}

/// `performBatchUpdate()`: one `UPDATE … SET column = CASE id …` per chunk, which PHP runs with
/// `DB::statement()`; here the ids and values are bound instead of quoted into the SQL.
async fn batch_update(
    pool: &PgPool,
    table: &str,
    set: &str,
    ids: &[i64],
    values: &[String],
    timezone: &TimeZone,
) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(sqlx::AssertSqlSafe(format!(
        "update \"{table}\" set {set}, \"updated_at\" = $3::timestamp \
         from unnest($1::bigint[], $2::text[]) as \"updates\"(\"id\", \"value\") where \"{table}\".\"id\" = \"updates\".\"id\""
    )))
    .bind(ids)
    .bind(values)
    .bind(now(timezone))
    .execute(pool)
    .await?
    .rows_affected())
}

/// `SeriesFindAndReplace`, `GroupFindAndReplace` and `CategoryFindAndReplace`: the column
/// edited in place, read through each model 1000 at a time by id. Group and category names are
/// never blanked; a series value may be.
#[allow(clippy::too_many_arguments)]
async fn names(
    pool: &PgPool,
    table: &str,
    column: &str,
    playlist_id: i64,
    user_id: i64,
    group_type: Option<&str>,
    replacer: &Replacer,
    allow_empty: bool,
    timezone: &TimeZone,
) -> Result<u64, String> {
    let error = |error: laravel::Error| error.to_string();
    // (id, value) pages, as each model reads them
    let mut rows: Vec<Vec<(i64, Option<String>)>> = Vec::new();
    match table {
        "series" => {
            let mut pages = Series::query()
                .filter(Series::user_id.eq(user_id) & Series::playlist_id.eq(playlist_id))
                .chunk_by_id(CHUNK as u64);
            while let Some(page) = pages.try_next().await.map_err(error)? {
                rows.push(
                    page.into_iter()
                        .map(|series| {
                            let value = match column {
                                "genre" => series.genre,
                                "plot" => series.plot,
                                _ => series.name,
                            };
                            (series.id, value)
                        })
                        .collect(),
                );
            }
        }
        "groups" => {
            let mut pages = Group::query()
                .filter(Group::user_id.eq(user_id) & Group::playlist_id.eq(playlist_id) & Group::deleted_at.is_null())
                .filter(Group::kind.eq(group_type.unwrap_or("live")))
                .chunk_by_id(CHUNK as u64);
            while let Some(page) = pages.try_next().await.map_err(error)? {
                rows.push(page.into_iter().map(|group| (group.id, group.name)).collect());
            }
        }
        _ => {
            let mut pages = Category::query()
                .filter(Category::user_id.eq(user_id) & Category::playlist_id.eq(playlist_id))
                .chunk_by_id(CHUNK as u64);
            while let Some(page) = pages.try_next().await.map_err(error)? {
                rows.push(page.into_iter().map(|category| (category.id, category.name)).collect());
            }
        }
    }

    let mut updated = 0;
    for page in rows {
        let mut ids = Vec::new();
        let mut values = Vec::new();
        for (id, value) in page {
            let Some(value) = value.filter(|value| !php::falsy(value)) else {
                continue;
            };
            if let Some(replaced) = replacer.apply(&value)
                && (allow_empty || !replaced.is_empty())
            {
                ids.push(id);
                values.push(replaced);
            }
        }
        if !ids.is_empty() {
            let set = format!("\"{column}\" = \"updates\".\"value\"");
            updated += batch_update(pool, table, &set, &ids, &values, timezone)
                .await
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(updated)
}

/// One of the playlist's `channel_enable_rules`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnableRule {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub pattern: Option<Value>,
    #[serde(default)]
    pub column: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub action: Option<String>,
}

#[derive(Debug, Default, Serialize)]
pub struct EnableCounts {
    /// Whether any rule was enabled with a pattern (PHP sends nothing otherwise).
    pub ran: bool,
    pub enabled: u64,
    pub disabled: u64,
    pub invalid_rules: Vec<String>,
    pub completed_in: f64,
}

/// `RunPlaylistChannelEnableDisableRules::handle()`: rules run in order and the last
/// matching rule wins; channels no rule matches keep their state.
pub async fn channel_enable_rules(
    playlist_id: i64,
    rules: &[EnableRule],
    timezone: &TimeZone,
) -> Result<EnableCounts, String> {
    let rules: Vec<&EnableRule> = rules
        .iter()
        .filter(|rule| rule.enabled && rule.pattern.as_ref().is_some_and(php::filled))
        .collect();
    if rules.is_empty() {
        return Ok(EnableCounts::default());
    }

    let started = Instant::now();
    let mut counts = EnableCounts {
        ran: true,
        ..EnableCounts::default()
    };

    struct Compiled {
        pattern: Pattern,
        by_name: bool,
        is_vod: bool,
        enable: bool,
    }
    let mut compiled = Vec::new();
    for rule in rules {
        let pattern = php::to_string(rule.pattern.as_ref().unwrap_or(&Value::Null));
        // `@preg_match($pattern, '') === false`: the rule is skipped and reported
        match Pattern::from_user_input(&pattern, "ui") {
            Ok(compiled_pattern) => compiled.push(Compiled {
                pattern: compiled_pattern,
                by_name: rule.column.as_deref() == Some("name"),
                is_vod: rule.target.as_deref().unwrap_or("channels") == "vod_channels",
                enable: rule.action.as_deref().unwrap_or("disable") == "enable",
            }),
            Err(_) => counts.invalid_rules.push(rule.name.clone().unwrap_or(pattern)),
        }
    }
    if !counts.invalid_rules.is_empty() {
        tracing::warn!(playlist_id, rules = ?counts.invalid_rules, "skipping invalid channel enable/disable rules");
    }

    if !compiled.is_empty() {
        // `chunkById(1000)` over the playlist's non-custom channels
        let mut pages = Channel::query()
            .filter(
                Channel::playlist_id.eq(playlist_id)
                    & Channel::is_custom.eq(false)
                    & Channel::is_aio_failover_clone.eq(false),
            )
            .chunk_by_id(1000);
        while let Some(channels) = pages.try_next().await.map_err(|error| error.to_string())? {
            let mut to_enable = Vec::new();
            let mut to_disable = Vec::new();
            for channel in channels {
                let is_vod = channel.is_vod.unwrap_or(false);
                let title = channel.title_custom.clone().or(channel.title.clone());
                let name = channel.name_custom.clone().or(channel.name.clone());
                let mut target_state = None;
                for rule in compiled.iter().filter(|rule| rule.is_vod == is_vod) {
                    let value = if rule.by_name { &name } else { &title };
                    if value.as_deref().is_some_and(|value| rule.pattern.is_match(value)) {
                        target_state = Some(rule.enable);
                    }
                }
                let enabled = channel.enabled.unwrap_or(false);
                match target_state {
                    Some(true) if !enabled => to_enable.push(channel.id),
                    Some(false) if enabled => to_disable.push(channel.id),
                    _ => {}
                }
            }

            for (ids, state) in [(&to_enable, true), (&to_disable, false)] {
                if ids.is_empty() {
                    continue;
                }
                update!(Channel::query().filter(Channel::id.is_in(ids.iter().copied())) {
                    enabled: Some(state),
                    updated_at: Some(php_time::now(timezone)),
                })
                .await
                .map_err(|error| error.to_string())?;
            }
            counts.enabled += to_enable.len() as u64;
            counts.disabled += to_disable.len() as u64;
        }
    }

    counts.completed_in = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
    Ok(counts)
}

/// One of the playlist's `sort_alpha_config` rules.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SortRule {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub column: Option<String>,
    #[serde(default)]
    pub sort: Option<String>,
    /// Group or category names (`name_internal`), or "all"; a single value is allowed.
    #[serde(default)]
    pub group: Option<Value>,
}

#[derive(Debug, Default, Serialize)]
pub struct SortCounts {
    pub live: u32,
    pub vod: u32,
    pub series: u32,
    pub completed_in: f64,
}

/// `RunPlaylistSortAlpha::handle()`, issuing `SortService`'s PostgreSQL statements.
pub async fn sort_alpha(playlist_id: i64, rules: &[SortRule], timezone: &TimeZone) -> Result<SortCounts, String> {
    let pool = sql::pool().await.map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut counts = SortCounts::default();
    let database = |error: sqlx::Error| error.to_string();

    for rule in rules.iter().filter(|rule| rule.enabled) {
        let target = rule.target.as_deref().unwrap_or("live_groups");
        let column = rule.column.as_deref().unwrap_or("title");
        // `strtoupper($order) === 'DESC'`
        let direction = if rule.sort.as_deref().unwrap_or("ASC").eq_ignore_ascii_case("DESC") {
            "DESC"
        } else {
            "ASC"
        };
        // `(array) ($rule['group'] ?? ['all'])`
        let selected: Vec<String> = match &rule.group {
            None | Some(Value::Null) => vec!["all".into()],
            Some(Value::Array(items)) => items.iter().map(php::to_string).collect(),
            Some(value) => vec![php::to_string(value)],
        };
        let all = selected.is_empty() || selected.iter().any(|name| name == "all");

        match target {
            "live_groups" => {
                if column == "rating" {
                    return Err(
                        "Column 'rating' is not supported for target 'live_groups' (no rating source on live channels).".into(),
                    );
                }
                for group in group_ids(playlist_id, "live", all, &selected)
                    .await
                    .map_err(|error| error.to_string())?
                {
                    sort_group_channels(&pool, group, direction, column).await?;
                }
                counts.live += 1;
            }
            "vod_groups" => {
                match column {
                    "release_date" | "rating" if all => {
                        sort_channels_by(&pool, column, ChannelScope::Playlist, playlist_id, direction)
                            .await
                            .map_err(database)?;
                    }
                    "release_date" | "rating" => {
                        for group in group_ids(playlist_id, "vod", false, &selected)
                            .await
                            .map_err(|error| error.to_string())?
                        {
                            sort_channels_by(&pool, column, ChannelScope::Group, group, direction)
                                .await
                                .map_err(database)?;
                        }
                    }
                    _ => {
                        for group in group_ids(playlist_id, "vod", all, &selected)
                            .await
                            .map_err(|error| error.to_string())?
                        {
                            sort_group_channels(&pool, group, direction, column).await?;
                        }
                    }
                }
                counts.vod += 1;
            }
            "series_categories" => {
                if matches!(column, "release_date" | "rating" | "recent_activity") {
                    if all {
                        sort_series_by(&pool, column, "playlist_id", playlist_id, direction, timezone)
                            .await
                            .map_err(database)?;
                    } else {
                        // `$playlist->categories()->whereIn('name_internal', …)->each()`
                        let categories = Category::query()
                            .filter(
                                Category::playlist_id.eq(playlist_id)
                                    & Category::name_internal.is_in(selected.iter().cloned()),
                            )
                            .order_by(Category::id)
                            .pluck(Category::id)
                            .await
                            .map_err(|error| error.to_string())?;
                        for category in categories {
                            sort_series_by(&pool, column, "category_id", category, direction, timezone)
                                .await
                                .map_err(database)?;
                        }
                    }
                }
                counts.series += 1;
            }
            _ => {}
        }
    }

    counts.completed_in = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
    Ok(counts)
}

/// The playlist's live or VOD groups (`liveGroups()`/`vodGroups()`, optionally limited to the
/// selected provider names), in the id order `each()` walks them.
async fn group_ids(
    playlist_id: i64,
    group_type: &str,
    all: bool,
    selected: &[String],
) -> Result<Vec<i64>, laravel::Error> {
    let mut query = Group::query()
        .filter(Group::playlist_id.eq(playlist_id) & Group::kind.eq(group_type) & Group::deleted_at.is_null());
    if !all {
        query = query.filter(Group::name_internal.is_in(selected.iter().cloned()));
    }
    query.order_by(Group::id).pluck(Group::id).await
}

/// `SortService::bulkSortGroupChannels()`: natural sort by title, name, stream id or number.
async fn sort_group_channels(pool: &PgPool, group_id: i64, direction: &str, column: &str) -> Result<(), String> {
    let order_by = match column {
        "title" => "COALESCE(title_custom, title)",
        "name" => "COALESCE(name_custom, name)",
        "stream_id" => "COALESCE(stream_id_custom, stream_id)",
        "channel" => "channel",
        _ => return Err("Invalid sort column provided.".into()),
    };
    // Sub-channels ("5.1", "5.2") follow their major number; the id then breaks any tie
    let tiebreak = if column == "channel" {
        format!(", COALESCE(channel_minor, 0) {direction}, id {direction}")
    } else {
        format!(", id {direction}")
    };
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE channels SET sort = t.rn FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY m3u_natural_sort_key(({order_by})::text) {direction}{tiebreak}) AS rn \
         FROM channels WHERE group_id = $1) t WHERE channels.id = t.id"
    )))
    .bind(group_id)
    .execute(pool)
    .await
    .map_err(|error| error.to_string())?;
    Ok(())
}

/// Which VOD channels a release date or rating sort renumbers.
#[derive(Clone, Copy)]
enum ChannelScope {
    /// Every VOD channel of the playlist (`bulkSortPlaylistVodBy*()`).
    Playlist,
    /// One group's channels (`bulkSortGroupChannelsBy*()`).
    Group,
}

/// `SortService`'s VOD release date and rating sorts.
async fn sort_channels_by(
    pool: &PgPool,
    column: &str,
    scope: ChannelScope,
    id: i64,
    direction: &str,
) -> Result<(), sqlx::Error> {
    let statement = if column == "release_date" {
        let expression = "COALESCE(
                NULLIF(info->>'release_date', ''),
                NULLIF(info->>'releasedate', ''),
                NULLIF(movie_data->>'release_date', ''),
                NULLIF(movie_data->>'releasedate', ''),
                year::text,
                ''
            )";
        let scope = match scope {
            ChannelScope::Playlist => "playlist_id = $1 AND is_vod = true",
            ChannelScope::Group => "group_id = $1",
        };
        format!(
            "UPDATE channels SET sort = t.rn FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY {expression} {direction}, id {direction}) AS rn FROM channels WHERE {scope}) t WHERE channels.id = t.id"
        )
    } else {
        // TMDB's `info->rating`, else the provider's `rating`; unrated channels sink
        let raw = "COALESCE(NULLIF(info->>'rating', ''), NULLIF(rating::text, ''))";
        let scope = match scope {
            ChannelScope::Playlist => "playlist_id = $1 AND is_vod IS TRUE",
            ChannelScope::Group => "group_id = $1",
        };
        format!(
            "UPDATE channels SET sort = t.rn FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY {raw} IS NULL ASC, COALESCE({raw}, '0')::numeric {direction}, id) AS rn \
             FROM channels  WHERE {scope}) t WHERE channels.id = t.id"
        )
    };
    sqlx::query(sqlx::AssertSqlSafe(statement))
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// The series sorts by release date, rating or most recent activity, for a category or the
/// whole playlist (`scope_column` = `category_id` or `playlist_id`).
async fn sort_series_by(
    pool: &PgPool,
    column: &str,
    scope_column: &str,
    id: i64,
    direction: &str,
    timezone: &TimeZone,
) -> Result<(), sqlx::Error> {
    match column {
        "release_date" => {
            let expression = "COALESCE(NULLIF(release_date, ''), '')";
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE series SET sort = t.rn FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY {expression} {direction}, id {direction}) AS rn FROM series WHERE {scope_column} = $1) t WHERE series.id = t.id"
            )))
            .bind(id)
            .execute(pool)
            .await?;
        }
        "rating" => {
            let raw = "NULLIF(rating, '')";
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE series SET sort = t.rn FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY {raw} IS NULL ASC, COALESCE({raw}, '0')::numeric {direction}, id) AS rn \
                 FROM series  WHERE {scope_column} = $1) t WHERE series.id = t.id"
            )))
            .bind(id)
            .execute(pool)
            .await?;
        }
        _ => {
            // Most recent activity: the latest aired episode, else the series' own date
            let today = Timestamp::now()
                .to_zoned_datetime(timezone.clone())
                .date()
                .strftime("%Y-%m-%d")
                .to_string();
            let episode_date = "SUBSTR(COALESCE(
                NULLIF(e.info->>'release_date', ''),
                NULLIF(e.info->>'releasedate', ''),
                e.aio_air_date::text
            ), 1, 10)";
            let series_date = "SUBSTR(NULLIF(s.release_date, ''), 1, 10)";
            let activity = format!(
                "COALESCE(MAX(CASE WHEN {episode_date} <= $1 THEN {episode_date} END), CASE WHEN {series_date} <= $2 THEN {series_date} END)"
            );
            let join = format!(
                "LEFT JOIN (SELECT s.id AS series_id, {activity} AS latest_activity_date FROM series s LEFT JOIN episodes e ON e.series_id = s.id \
                 WHERE s.{scope_column} = $3 GROUP BY s.id, s.release_date) series_activity ON series_activity.series_id = series.id"
            );
            let raw = "series_activity.latest_activity_date";
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE series SET sort = t.rn FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY {raw} IS NULL ASC, {raw} {direction}, id) AS rn \
                 FROM series {join} WHERE {scope_column} = $4) t WHERE series.id = t.id"
            )))
            .bind(&today)
            .bind(&today)
            .bind(id)
            .bind(id)
            .execute(pool)
            .await?;
        }
    }
    Ok(())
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

        let regex = Replacer::new("^US\\| ", "", true).unwrap();
        assert_eq!(regex.apply("us| News").as_deref(), Some("News"));
        assert!(Replacer::new("(", "", true).is_err());
    }
}
