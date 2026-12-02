//! A playlist's saved rules, as the sync pipeline runs them:
//!
//! - `RunPlaylistFindReplaceRules`, through the `ChannelFindAndReplace`,
//!   `SeriesFindAndReplace`, `GroupFindAndReplace` and `CategoryFindAndReplace` jobs.
//! - `RunPlaylistChannelEnableDisableRules`.
//!
//! The editor sends the rules and gets the counts back for its notifications.

use std::time::Instant;

use laravel::db::sqlx::{self, PgPool, Row};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::php;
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
        result.map_err(|error| error.to_string())?;
    }

    counts.completed_in = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
    Ok(counts)
}

fn now(timezone: &TimeZone) -> String {
    wall_clock(Timestamp::now(), timezone)
}

/// `ChannelFindAndReplace` for one playlist's live or VOD channels.
async fn channels(
    pool: &PgPool,
    playlist_id: i64,
    user_id: i64,
    is_vod: bool,
    column: &str,
    replacer: &Replacer,
    timezone: &TimeZone,
) -> Result<u64, sqlx::Error> {
    // `logo` edits the user's override of the provider's `logo_internal`; the `info` keys edit
    // the JSON in place; everything else edits its `_custom` override
    let json_key = column.strip_prefix("info->");
    let (provider_column, custom_column) = match (column, json_key) {
        ("logo", _) => ("logo_internal".to_string(), "logo".to_string()),
        (_, Some(_)) => (column.to_string(), column.to_string()),
        _ => (column.to_string(), format!("{column}_custom")),
    };
    let select = match json_key {
        Some(key) => format!(
            "\"info\"->>'{}' as \"value\", null::text as \"custom\"",
            key.replace('\'', "''")
        ),
        None => format!("\"{provider_column}\"::text as \"value\", \"{custom_column}\"::text as \"custom\""),
    };

    let mut updated = 0;
    let mut last_id = 0_i64;
    loop {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select \"id\", {select} from \"channels\" where \"user_id\" = $1 and \"playlist_id\" = $2 and \"is_vod\" = $3 \
             and \"id\" > $4 order by \"id\" asc limit {CHUNK}"
        )))
        .bind(user_id)
        .bind(playlist_id)
        .bind(is_vod)
        .bind(last_id)
        .fetch_all(pool)
        .await?;
        let Some(last) = rows.last() else { break };
        last_id = last.get("id");
        let fetched = rows.len() as i64;

        let mut ids = Vec::new();
        let mut values = Vec::new();
        for row in rows {
            let custom: Option<String> = row.get("custom");
            let provider: Option<String> = row.get("value");
            let Some(value) = custom.or(provider).filter(|value| !php::falsy(value)) else {
                continue;
            };
            if let Some(replaced) = replacer.apply(&value) {
                ids.push(row.get::<i64, _>("id"));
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
            updated += sqlx::query(sqlx::AssertSqlSafe(format!(
                "update \"channels\" set {set}, \"updated_at\" = $3::timestamp \
                 from unnest($1::bigint[], $2::text[]) as \"updates\"(\"id\", \"value\") where \"channels\".\"id\" = \"updates\".\"id\""
            )))
            .bind(&ids)
            .bind(&values)
            .bind(now(timezone))
            .execute(pool)
            .await?
            .rows_affected();
        }

        if fetched < CHUNK {
            break;
        }
    }
    Ok(updated)
}

/// `SeriesFindAndReplace`, `GroupFindAndReplace` and `CategoryFindAndReplace`: the column
/// edited in place. Group and category names are never blanked; a series value may be.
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
) -> Result<u64, sqlx::Error> {
    let mut conditions = String::new();
    if let Some(group_type) = group_type {
        conditions.push_str(&format!(" and \"type\" = '{group_type}'"));
    }
    if table == "groups" {
        conditions.push_str(" and \"groups\".\"deleted_at\" is null");
    }

    let mut updated = 0;
    let mut last_id = 0_i64;
    loop {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select \"id\", \"{column}\"::text as \"value\" from \"{table}\" where \"user_id\" = $1 and \"playlist_id\" = $2{conditions} \
             and \"id\" > $3 order by \"id\" asc limit {CHUNK}"
        )))
        .bind(user_id)
        .bind(playlist_id)
        .bind(last_id)
        .fetch_all(pool)
        .await?;
        let Some(last) = rows.last() else { break };
        last_id = last.get("id");
        let fetched = rows.len() as i64;

        let mut ids = Vec::new();
        let mut values = Vec::new();
        for row in rows {
            let value: Option<String> = row.get("value");
            let Some(value) = value.filter(|value| !php::falsy(value)) else {
                continue;
            };
            if let Some(replaced) = replacer.apply(&value)
                && (allow_empty || !replaced.is_empty())
            {
                ids.push(row.get::<i64, _>("id"));
                values.push(replaced);
            }
        }

        if !ids.is_empty() {
            updated += sqlx::query(sqlx::AssertSqlSafe(format!(
                "update \"{table}\" set \"{column}\" = \"updates\".\"value\", \"updated_at\" = $3::timestamp \
                 from unnest($1::bigint[], $2::text[]) as \"updates\"(\"id\", \"value\") where \"{table}\".\"id\" = \"updates\".\"id\""
            )))
            .bind(&ids)
            .bind(&values)
            .bind(now(timezone))
            .execute(pool)
            .await?
            .rows_affected();
        }

        if fetched < CHUNK {
            break;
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
        let pool = sql::pool().await.map_err(|error| error.to_string())?;
        let mut last_id = 0_i64;
        loop {
            let rows = sqlx::query(
                "select \"id\", \"title\", \"title_custom\", \"name\", \"name_custom\", \"enabled\", \"is_vod\" from \"channels\" \
                 where \"playlist_id\" = $1 and \"is_custom\" = false and \"id\" > $2 order by \"id\" asc limit 1000",
            )
            .bind(playlist_id)
            .bind(last_id)
            .fetch_all(&pool)
            .await
            .map_err(|error| error.to_string())?;
            let Some(last) = rows.last() else { break };
            last_id = last.get("id");
            let fetched = rows.len() as i64;

            let mut to_enable = Vec::new();
            let mut to_disable = Vec::new();
            for row in rows {
                let is_vod = row.get::<Option<bool>, _>("is_vod").unwrap_or(false);
                let title: Option<String> = row.get::<Option<String>, _>("title_custom").or(row.get("title"));
                let name: Option<String> = row.get::<Option<String>, _>("name_custom").or(row.get("name"));
                let mut target_state = None;
                for rule in compiled.iter().filter(|rule| rule.is_vod == is_vod) {
                    let value = if rule.by_name { &name } else { &title };
                    if value.as_deref().is_some_and(|value| rule.pattern.is_match(value)) {
                        target_state = Some(rule.enable);
                    }
                }
                let enabled = row.get::<Option<bool>, _>("enabled").unwrap_or(false);
                match target_state {
                    Some(true) if !enabled => to_enable.push(row.get::<i64, _>("id")),
                    Some(false) if enabled => to_disable.push(row.get::<i64, _>("id")),
                    _ => {}
                }
            }

            for (ids, state) in [(&to_enable, true), (&to_disable, false)] {
                if ids.is_empty() {
                    continue;
                }
                sqlx::query(
                    "update \"channels\" set \"enabled\" = $1, \"updated_at\" = $2::timestamp where \"id\" = any($3)",
                )
                .bind(state)
                .bind(now(timezone))
                .bind(ids)
                .execute(&pool)
                .await
                .map_err(|error| error.to_string())?;
            }
            counts.enabled += to_enable.len() as u64;
            counts.disabled += to_disable.len() as u64;

            if fetched < 1000 {
                break;
            }
        }
    }

    counts.completed_in = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
    Ok(counts)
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
