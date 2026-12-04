//! `CopyAttributesToPlaylist`'s writes: a playlist's channel attributes copied onto another
//! playlist's matching channels (optionally creating the missing ones), or a provider
//! migration's reviewed pairs applied. The editor resolves the attribute mapping, the migration
//! plan and its fingerprint check first, and sends the notification (and moves the custom
//! playlist group tags, which go through Spatie's `findOrCreate()`) afterwards.
//!
//! Values are read as text and written back cast to their column's type, so they round-trip
//! as Eloquent's casts leave them. Raw SQL: the copied columns are chosen at run time, as in
//! PHP's `->select($fields)` and `->update($updateData)`.

use std::collections::{HashMap, HashSet};

use laravel::db::sqlx::{self, PgPool, Postgres, Row, Transaction};
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};

use crate::playlist::import::sql;
use crate::playlist::import::xtream::wall_clock;
use crate::support::app_time;
use crate::support::strings;

/// Channels per chunk (`chunkById(1000)`).
const BATCH: i64 = 1000;

/// The columns `applyMatchConditions()` may match on.
const MATCHABLE_COLUMNS: &[&str] = &[
    "name",
    "title",
    "url",
    "stream_id",
    "stream_id_custom",
    "station_id",
    "logo_internal",
    "source_id",
    "channel",
];

/// One `getAttributeMapping()` entry: the source field and its target field, or (for the
/// custom/base pairs) the fields to read in order, the first being the target.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Mapping {
    pub source: String,
    pub targets: Vec<String>,
    /// `[custom, base]`: read the first non-null of `targets` instead of `source`.
    #[serde(default)]
    pub fallback: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pair {
    pub source_id: i64,
    pub target_id: i64,
    #[serde(default)]
    pub epg_channel_id: Option<i64>,
    #[serde(default)]
    pub epg_confirmed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Migration {
    pub pairs: Vec<Pair>,
    #[serde(default)]
    pub preserve_epg: bool,
    #[serde(default)]
    pub disable_target_only: bool,
    #[serde(default = "default_true")]
    pub migrate_custom_playlists: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub source_id: i64,
    pub target_id: i64,
    pub target_user_id: i64,
    pub mapping: Vec<Mapping>,
    pub match_attributes: Vec<String>,
    #[serde(default)]
    pub create_if_missing: bool,
    #[serde(default)]
    pub overwrite: bool,
    #[serde(default)]
    pub migration: Option<Migration>,
}

/// What the run did, for the editor's log lines and notification.
#[derive(Debug, Default, Serialize)]
pub struct Outcome {
    /// `handle()`'s result: channels updated (and created).
    pub results: u64,
    pub updated: u64,
    pub created: u64,
    pub duplicate_match_keys: u64,
    /// The migration's report.
    pub report: Option<HashMap<String, u64>>,
    /// Custom playlist memberships moved to their replacement channel, whose group tags the
    /// editor moves too (`moveCustomPlaylistGroupTags()`).
    pub tag_candidates: Vec<TagCandidate>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TagCandidate {
    pub source_channel_id: i64,
    pub target_channel_id: i64,
    pub custom_playlist_id: i64,
}

/// Columns to write and their text values, in order (PHP's update array).
type Values = Vec<(String, Option<String>)>;

/// A channel row's selected columns, as text (`None` for null or not selected).
type Channel = HashMap<String, Option<String>>;

fn value<'a>(row: &'a Channel, column: &str) -> Option<&'a str> {
    row.get(column).and_then(|value| value.as_deref())
}

/// The column's type, for writing a text value back.
fn column_type(column: &str) -> &'static str {
    match column {
        "enabled" | "is_vod" | "is_custom" => "boolean",
        "group_id" | "epg_channel_id" | "playlist_id" | "user_id" | "stream_profile_id" => "bigint",
        "channel" | "shift" => "integer",
        "channel_minor" => "smallint",
        "sort" => "numeric",
        _ => "text",
    }
}

fn failure(error: sqlx::Error) -> String {
    error.to_string()
}

pub async fn run(options: &Options, timezone: &TimeZone) -> Result<Outcome, String> {
    let pool = sql::pool().await.map_err(|error| error.to_string())?;
    let now = wall_clock(app_time::instant(), timezone);
    let mut copier = Copier {
        options,
        pool: &pool,
        now,
        groups: HashMap::new(),
        source_sort_orders: HashMap::new(),
        outcome: Outcome::default(),
    };
    match &options.migration {
        Some(migration) => copier.migrate(migration).await?,
        None => copier.copy().await?,
    }
    Ok(copier.outcome)
}

struct Copier<'a> {
    options: &'a Options,
    pool: &'a PgPool,
    now: String,
    /// The target playlist's groups by lowercased name (the last one wins, as PHP's map).
    groups: HashMap<String, i64>,
    source_sort_orders: HashMap<String, String>,
    outcome: Outcome,
}

/// PHP's `strtolower()` (ASCII only).
fn lower(value: &str) -> String {
    value.to_ascii_lowercase()
}

impl Copier<'_> {
    /// The target's group names and the source's group sort orders.
    async fn load_groups<'e, E>(&mut self, executor: E) -> Result<(), String>
    where
        E: sqlx::PgExecutor<'e> + Copy,
    {
        for row in sqlx::query(
            "select id, name from groups where groups.playlist_id = $1 and groups.playlist_id is not null and groups.deleted_at is null",
        )
        .bind(self.options.target_id)
        .fetch_all(executor)
        .await
        .map_err(failure)?
        {
            let name: Option<String> = row.get("name");
            self.groups.insert(lower(&name.unwrap_or_default()), row.get("id"));
        }
        for row in sqlx::query(
            "select name, sort_order::text as sort_order from groups where groups.playlist_id = $1 and groups.playlist_id is not null and groups.deleted_at is null",
        )
        .bind(self.options.source_id)
        .fetch_all(executor)
        .await
        .map_err(failure)?
        {
            let name: Option<String> = row.get("name");
            let sort: Option<String> = row.get("sort_order");
            self.source_sort_orders
                .insert(lower(&name.unwrap_or_default()), sort.unwrap_or_else(|| "0".into()));
        }
        Ok(())
    }

    /// The source fields `copyChannelAttributes()` selects.
    fn source_fields(&self) -> Vec<String> {
        let mut fields: Vec<String> = [
            "id",
            "source_id",
            "is_vod",
            "name",
            "name_custom",
            "title",
            "title_custom",
            "stream_id",
            "stream_id_custom",
            "logo_internal",
            "enabled",
            "group",
            "channel",
            "channel_minor",
            "shift",
            "station_id",
            "url",
        ]
        .iter()
        .map(|field| (*field).to_string())
        .collect();
        for mapping in &self.options.mapping {
            if mapping.fallback {
                fields.extend(mapping.targets.iter().cloned());
            } else {
                fields.push(mapping.source.clone());
            }
        }
        fields.extend(self.options.match_attributes.iter().cloned());
        unique(fields)
    }

    /// The target fields it selects.
    fn target_fields(&self) -> Vec<String> {
        let mut fields = vec!["id".to_string()];
        fields.extend(self.options.match_attributes.iter().cloned());
        fields.extend(
            [
                "name_custom",
                "title_custom",
                "stream_id_custom",
                "logo",
                "enabled",
                "group",
                "group_id",
                "shift",
                "channel",
                "channel_minor",
                "station_id",
                "sort",
            ]
            .iter()
            .map(|field| (*field).to_string()),
        );
        unique(fields)
    }

    /// `buildMatchKey()`: each attribute lowercased and trimmed, the channel number with its
    /// minor part; `None` when one is empty.
    fn match_key(&self, channel: &Channel) -> Option<String> {
        let mut parts = Vec::new();
        for attribute in &self.options.match_attributes {
            let value = value(channel, attribute).filter(|value| !value.is_empty())?;
            let mut part = lower(strings::trim(value));
            if attribute == "channel" {
                part.push('.');
                part.push_str(&lower(strings::trim(value_or_empty(channel, "channel_minor"))));
            }
            parts.push(part);
        }
        Some(parts.join("|"))
    }

    /// `buildMatchConditions()` + `applyMatchConditions()`: the prefilter's SQL and bindings,
    /// or `None` when no attribute has a value.
    fn match_conditions(&self, channels: &[Channel], first_bind: usize) -> Option<(String, Vec<String>)> {
        let mut clauses = Vec::new();
        let mut binds = Vec::new();
        let mut any = false;
        for attribute in &self.options.match_attributes {
            let mut values = Vec::new();
            for channel in channels {
                let Some(value) = value(channel, attribute).filter(|value| !value.is_empty()) else {
                    continue;
                };
                let normalized = if attribute == "channel" {
                    value.to_string()
                } else {
                    lower(strings::trim(value))
                };
                if !values.contains(&normalized) {
                    values.push(normalized);
                }
            }
            if values.is_empty() {
                continue;
            }
            any = true;
            if !MATCHABLE_COLUMNS.contains(&attribute.as_str()) {
                continue;
            }
            let placeholders: Vec<String> = values
                .iter()
                .enumerate()
                .map(|(index, _)| {
                    let cast = if attribute == "channel" { "::integer" } else { "" };
                    format!("${}{cast}", first_bind + binds.len() + index)
                })
                .collect();
            let column = if attribute == "channel" {
                "\"channel\"".to_string()
            } else {
                format!("LOWER(TRIM(\"channels\".\"{attribute}\"))")
            };
            clauses.push(format!(" and {column} in ({})", placeholders.join(", ")));
            binds.extend(values);
        }
        any.then(|| (clauses.join(""), binds))
    }

    async fn channels(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        playlist_id: i64,
        fields: &[String],
        extra: &str,
        binds: Vec<String>,
    ) -> Result<Vec<Channel>, String> {
        let select: Vec<String> = fields
            .iter()
            .map(|field| format!("\"{field}\"::text as \"{field}\""))
            .collect();
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {} from channels where channels.playlist_id = $1 and channels.playlist_id is not null and channels.is_aio_failover_clone = false{extra}",
            select.join(", ")
        )))
        .bind(playlist_id);
        for bind in binds {
            query = query.bind(bind);
        }
        let rows = query.fetch_all(&mut **tx).await.map_err(failure)?;
        Ok(rows
            .iter()
            .map(|row| {
                fields
                    .iter()
                    .map(|field| (field.clone(), row.get::<Option<String>, _>(field.as_str())))
                    .collect()
            })
            .collect())
    }

    /// `copyChannelAttributes()`.
    async fn copy(&mut self) -> Result<(), String> {
        let pool = self.pool;
        self.load_groups(pool).await?;
        let source_fields = self.source_fields();
        let target_fields = self.target_fields();
        let (chunked, chunked_fields, other, other_fields) = if self.options.create_if_missing {
            (
                self.options.source_id,
                &source_fields,
                self.options.target_id,
                &target_fields,
            )
        } else {
            (
                self.options.target_id,
                &target_fields,
                self.options.source_id,
                &source_fields,
            )
        };

        let mut after = 0i64;
        loop {
            // `chunkById(1000)`
            let mut tx = pool.begin().await.map_err(failure)?;
            let chunk = self
                .channels(
                    &mut tx,
                    chunked,
                    chunked_fields,
                    &format!(" and channels.id > {after} order by channels.id limit {BATCH}"),
                    Vec::new(),
                )
                .await?;
            tx.commit().await.map_err(failure)?;
            let Some(last) = chunk
                .last()
                .and_then(|row| value(row, "id"))
                .and_then(|id| id.parse::<i64>().ok())
            else {
                break;
            };
            after = last;
            self.copy_chunk(&chunk, other, other_fields).await?;
            if (chunk.len() as i64) < BATCH {
                break;
            }
        }
        self.outcome.results = self.outcome.updated + self.outcome.created;
        Ok(())
    }

    async fn copy_chunk(&mut self, chunk: &[Channel], other: i64, other_fields: &[String]) -> Result<(), String> {
        let Some((conditions, binds)) = self.match_conditions(chunk, 2) else {
            return Ok(());
        };
        let mut tx = self.pool.begin().await.map_err(failure)?;
        let others = self.channels(&mut tx, other, other_fields, &conditions, binds).await?;
        tx.commit().await.map_err(failure)?;
        let mut by_key: HashMap<String, Channel> = HashMap::new();
        for channel in others {
            if let Some(key) = self.match_key(&channel) {
                if by_key.contains_key(&key) {
                    self.outcome.duplicate_match_keys += 1;
                }
                by_key.insert(key, channel);
            }
        }

        // Updates and creations are built outside the chunk's transaction (so the groups they
        // create are committed even when it fails), then written in it
        let mut updates: Vec<(i64, Values)> = Vec::new();
        let mut creates: Vec<Vec<(String, Option<String>)>> = Vec::new();
        for channel in chunk {
            let Some(key) = self.match_key(channel) else {
                continue;
            };
            if self.options.create_if_missing {
                match by_key.get(&key) {
                    Some(target) => {
                        let data = self.update_data(channel, target, None).await?;
                        if !data.is_empty() {
                            updates.push((parse_id(target), data));
                        }
                    }
                    None => creates.push(self.channel_data(channel).await?),
                }
            } else if let Some(source) = by_key.get(&key) {
                let data = self.update_data(source, channel, None).await?;
                if !data.is_empty() {
                    updates.push((parse_id(channel), data));
                }
            }
        }
        if updates.is_empty() && creates.is_empty() {
            return Ok(());
        }

        let mut tx = self.pool.begin().await.map_err(failure)?;
        for (id, data) in &updates {
            // `Channel::query()` (the clone scope) when creating, `DB::table()` otherwise
            let scope = if self.options.create_if_missing {
                " and is_aio_failover_clone = false"
            } else {
                ""
            };
            update_channel(&mut tx, *id, data, &self.now, scope).await?;
        }
        for data in &creates {
            create_channel(&mut tx, data, &self.now).await?;
        }
        tx.commit().await.map_err(failure)?;
        self.outcome.updated += updates.len() as u64;
        self.outcome.created += creates.len() as u64;
        Ok(())
    }

    /// `buildUpdateData()`. A group the target lacks is created (in `tx` when given).
    async fn update_data(
        &mut self,
        source: &Channel,
        target: &Channel,
        tx: Option<&mut Transaction<'_, Postgres>>,
    ) -> Result<Vec<(String, Option<String>)>, String> {
        let mut tx = tx;
        let mut data: Vec<(String, Option<String>)> = Vec::new();
        for mapping in &self.options.mapping.clone() {
            let target_field = mapping.targets[0].clone();
            let source_value = if mapping.fallback {
                mapping
                    .targets
                    .iter()
                    .find_map(|field| value(source, field).map(str::to_string))
            } else {
                value(source, &mapping.source).map(str::to_string)
            };
            let Some(source_value) = source_value else {
                continue;
            };
            if !self.options.overwrite && value(target, &target_field).is_some() {
                continue;
            }

            if target_field == "group" {
                let desired = strings::trim(&source_value).to_string();
                if desired.is_empty() {
                    continue;
                }
                let key = lower(&desired);
                let group_id = match self.groups.get(&key) {
                    Some(id) => {
                        if self.options.overwrite
                            && let Some(sort) = self.source_sort_orders.get(&key)
                        {
                            let statement = sqlx::query(
                                "update groups set sort_order = $1::numeric, updated_at = $2::timestamp where id = $3 and groups.deleted_at is null",
                            )
                            .bind(sort)
                            .bind(&self.now)
                            .bind(*id);
                            match tx.as_deref_mut() {
                                Some(tx) => statement.execute(&mut **tx).await,
                                None => statement.execute(self.pool).await,
                            }
                            .map_err(failure)?;
                        }
                        *id
                    }
                    None => self.create_group(&desired, tx.as_deref_mut()).await?,
                };
                upsert(&mut data, "group", Some(desired));
                upsert(&mut data, "group_id", Some(group_id.to_string()));
                continue;
            }

            upsert(&mut data, &target_field, Some(source_value));
            // A sub-channel part is copied as a pair with its number
            if target_field == "channel" {
                upsert(
                    &mut data,
                    "channel_minor",
                    value(source, "channel_minor").map(str::to_string),
                );
            }
        }
        Ok(data)
    }

    /// `Group::query()->create([...])` for a group name the target lacks.
    async fn create_group(&mut self, name: &str, tx: Option<&mut Transaction<'_, Postgres>>) -> Result<i64, String> {
        let sort = self
            .source_sort_orders
            .get(&lower(name))
            .cloned()
            .unwrap_or_else(|| "0".into());
        let statement = sqlx::query_scalar::<_, i64>(
            "insert into groups (name, playlist_id, user_id, sort_order, created_at, updated_at) \
             values ($1, $2, $3, $4::numeric, $5::timestamp, $5::timestamp) returning id",
        )
        .bind(name)
        .bind(self.options.target_id)
        .bind(self.options.target_user_id)
        .bind(sort)
        .bind(&self.now);
        let id = match tx {
            Some(tx) => statement.fetch_one(&mut **tx).await,
            None => statement.fetch_one(self.pool).await,
        }
        .map_err(failure)?;
        self.groups.insert(lower(name), id);
        Ok(id)
    }

    /// `buildChannelData()`: a new custom channel on the target from a source channel.
    async fn channel_data(&mut self, source: &Channel) -> Result<Vec<(String, Option<String>)>, String> {
        let text = |column: &str| value(source, column).map(str::to_string);
        let mut data = vec![
            ("is_custom".to_string(), Some("true".to_string())),
            ("playlist_id".into(), Some(self.options.target_id.to_string())),
            ("user_id".into(), Some(self.options.target_user_id.to_string())),
            ("is_vod".into(), Some(text("is_vod").unwrap_or_else(|| "false".into()))),
            ("source_id".into(), text("source_id")),
            ("name".into(), text("name")),
            ("title".into(), text("title")),
            ("url".into(), text("url")),
            // `$sourceChannel->logo` isn't among the selected fields, so it reads as null
            ("logo".into(), None),
            ("logo_internal".into(), text("logo_internal")),
            ("stream_id".into(), text("stream_id")),
            ("station_id".into(), text("station_id")),
            ("channel".into(), text("channel")),
            ("channel_minor".into(), text("channel_minor")),
            ("shift".into(), Some(text("shift").unwrap_or_else(|| "0".into()))),
            ("enabled".into(), Some(text("enabled").unwrap_or_else(|| "true".into()))),
            ("group".into(), text("group")),
        ];
        for custom in ["name_custom", "title_custom", "stream_id_custom"] {
            if let Some(value) = text(custom) {
                data.push((custom.into(), Some(value)));
            }
        }
        if let Some(group) = text("group").filter(|group| !strings::falsy(group)) {
            let name = strings::trim(&group).to_string();
            let group_id = match self.groups.get(&lower(&name)) {
                Some(id) => *id,
                None => self.create_group(&name, None).await?,
            };
            data.push(("group_id".into(), Some(group_id.to_string())));
        }
        Ok(data)
    }

    /// `migrateProviderChannels()` (never a dry run here: those stay in the editor).
    async fn migrate(&mut self, migration: &Migration) -> Result<(), String> {
        let mut report: HashMap<String, u64> = [
            "updated",
            "skipped",
            "epg_copied",
            "epg_skipped",
            "epg_conflicts",
            "disabled",
            "unmatched_source",
            "matched",
            "custom_playlist_rows_repointed",
            "custom_playlist_rows_dropped",
        ]
        .iter()
        .map(|key| ((*key).to_string(), 0))
        .collect();
        report.insert("matched".into(), migration.pairs.len() as u64);
        if migration.pairs.is_empty() {
            self.outcome.report = Some(report);
            return Ok(());
        }
        let source_ids: Vec<i64> = migration.pairs.iter().map(|pair| pair.source_id).collect();
        let target_ids: Vec<i64> = migration.pairs.iter().map(|pair| pair.target_id).collect();

        let pool = self.pool;
        let mut tx = pool.begin().await.map_err(failure)?;
        // The group maps, read in the transaction as PHP's are
        for row in sqlx::query(
            "select id, name from groups where groups.playlist_id = $1 and groups.playlist_id is not null and groups.deleted_at is null",
        )
        .bind(self.options.target_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(failure)?
        {
            let name: Option<String> = row.get("name");
            self.groups.insert(lower(&name.unwrap_or_default()), row.get("id"));
        }
        for row in sqlx::query(
            "select name, sort_order::text as sort_order from groups where groups.playlist_id = $1 and groups.playlist_id is not null and groups.deleted_at is null",
        )
        .bind(self.options.source_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(failure)?
        {
            let name: Option<String> = row.get("name");
            let sort: Option<String> = row.get("sort_order");
            self.source_sort_orders
                .insert(lower(&name.unwrap_or_default()), sort.unwrap_or_else(|| "0".into()));
        }

        let source_fields: Vec<String> = [
            "id",
            "name",
            "name_custom",
            "title",
            "title_custom",
            "stream_id",
            "stream_id_custom",
            "logo_internal",
            "enabled",
            "group",
            "channel",
            "channel_minor",
            "shift",
            "sort",
            "station_id",
            "epg_channel_id",
        ]
        .iter()
        .map(|field| (*field).to_string())
        .collect();
        let target_fields: Vec<String> = [
            "id",
            "name_custom",
            "title_custom",
            "stream_id_custom",
            "logo",
            "enabled",
            "group",
            "group_id",
            "shift",
            "channel",
            "channel_minor",
            "station_id",
            "sort",
            "epg_channel_id",
        ]
        .iter()
        .map(|field| (*field).to_string())
        .collect();
        let by_id = |rows: Vec<Channel>| -> HashMap<i64, Channel> {
            rows.into_iter().map(|row| (parse_id(&row), row)).collect()
        };
        let sources = by_id(
            self.channels(
                &mut tx,
                self.options.source_id,
                &source_fields,
                " and channels.id = any($2::bigint[])",
                vec![id_array(&source_ids)],
            )
            .await?,
        );
        let targets = by_id(
            self.channels(
                &mut tx,
                self.options.target_id,
                &target_fields,
                " and channels.id = any($2::bigint[])",
                vec![id_array(&target_ids)],
            )
            .await?,
        );

        let mut updates: Vec<(i64, Values)> = Vec::new();
        for pair in &migration.pairs {
            let (Some(source), Some(target)) = (sources.get(&pair.source_id), targets.get(&pair.target_id)) else {
                *report.get_mut("skipped").unwrap() += 1;
                continue;
            };
            let mut data = self.update_data(source, target, Some(&mut tx)).await?;
            if migration.preserve_epg {
                self.apply_epg_proposal(&mut tx, &mut data, target, pair, &mut report)
                    .await?;
            }
            if data.is_empty() {
                *report.get_mut("skipped").unwrap() += 1;
                continue;
            }
            // `$updates[$targetChannel->id] = ...`: a later pair for the same target replaces it
            match updates.iter_mut().find(|(id, _)| *id == pair.target_id) {
                Some(existing) => existing.1 = data,
                None => updates.push((pair.target_id, data)),
            }
        }
        for (id, data) in &updates {
            update_channel(&mut tx, *id, data, &self.now, " and is_aio_failover_clone = false").await?;
        }
        report.insert("updated".into(), updates.len() as u64);

        // Target-only live channels disabled for a curated-lineup migration
        if migration.disable_target_only {
            let disabled = sqlx::query(
                "update channels set enabled = false, updated_at = $3::timestamp where id in ( \
                 select id from channels where channels.playlist_id = $1 and channels.playlist_id is not null \
                 and channels.is_aio_failover_clone = false and is_vod = false and enabled = true and not (id = any($2::bigint[]))) \
                 and is_aio_failover_clone = false",
            )
            .bind(self.options.target_id)
            .bind(&target_ids)
            .bind(&self.now)
            .execute(&mut *tx)
            .await
            .map_err(failure)?
            .rows_affected();
            report.insert("disabled".into(), disabled);
        }

        if migration.migrate_custom_playlists {
            self.repoint_custom_playlists(&mut tx, &migration.pairs, &mut report)
                .await?;
        }
        tx.commit().await.map_err(failure)?;

        self.outcome.results = report["updated"];
        self.outcome.report = Some(report);
        Ok(())
    }

    /// `applyEpgProposal()`.
    async fn apply_epg_proposal(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        data: &mut Vec<(String, Option<String>)>,
        target: &Channel,
        pair: &Pair,
        report: &mut HashMap<String, u64>,
    ) -> Result<(), String> {
        let Some(proposed) = pair.epg_channel_id else {
            *report.get_mut("epg_skipped").unwrap() += 1;
            return Ok(());
        };
        let current = value(target, "epg_channel_id")
            .and_then(|id| id.parse::<i64>().ok())
            .filter(|id| *id != 0);
        if current == Some(proposed) {
            return Ok(());
        }
        if current.is_some() && !pair.epg_confirmed {
            *report.get_mut("epg_conflicts").unwrap() += 1;
            *report.get_mut("epg_skipped").unwrap() += 1;
            return Ok(());
        }
        let exists: bool = sqlx::query_scalar("select exists(select 1 from epg_channels where id = $1)")
            .bind(proposed)
            .fetch_one(&mut **tx)
            .await
            .map_err(failure)?;
        if !exists {
            *report.get_mut("epg_skipped").unwrap() += 1;
            return Ok(());
        }
        upsert(data, "epg_channel_id", Some(proposed.to_string()));
        *report.get_mut("epg_copied").unwrap() += 1;
        Ok(())
    }

    /// `repointCustomPlaylistMemberships()`, but the group tags (moved by the editor).
    async fn repoint_custom_playlists(
        &mut self,
        tx: &mut Transaction<'_, Postgres>,
        pairs: &[Pair],
        report: &mut HashMap<String, u64>,
    ) -> Result<(), String> {
        let mut source_to_target: HashMap<i64, i64> = HashMap::new();
        for pair in pairs {
            source_to_target.insert(pair.source_id, pair.target_id);
        }
        let sources: Vec<i64> = source_to_target.keys().copied().collect();
        let rows = sqlx::query(
            "select channel_id, custom_playlist_id from channel_custom_playlist where channel_id = any($1::bigint[])",
        )
        .bind(&sources)
        .fetch_all(&mut **tx)
        .await
        .map_err(failure)?;
        if rows.is_empty() {
            return Ok(());
        }
        let targets: Vec<i64> = source_to_target.values().copied().collect();
        let existing: HashSet<(i64, i64)> = sqlx::query(
            "select channel_id, custom_playlist_id from channel_custom_playlist where channel_id = any($1::bigint[])",
        )
        .bind(&targets)
        .fetch_all(&mut **tx)
        .await
        .map_err(failure)?
        .iter()
        .map(|row| (row.get("channel_id"), row.get("custom_playlist_id")))
        .collect();

        let (mut repointed, mut dropped) = (0, 0);
        for row in rows {
            let (channel_id, custom_playlist_id): (i64, i64) = (row.get("channel_id"), row.get("custom_playlist_id"));
            let target = source_to_target[&channel_id];
            if existing.contains(&(target, custom_playlist_id)) {
                sqlx::query("delete from channel_custom_playlist where channel_id = $1 and custom_playlist_id = $2")
                    .bind(channel_id)
                    .bind(custom_playlist_id)
                    .execute(&mut **tx)
                    .await
                    .map_err(failure)?;
                dropped += 1;
                continue;
            }
            sqlx::query(
                "update channel_custom_playlist set channel_id = $1 where channel_id = $2 and custom_playlist_id = $3",
            )
            .bind(target)
            .bind(channel_id)
            .bind(custom_playlist_id)
            .execute(&mut **tx)
            .await
            .map_err(failure)?;
            repointed += 1;
            self.outcome.tag_candidates.push(TagCandidate {
                source_channel_id: channel_id,
                target_channel_id: target,
                custom_playlist_id,
            });
        }
        report.insert("custom_playlist_rows_repointed".into(), repointed);
        report.insert("custom_playlist_rows_dropped".into(), dropped);
        Ok(())
    }
}

fn value_or_empty<'a>(channel: &'a Channel, column: &str) -> &'a str {
    value(channel, column).unwrap_or("")
}

fn parse_id(channel: &Channel) -> i64 {
    value(channel, "id").and_then(|id| id.parse().ok()).unwrap_or(0)
}

fn id_array(ids: &[i64]) -> String {
    format!("{{{}}}", ids.iter().map(i64::to_string).collect::<Vec<_>>().join(","))
}

fn unique(values: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    values.into_iter().filter(|value| seen.insert(value.clone())).collect()
}

/// Set a column in an update, replacing an earlier value (PHP array keys).
fn upsert(data: &mut Vec<(String, Option<String>)>, column: &str, value: Option<String>) {
    match data.iter_mut().find(|(name, _)| name == column) {
        Some(existing) => existing.1 = value,
        None => data.push((column.to_string(), value)),
    }
}

/// `->where('id', $id)->update($updateData)`, `updated_at` stamped now.
async fn update_channel(
    tx: &mut Transaction<'_, Postgres>,
    id: i64,
    data: &[(String, Option<String>)],
    now: &str,
    scope: &str,
) -> Result<(), String> {
    let sets: Vec<String> = data
        .iter()
        .enumerate()
        .map(|(index, (column, _))| format!("\"{column}\" = ${}::{}", index + 1, column_type(column)))
        .collect();
    let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
        "update channels set {}, updated_at = ${}::timestamp where id = ${}{scope}",
        sets.join(", "),
        data.len() + 1,
        data.len() + 2
    )));
    for (_, value) in data {
        query = query.bind(value.clone());
    }
    query.bind(now).bind(id).execute(&mut **tx).await.map_err(failure)?;
    Ok(())
}

/// `Channel::create($channelData)`, with what its model hooks add: a uuid, the group's stream
/// profile, and the merged group check.
async fn create_channel(
    tx: &mut Transaction<'_, Postgres>,
    data: &[(String, Option<String>)],
    now: &str,
) -> Result<(), String> {
    let group_id = data
        .iter()
        .find(|(column, _)| column == "group_id")
        .and_then(|(_, value)| value.as_deref())
        .and_then(|id| id.parse::<i64>().ok());
    let mut columns: Vec<String> = data.iter().map(|(column, _)| format!("\"{column}\"")).collect();
    let mut values: Vec<String> = data
        .iter()
        .enumerate()
        .map(|(index, (column, _))| format!("${}::{}", index + 1, column_type(column)))
        .collect();
    let next = data.len() + 1;
    columns.extend(["\"uuid\"".to_string(), "\"created_at\"".into(), "\"updated_at\"".into()]);
    values.extend([
        format!("${next}"),
        format!("${}::timestamp", next + 1),
        format!("${}::timestamp", next + 1),
    ]);

    if let Some(group_id) = group_id {
        let group = sqlx::query("select stream_profile_id, is_merged from groups where id = $1 and deleted_at is null")
            .bind(group_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(failure)?;
        if let Some(group) = group {
            if group.get::<bool, _>("is_merged") {
                return Err(
                    "Channels cannot be assigned to a merged group; assign them to one of its child groups instead."
                        .into(),
                );
            }
            if let Some(profile) = group.get::<Option<i64>, _>("stream_profile_id") {
                columns.push("\"stream_profile_id\"".into());
                values.push(profile.to_string());
            }
        }
    }

    let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
        "insert into channels ({}) values ({})",
        columns.join(", "),
        values.join(", ")
    )));
    for (_, value) in data {
        query = query.bind(value.clone());
    }
    query
        .bind(laravel::str::uuid7().to_string())
        .bind(now)
        .execute(&mut **tx)
        .await
        .map_err(failure)?;
    Ok(())
}
