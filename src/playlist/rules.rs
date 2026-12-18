//! A playlist's saved rules, as the sync pipeline runs them:
//!
//! - `RunPlaylistFindReplaceRules`, through the `ChannelFindAndReplace`,
//!   `SeriesFindAndReplace`, `GroupFindAndReplace` and `CategoryFindAndReplace` jobs.
//! - `RunPlaylistChannelEnableDisableRules`.
//!
//! The editor sends the rules and gets the counts back for its notifications.

use std::time::Instant;

use laravel::db::{self, AssertSqlSafe, Condition, col};
use laravel::model::update;
use laravel::stream::TryStreamExt;
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::models::{Category, Channel, Group};
use crate::playlist::find_replace::{self, Replacer, Scope};
use crate::playlist::import::sql;
use crate::support::{app_time, json, pcre::Pattern};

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
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct FindReplaceCounts {
    pub live_channels: u32,
    pub vod_channels: u32,
    pub series: u32,
    pub live_groups: u32,
    pub vod_groups: u32,
    pub categories: u32,
    pub completed_in: f64,
}

/// `RunPlaylistFindReplaceRules::handle()` for the playlist's enabled rules, in order.
pub async fn find_replace(
    playlist_id: i64,
    user_id: i64,
    rules: &[FindReplaceRule],
    timezone: &TimeZone,
) -> Result<FindReplaceCounts, String> {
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

        let playlist = Scope::playlist(playlist_id, user_id);

        let result = match target {
            "channels" | "vod_channels" => {
                let column = rule.column.as_deref().unwrap_or("title");
                let counted = if target == "channels" {
                    &mut counts.live_channels
                } else {
                    &mut counts.vod_channels
                };
                *counted += 1;
                let scope = Scope {
                    is_vod: Some(target == "vod_channels"),
                    ..playlist
                };
                find_replace::channels(&scope, column, &replacer, timezone).await
            }
            "series" => {
                counts.series += 1;
                let column = rule.column.as_deref().unwrap_or("name");
                find_replace::names("series", column, &playlist, &replacer, true, timezone).await
            }
            "groups" | "vod_groups" => {
                let group_type = if target == "groups" { "live" } else { "vod" };
                let counted = if target == "groups" {
                    &mut counts.live_groups
                } else {
                    &mut counts.vod_groups
                };
                *counted += 1;
                let scope = Scope {
                    group_type: Some(group_type.to_string()),
                    ..playlist
                };
                find_replace::names("groups", "name", &scope, &replacer, false, timezone).await
            }
            "categories" => {
                counts.categories += 1;
                find_replace::names("categories", "name", &playlist, &replacer, false, timezone).await
            }
            _ => Ok(0),
        };
        result?;
    }

    counts.completed_in = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
    Ok(counts)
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

#[derive(Debug, Default, Serialize, Deserialize)]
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
        .filter(|rule| rule.enabled && rule.pattern.as_ref().is_some_and(json::filled))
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
        let pattern = json::to_string(rule.pattern.as_ref().unwrap_or(&Value::Null));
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
                    updated_at: Some(app_time::now(timezone)),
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

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SortCounts {
    pub live: u32,
    pub vod: u32,
    pub series: u32,
    pub completed_in: f64,
}

/// `RunPlaylistSortAlpha::handle()`, issuing `SortService`'s PostgreSQL statements.
pub async fn sort_alpha(playlist_id: i64, rules: &[SortRule], timezone: &TimeZone) -> Result<SortCounts, String> {
    let started = Instant::now();
    let mut counts = SortCounts::default();
    let database = |error: laravel::Error| error.to_string();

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
            Some(Value::Array(items)) => items.iter().map(json::to_string).collect(),
            Some(value) => vec![json::to_string(value)],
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
                    sort_group_channels(group, direction, column).await?;
                }
                counts.live += 1;
            }
            "vod_groups" => {
                match column {
                    "release_date" | "rating" if all => {
                        sort_channels_by(column, ChannelScope::Playlist, playlist_id, direction)
                            .await
                            .map_err(database)?;
                    }
                    "release_date" | "rating" => {
                        for group in group_ids(playlist_id, "vod", false, &selected)
                            .await
                            .map_err(|error| error.to_string())?
                        {
                            sort_channels_by(column, ChannelScope::Group, group, direction)
                                .await
                                .map_err(database)?;
                        }
                    }
                    _ => {
                        for group in group_ids(playlist_id, "vod", all, &selected)
                            .await
                            .map_err(|error| error.to_string())?
                        {
                            sort_group_channels(group, direction, column).await?;
                        }
                    }
                }
                counts.vod += 1;
            }
            "series_categories" => {
                if matches!(column, "release_date" | "rating" | "recent_activity") {
                    if all {
                        sort_series_by(column, "playlist_id", playlist_id, direction, timezone)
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
                            sort_series_by(column, "category_id", category, direction, timezone)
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
async fn sort_group_channels(group_id: i64, direction: &str, column: &str) -> Result<(), String> {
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
    db::transaction(async |_| {
        lock_rows("channels", col("group_id").eq(group_id)).await?;
        sql::connection()?
            .query(AssertSqlSafe(format!(
            "UPDATE channels SET sort = t.rn FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY m3u_natural_sort_key(({order_by})::text) {direction}{tiebreak}) AS rn \
             FROM channels WHERE group_id = $1) t WHERE channels.id = t.id"
        )))
            .bind(group_id)
            .update()
            .await?;
        Ok(())
    })
    .await
    .map_err(|error: laravel::Error| error.to_string())
}

/// Locks the rows a renumbering rewrites, in id order, inside its transaction, so two at once
/// (two sessions sorting one group) take turns instead of each locking the rows in another order
/// and deadlocking (#1929).
async fn lock_rows(table: &str, scope: Condition) -> laravel::Result<()> {
    let _: Vec<i64> = db::table(table)
        .filter(scope)
        .order_by("id")
        .lock_for_update()
        .pluck("id")
        .await?;
    Ok(())
}

/// `SortService::bulkSortGroupChannels()` (title, name, stream id or number) or
/// `bulkSortGroupChannelsByReleaseDate()` (`release_date`): one group's channels sorted,
/// `DESC` or else `ASC`.
pub async fn sort_group(group_id: i64, direction: &str, column: &str) -> laravel::Result<()> {
    let direction = if direction.eq_ignore_ascii_case("DESC") {
        "DESC"
    } else {
        "ASC"
    };
    if column == "release_date" {
        return sort_channels_by("release_date", ChannelScope::Group, group_id, direction).await;
    }
    sort_group_channels(group_id, direction, column)
        .await
        .map_err(|error| laravel::abort_with(500, error))
}

/// `SortService::bulkRecountGroupChannels()`: one group's channels (only the enabled ones with
/// `active_only`) numbered from `start` by sort, ties by id.
pub async fn recount_group_channels(group_id: i64, start: i64, active_only: bool) -> laravel::Result<()> {
    let enabled = if active_only { " AND enabled = true" } else { "" };
    db::transaction(async |_| {
        lock_rows("channels", col("group_id").eq(group_id)).await?;
        // A window function update, which the query builder has no form for
        sql::connection()?
            .query(AssertSqlSafe(format!(
                "UPDATE channels SET channel = t.rn + $1, channel_minor = NULL FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY sort, id) AS rn \
                 FROM channels WHERE group_id = $2{enabled}) t WHERE channels.id = t.id"
            )))
            .bind((start - 1).max(0))
            .bind(group_id)
            .update()
            .await?;
        Ok(())
    })
    .await
}

/// Which VOD channels a release date or rating sort renumbers.
#[derive(Clone, Copy)]
enum ChannelScope {
    /// Every VOD channel of the playlist (`bulkSortPlaylistVodBy*()`).
    Playlist,
    /// One group's channels (`bulkSortGroupChannelsBy*()`).
    Group,
}

/// `SortService::bulkSortPlaylistVodByReleaseDate()`: a playlist's VOD channels numbered by
/// release date, `DESC` or `ASC`, ties by id.
pub async fn sort_playlist_vod_by_release_date(playlist_id: i64, direction: &str) -> laravel::Result<()> {
    let direction = if direction.eq_ignore_ascii_case("DESC") {
        "DESC"
    } else {
        "ASC"
    };
    sort_channels_by("release_date", ChannelScope::Playlist, playlist_id, direction).await
}

/// `SortService`'s VOD release date and rating sorts.
async fn sort_channels_by(column: &str, scope: ChannelScope, id: i64, direction: &str) -> laravel::Result<()> {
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
    let locked = match scope {
        ChannelScope::Playlist => col("playlist_id").eq(id) & col("is_vod").eq(true),
        ChannelScope::Group => col("group_id").eq(id),
    };
    db::transaction(async |_| {
        lock_rows("channels", locked).await?;
        sql::connection()?
            .query(AssertSqlSafe(statement))
            .bind(id)
            .update()
            .await?;
        Ok(())
    })
    .await
}

/// `SortService::bulkSortCategorySeriesByReleaseDate()` (`release_date`) or
/// `bulkSortCategorySeriesByRecentActivity()` (`recent_activity`): one category's series
/// numbered by date, `DESC` or else `ASC`, today in the app's time zone.
pub async fn sort_category_series(category_id: i64, direction: &str, column: &str) -> laravel::Result<()> {
    let direction = if direction.eq_ignore_ascii_case("DESC") {
        "DESC"
    } else {
        "ASC"
    };
    let column = if column == "recent_activity" {
        "recent_activity"
    } else {
        "release_date"
    };
    sort_series_by(column, "category_id", category_id, direction, &app_time::timezone(None)).await
}

/// `SortService::bulkSortPlaylistSeriesByReleaseDate()` (`release_date`) or
/// `bulkSortPlaylistSeriesByRecentActivity()` (`recent_activity`): a playlist's series
/// numbered by date, `DESC` or else `ASC`.
pub async fn sort_playlist_series(playlist_id: i64, direction: &str, column: &str) -> laravel::Result<()> {
    let direction = if direction.eq_ignore_ascii_case("DESC") {
        "DESC"
    } else {
        "ASC"
    };
    let column = if column == "recent_activity" {
        "recent_activity"
    } else {
        "release_date"
    };
    sort_series_by(column, "playlist_id", playlist_id, direction, &app_time::timezone(None)).await
}

/// The series sorts by release date, rating or most recent activity, for a category or the
/// whole playlist (`scope_column` = `category_id` or `playlist_id`).
async fn sort_series_by(
    column: &str,
    scope_column: &str,
    id: i64,
    direction: &str,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    db::transaction(async |_| {
        lock_rows("series", col(scope_column).eq(id)).await?;
        match column {
            "release_date" => {
                let expression = "COALESCE(NULLIF(release_date, ''), '')";
                sql::connection()?.query(AssertSqlSafe(format!(
                    "UPDATE series SET sort = t.rn FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY {expression} {direction}, id {direction}) AS rn FROM series WHERE {scope_column} = $1) t WHERE series.id = t.id"
                )))
                .bind(id)
                .update()
                .await?;
            }
            "rating" => {
                let raw = "NULLIF(rating, '')";
                sql::connection()?.query(AssertSqlSafe(format!(
                    "UPDATE series SET sort = t.rn FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY {raw} IS NULL ASC, COALESCE({raw}, '0')::numeric {direction}, id) AS rn \
                     FROM series  WHERE {scope_column} = $1) t WHERE series.id = t.id"
                )))
                .bind(id)
                .update()
                .await?;
            }
            _ => {
                // Most recent activity: the latest aired episode, else the series' own date
                let today = app_time::instant()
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
                sql::connection()?.query(AssertSqlSafe(format!(
                    "UPDATE series SET sort = t.rn FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY {raw} IS NULL ASC, {raw} {direction}, id) AS rn \
                     FROM series {join} WHERE {scope_column} = $4) t WHERE series.id = t.id"
                )))
                .bind(&today)
                .bind(&today)
                .bind(id)
                .bind(id)
                .update()
                .await?;
            }
        }
        Ok(())
    })
    .await
}
