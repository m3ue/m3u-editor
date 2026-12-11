//! `CopyAttributesToPlaylist`'s writes: a playlist's channel attributes copied onto another
//! playlist's matching channels (optionally creating the missing ones), or a provider
//! migration's reviewed pairs applied. The editor resolves the attribute mapping, the migration
//! plan and its fingerprint check first, and sends the notification (and moves the custom
//! playlist group tags, which go through Spatie's `findOrCreate()`) afterwards.
//!
//! The copied columns are chosen at run time, as in PHP's `->select($fields)` and
//! `->update($updateData)`. Their values are read as text and written back as their column's
//! type, so they round-trip as Eloquent's casts leave them.

use std::collections::{HashMap, HashSet};

use laravel::db::AssertSqlSafe;
use laravel::db::{self, Builder, Condition, Expr, IntoExpr, col};
use laravel::numeric::Decimal;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};

use crate::models::{Channel as ChannelModel, EpgChannel, Group};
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

/// A text value written back as its column's type, as a `$n::type` cast reads the text
/// Postgres wrote for it (a null bound as that type).
fn typed(column: &str, value: Option<&str>) -> Result<Expr, String> {
    fn parse<T: std::str::FromStr>(column: &str, text: &str) -> Result<T, String> {
        text.parse()
            .map_err(|_| format!("invalid input for column \"{column}\": \"{text}\""))
    }
    Ok(match column {
        "enabled" | "is_vod" | "is_custom" => value
            .map(|text| match text {
                "true" | "t" => Ok(true),
                "false" | "f" => Ok(false),
                _ => Err(format!("invalid input for column \"{column}\": \"{text}\"")),
            })
            .transpose()?
            .into_expr(),
        "group_id" | "epg_channel_id" | "playlist_id" | "user_id" | "stream_profile_id" => {
            value.map(|text| parse::<i64>(column, text)).transpose()?.into_expr()
        }
        "channel" | "shift" => value.map(|text| parse::<i32>(column, text)).transpose()?.into_expr(),
        "channel_minor" => value.map(|text| parse::<i16>(column, text)).transpose()?.into_expr(),
        "sort" => value
            .map(|text| parse::<Decimal>(column, text))
            .transpose()?
            .into_expr(),
        _ => value.map(str::to_owned).into_expr(),
    })
}

fn failure(error: laravel::Error) -> String {
    error.to_string()
}

/// `DB::transaction()` around `work`: its error rolls the transaction back and is returned
/// as it was.
async fn in_transaction<T>(work: impl AsyncFnOnce() -> Result<T, String>) -> Result<T, String> {
    let mut failed = None;
    let result = db::transaction(async |_| match work().await {
        Ok(value) => Ok(value),
        Err(message) => {
            let error = laravel::Error::msg(message.clone());
            failed = Some(message);
            Err(error)
        }
    })
    .await;
    match (result, failed) {
        (_, Some(message)) => Err(message),
        (result, None) => result.map_err(failure),
    }
}

/// A row of text columns, by name.
struct TextRow(Channel);

impl db::FromRow for TextRow {
    fn from_row(row: &db::Row) -> laravel::Result<Self> {
        let mut columns = HashMap::new();
        for name in row.column_names() {
            columns.insert(name.to_owned(), row.try_get::<Option<String>>(name)?);
        }
        Ok(Self(columns))
    }
}

pub async fn run(options: &Options, timezone: &TimeZone) -> Result<Outcome, String> {
    let now = app_time::column(app_time::instant(), timezone);
    let mut copier = Copier {
        options,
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
    now: DateTime,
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
    async fn load_groups(&mut self) -> Result<(), String> {
        let groups = |playlist_id: i64| {
            Group::query()
                .filter(col("groups.playlist_id").eq(playlist_id))
                .filter(col("groups.playlist_id").is_not_null())
                .filter(col("groups.deleted_at").is_null())
        };
        let targets = groups(self.options.target_id)
            .select_column("id")
            .add_select(["name"])
            .get::<(i64, Option<String>)>()
            .await
            .map_err(failure)?;
        for (id, name) in targets {
            self.groups.insert(lower(&name.unwrap_or_default()), id);
        }
        let sources = groups(self.options.source_id)
            .select_column("name")
            .add_select(["sort_order"])
            .get::<(Option<String>, Decimal)>()
            .await
            .map_err(failure)?;
        for (name, sort) in sources {
            self.source_sort_orders
                .insert(lower(&name.unwrap_or_default()), sort.to_string());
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

    /// `buildMatchConditions()` + `applyMatchConditions()`: the prefilter's conditions, or
    /// `None` when no attribute has a value.
    fn match_conditions(&self, channels: &[Channel]) -> Result<Option<Vec<Condition>>, String> {
        let mut conditions = Vec::new();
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
            if attribute == "channel" {
                let numbers = values
                    .iter()
                    .map(|value| typed("channel", Some(value)))
                    .collect::<Result<Vec<_>, _>>()?;
                conditions.push(col("channel").is_in(numbers));
            } else {
                // `whereRaw('LOWER(TRIM(...))')`, over a column from the list above
                let column = db::raw!(AssertSqlSafe(format!("LOWER(TRIM(\"channels\".\"{attribute}\"))")));
                conditions.push(db::expr(column).is_in(values));
            }
        }
        Ok(any.then_some(conditions))
    }

    /// The playlist's channels (clones excluded), each field read as the text Postgres writes
    /// for it; the builder has no cast, so each is a `::text` selection of a known field.
    fn channels(&self, playlist_id: i64, fields: &[String]) -> Builder {
        let select: Vec<_> = fields
            .iter()
            .map(|field| db::raw!(AssertSqlSafe(format!("\"{field}\"::text"))).alias(field.clone()))
            .collect();
        db::table("channels")
            .select(select)
            .filter(col("channels.playlist_id").eq(playlist_id))
            .filter(col("channels.playlist_id").is_not_null())
            .filter(col("channels.is_aio_failover_clone").eq(false))
    }

    async fn rows(query: Builder) -> Result<Vec<Channel>, String> {
        Ok(query
            .get::<TextRow>()
            .await
            .map_err(failure)?
            .into_iter()
            .map(|row| row.0)
            .collect())
    }

    /// `copyChannelAttributes()`.
    async fn copy(&mut self) -> Result<(), String> {
        self.load_groups().await?;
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
            let chunk = Self::rows(
                self.channels(chunked, chunked_fields)
                    .filter(col("channels.id").gt(after))
                    .order_by(col("channels.id").asc())
                    .limit(BATCH as u64),
            )
            .await?;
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
        let Some(conditions) = self.match_conditions(chunk)? else {
            return Ok(());
        };
        let mut query = self.channels(other, other_fields);
        for condition in conditions {
            query = query.filter(condition);
        }
        let others = Self::rows(query).await?;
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
                        let data = self.update_data(channel, target).await?;
                        if !data.is_empty() {
                            updates.push((parse_id(target), data));
                        }
                    }
                    None => creates.push(self.channel_data(channel).await?),
                }
            } else if let Some(source) = by_key.get(&key) {
                let data = self.update_data(source, channel).await?;
                if !data.is_empty() {
                    updates.push((parse_id(channel), data));
                }
            }
        }
        if updates.is_empty() && creates.is_empty() {
            return Ok(());
        }

        let (now, clone_scope) = (self.now, self.options.create_if_missing);
        in_transaction(async || {
            for (id, data) in &updates {
                // `Channel::query()` (the clone scope) when creating, `DB::table()` otherwise
                update_channel(*id, data, now, clone_scope).await?;
            }
            for data in &creates {
                create_channel(data, now).await?;
            }
            Ok(())
        })
        .await?;
        self.outcome.updated += updates.len() as u64;
        self.outcome.created += creates.len() as u64;
        Ok(())
    }

    /// `buildUpdateData()`. A group the target lacks is created (in the transaction a caller
    /// runs it in).
    async fn update_data(
        &mut self,
        source: &Channel,
        target: &Channel,
    ) -> Result<Vec<(String, Option<String>)>, String> {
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
                            Group::query()
                                .filter(Group::id.eq(*id))
                                .filter(Group::deleted_at.is_null())
                                .update_values(
                                    db::Values::new()
                                        .set("sort_order", typed("sort", Some(sort))?)
                                        .set("updated_at", self.now),
                                )
                                .await
                                .map_err(failure)?;
                        }
                        *id
                    }
                    None => self.create_group(&desired).await?,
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
    async fn create_group(&mut self, name: &str) -> Result<i64, String> {
        let sort = self
            .source_sort_orders
            .get(&lower(name))
            .cloned()
            .unwrap_or_else(|| "0".into());
        let id = db::table("groups")
            .insert_get_id(
                db::Values::new()
                    .set("name", name)
                    .set("playlist_id", self.options.target_id)
                    .set("user_id", self.options.target_user_id)
                    .set("sort_order", typed("sort", Some(&sort))?)
                    .set("created_at", self.now)
                    .set("updated_at", self.now),
                "id",
            )
            .await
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
                None => self.create_group(&name).await?,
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
        in_transaction(async || self.migrate_pairs(migration, report).await).await
    }

    /// The migration's writes, in its transaction.
    async fn migrate_pairs(&mut self, migration: &Migration, mut report: HashMap<String, u64>) -> Result<(), String> {
        let source_ids: Vec<i64> = migration.pairs.iter().map(|pair| pair.source_id).collect();
        let target_ids: Vec<i64> = migration.pairs.iter().map(|pair| pair.target_id).collect();
        // The group maps, read in the transaction as PHP's are
        self.load_groups().await?;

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
            Self::rows(
                self.channels(self.options.source_id, &source_fields)
                    .filter(col("channels.id").is_in(source_ids)),
            )
            .await?,
        );
        let targets = by_id(
            Self::rows(
                self.channels(self.options.target_id, &target_fields)
                    .filter(col("channels.id").is_in(target_ids.clone())),
            )
            .await?,
        );

        let mut updates: Vec<(i64, Values)> = Vec::new();
        for pair in &migration.pairs {
            let (Some(source), Some(target)) = (sources.get(&pair.source_id), targets.get(&pair.target_id)) else {
                *report.get_mut("skipped").unwrap() += 1;
                continue;
            };
            let mut data = self.update_data(source, target).await?;
            if migration.preserve_epg {
                self.apply_epg_proposal(&mut data, target, pair, &mut report).await?;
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
            update_channel(*id, data, self.now, true).await?;
        }
        report.insert("updated".into(), updates.len() as u64);

        // Target-only live channels disabled for a curated-lineup migration
        if migration.disable_target_only {
            let target_only = db::table("channels")
                .select(["id"])
                .filter(col("channels.playlist_id").eq(self.options.target_id))
                .filter(col("channels.playlist_id").is_not_null())
                .filter(col("channels.is_aio_failover_clone").eq(false))
                .filter(col("is_vod").eq(false))
                .filter(col("enabled").eq(true))
                .filter(col("id").is_not_in(target_ids));
            let disabled = ChannelModel::query()
                .filter(col("id").is_in(target_only))
                .filter(col("is_aio_failover_clone").eq(false))
                .update_values(db::Values::new().set("enabled", false).set("updated_at", self.now))
                .await
                .map_err(failure)?;
            report.insert("disabled".into(), disabled);
        }

        if migration.migrate_custom_playlists {
            self.repoint_custom_playlists(&migration.pairs, &mut report).await?;
        }

        self.outcome.results = report["updated"];
        self.outcome.report = Some(report);
        Ok(())
    }

    /// `applyEpgProposal()`.
    async fn apply_epg_proposal(
        &self,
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
        let exists = EpgChannel::query()
            .filter(EpgChannel::id.eq(proposed))
            .exists()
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
        pairs: &[Pair],
        report: &mut HashMap<String, u64>,
    ) -> Result<(), String> {
        let mut source_to_target: HashMap<i64, i64> = HashMap::new();
        for pair in pairs {
            source_to_target.insert(pair.source_id, pair.target_id);
        }
        let sources: Vec<i64> = source_to_target.keys().copied().collect();
        let memberships = |channels: Vec<i64>| {
            db::table("channel_custom_playlist")
                .select(["channel_id", "custom_playlist_id"])
                .filter(col("channel_id").is_in(channels))
                .get::<(i64, i64)>()
        };
        let rows = memberships(sources).await.map_err(failure)?;
        if rows.is_empty() {
            return Ok(());
        }
        let targets: Vec<i64> = source_to_target.values().copied().collect();
        let existing: HashSet<(i64, i64)> = memberships(targets).await.map_err(failure)?.into_iter().collect();

        let (mut repointed, mut dropped) = (0, 0);
        for (channel_id, custom_playlist_id) in rows {
            let target = source_to_target[&channel_id];
            let membership = || {
                db::table("channel_custom_playlist")
                    .filter(col("channel_id").eq(channel_id))
                    .filter(col("custom_playlist_id").eq(custom_playlist_id))
            };
            if existing.contains(&(target, custom_playlist_id)) {
                membership().delete().await.map_err(failure)?;
                dropped += 1;
                continue;
            }
            membership()
                .update(db::Values::new().set("channel_id", target))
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

/// `->where('id', $id)->update($updateData)`, `updated_at` stamped now; `clone_scope` for
/// `Channel::query()`, whose global scope leaves the AIO failover clones out.
async fn update_channel(
    id: i64,
    data: &[(String, Option<String>)],
    now: DateTime,
    clone_scope: bool,
) -> Result<(), String> {
    let mut values = db::Values::new();
    for (column, value) in data {
        values = values.set(column.as_str(), typed(column, value.as_deref())?);
    }
    db::table("channels")
        .filter(col("id").eq(id))
        .when(clone_scope, |query| {
            query.filter(col("is_aio_failover_clone").eq(false))
        })
        .update(values.set("updated_at", now))
        .await
        .map_err(failure)?;
    Ok(())
}

/// `Channel::create($channelData)`, with what its model hooks add: a uuid, the group's stream
/// profile, and the merged group check.
async fn create_channel(data: &[(String, Option<String>)], now: DateTime) -> Result<(), String> {
    let group_id = data
        .iter()
        .find(|(column, _)| column == "group_id")
        .and_then(|(_, value)| value.as_deref())
        .and_then(|id| id.parse::<i64>().ok());
    let mut values = db::Values::new();
    for (column, value) in data {
        values = values.set(column.as_str(), typed(column, value.as_deref())?);
    }
    values = values
        .set("uuid", laravel::str::uuid7().to_string())
        .set("created_at", now)
        .set("updated_at", now);

    if let Some(group_id) = group_id {
        let group = Group::query()
            .filter(Group::id.eq(group_id))
            .filter(Group::deleted_at.is_null())
            .select_column("stream_profile_id")
            .add_select(["is_merged"])
            .first::<(Option<i64>, bool)>()
            .await
            .map_err(failure)?;
        if let Some((profile, is_merged)) = group {
            if is_merged {
                return Err(
                    "Channels cannot be assigned to a merged group; assign them to one of its child groups instead."
                        .into(),
                );
            }
            if let Some(profile) = profile {
                values = values.set("stream_profile_id", profile);
            }
        }
    }

    db::table("channels").insert(values).await.map_err(failure)?;
    Ok(())
}
/// What "All Attributes" copies, in `getAttributeMapping()`'s order.
pub const ALL_ATTRIBUTES: &[&str] = &[
    "logo_internal",
    "name",
    "title",
    "stream_id",
    "station_id",
    "enabled",
    "group",
    "shift",
    "channel",
    "sort",
];

/// `CopyAttributesToPlaylist::getAttributeMapping()` for the selected attributes, as its
/// `rustOptions()` sends it: each source field once, where it was first selected, and
/// unknown ones skipped.
pub fn attribute_mapping(attributes: &[impl AsRef<str>]) -> Vec<Mapping> {
    let mut mapping: Vec<Mapping> = Vec::new();
    for attribute in attributes {
        let (source, targets): (&str, &[&str]) = match attribute.as_ref() {
            "logo" | "logo_internal" => ("logo_internal", &["logo"]),
            "name" => ("name", &["name_custom", "name"]),
            "title" => ("title", &["title_custom", "title"]),
            "stream_id" => ("stream_id", &["stream_id_custom", "stream_id"]),
            direct @ ("enabled" | "station_id" | "group" | "shift" | "channel" | "sort") => (direct, &[]),
            _ => continue,
        };
        let entry = Mapping {
            source: source.to_owned(),
            targets: if targets.is_empty() {
                vec![source.to_owned()]
            } else {
                targets.iter().map(|target| (*target).to_owned()).collect()
            },
            fallback: targets.len() > 1,
        };
        match mapping.iter_mut().find(|existing| existing.source == source) {
            Some(existing) => *existing = entry,
            None => mapping.push(entry),
        }
    }
    mapping
}
