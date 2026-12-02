//! `ProcessM3uImport::processXtreamApi()` and `processXtreamChannelCollections()`: fetch the
//! provider's categories and streams, sync the playlist's source groups and categories,
//! create or update its groups, and stage the channel rows for `chunks::import()`.
//!
//! Steps that run editor PHP (model events, bouquet and alias renames, notifications) are
//! collected in [`Deferred`] and handed back to the editor with the outcome.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use laravel::db::sqlx::{self, PgPool, Row};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::provider::{self, Provider, RequestFailed, Throttle};
use super::rules::{self, GroupFilter, UrlRule, UrlRules};
use super::sql::{self, Cell};
use super::{ChannelRow, Kind, StagedChunk, staging};
use crate::php::{self, Key};
use crate::php_time;

/// What the editor's `ProcessM3uImport` knows when it hands the Xtream import over: the
/// playlist's settings, and the snapshots its constructor took.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub playlist_id: i64,
    pub user_id: i64,
    pub batch_no: String,
    pub base_url: String,
    pub username: String,
    pub password: String,
    #[serde(default = "default_output")]
    pub output: String,
    #[serde(default)]
    pub import_options: Vec<String>,
    pub user_agent: String,
    #[serde(default = "default_true")]
    pub verify_tls: bool,
    #[serde(default)]
    pub import_via_category: bool,
    #[serde(default)]
    pub preprocess: bool,
    #[serde(default)]
    pub use_regex: bool,
    #[serde(default)]
    pub selected_groups: Vec<Value>,
    #[serde(default)]
    pub included_group_prefixes: Vec<String>,
    #[serde(default)]
    pub selected_vod_groups: Vec<Value>,
    #[serde(default)]
    pub included_vod_group_prefixes: Vec<String>,
    #[serde(default)]
    pub selected_categories: Vec<Value>,
    #[serde(default)]
    pub included_category_prefixes: Vec<String>,
    #[serde(default)]
    pub enabled_live_groups: Vec<Value>,
    #[serde(default)]
    pub enabled_vod_groups: Vec<Value>,
    #[serde(default)]
    pub enabled_categories: Vec<Value>,
    #[serde(default)]
    pub url_rules: Vec<UrlRule>,
    #[serde(default = "default_true")]
    pub epg_map_enabled: bool,
    #[serde(default = "default_true")]
    pub can_merge_enabled: bool,
    #[serde(default = "default_true")]
    pub probe_enabled: bool,
    #[serde(default)]
    pub enable_channels: bool,
    #[serde(default)]
    pub enable_vod_channels: bool,
    #[serde(default)]
    pub enable_series: bool,
    #[serde(default)]
    pub auto_sort: bool,
    #[serde(default)]
    pub auto_sort_groups: bool,
    #[serde(default)]
    pub auto_sort_categories: bool,
    /// `Storage::disk('local')->path($playlist->folder_path)`
    pub folder: PathBuf,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub throttle: Throttle,
}

fn default_output() -> String {
    "ts".into()
}

fn default_true() -> bool {
    true
}

/// Editor-side steps the import owes, applied by `App\Jobs\RustWorker\PlaylistImportStaged`
/// (or `PlaylistImportFailed`) in the order PHP would have run them.
#[derive(Debug, Default, Serialize)]
pub struct Deferred {
    /// The `player_api.php` user info, when the provider answered 200.
    pub user_info: Option<Value>,
    /// `import_prefs` keys whose selections the provider renamed.
    pub import_prefs: serde_json::Map<String, Value>,
    /// `[type, [[old, new], …]]` for `Bouquet::applyProviderRenames()` and
    /// `PlaylistAlias::applyProviderGroupRenames()`.
    pub renames: Vec<(String, Vec<(String, Value)>)>,
    /// `[type, names]` for `Bouquet::appendNewGroupNames()`.
    pub new_group_names: Vec<(String, Vec<Value>)>,
}

/// How the staging ended, for the editor.
#[derive(Debug, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    /// Groups were only discovered: the editor notifies and completes the playlist.
    Preprocessed { live_enabled: bool, vod_enabled: bool },
    /// Rows are staged for `playlist.import-chunks`.
    Staged {
        stage_file: PathBuf,
        live_enabled: bool,
        vod_enabled: bool,
        live_chunks: usize,
        vod_chunks: usize,
        series_categories: Vec<SeriesCategory>,
        previous_series_batch_no: Option<String>,
    },
}

/// A series category to import, for `ProcessM3uImportSeriesChunk`.
#[derive(Debug, Serialize)]
pub struct SeriesCategory {
    pub category_id: Value,
    pub category_name: Value,
    pub auto_enable: bool,
}

/// A failure the editor reports like `ProcessM3uImport` does: `sendError()` for a provider
/// answer that isn't 200, or the generic exception handler.
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Failure {
    SendError { message: String, error: String },
    Exception { message: String },
}

impl From<RequestFailed> for Failure {
    fn from(failed: RequestFailed) -> Self {
        Failure::Exception {
            message: failed.message,
        }
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Failure::Exception { message }
    }
}

impl From<sqlx::Error> for Failure {
    fn from(error: sqlx::Error) -> Self {
        Failure::Exception {
            message: error.to_string(),
        }
    }
}

impl From<laravel::Error> for Failure {
    fn from(error: laravel::Error) -> Self {
        Failure::Exception {
            message: error.to_string(),
        }
    }
}

/// The provider's category list, with a cached `firstWhere('category_id', …)`.
struct Categories {
    items: Vec<Value>,
    lookups: HashMap<String, Option<usize>>,
}

impl Categories {
    fn new(items: Vec<Value>) -> Self {
        Self {
            items,
            lookups: HashMap::new(),
        }
    }

    /// `$categories->firstWhere('category_id', $id)`: the first loosely equal id.
    fn first_where(&mut self, id: &Value) -> Option<&Value> {
        let cache_key = id.to_string();
        let items = &self.items;
        let found = *self.lookups.entry(cache_key).or_insert_with(|| {
            items
                .iter()
                .position(|category| php::loose_eq(category.get("category_id").unwrap_or(&Value::Null), id))
        });
        found.map(|index| &self.items[index])
    }
}

/// `$category['category_name'] ?? ''`
fn category_name(category: Option<&Value>) -> Value {
    match category.and_then(|category| category.get("category_name")) {
        None | Some(Value::Null) => Value::String(String::new()),
        Some(name) => name.clone(),
    }
}

/// The list in a decoded response: `collect($response->json())` iterates an array's
/// elements or an object's values.
fn listed(value: Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items,
        Value::Object(map) => map.into_iter().map(|(_, value)| value).collect(),
        _ => Vec::new(),
    }
}

/// `$item->{$property}` on a json-machine item: PHP's warning (an `ErrorException` in a
/// queued job) when it's missing.
fn property<'a>(item: &'a Value, name: &str) -> Result<&'a Value, String> {
    match item {
        Value::Object(map) => map
            .get(name)
            .ok_or_else(|| format!("Undefined property: stdClass::${name}")),
        Value::Null => Err(format!("Attempt to read property \"{name}\" on null")),
        Value::Array(_) => Err(format!("Attempt to read property \"{name}\" on array")),
        Value::Bool(_) => Err(format!("Attempt to read property \"{name}\" on bool")),
        Value::Number(number) if number.is_f64() => Err(format!("Attempt to read property \"{name}\" on float")),
        Value::Number(_) => Err(format!("Attempt to read property \"{name}\" on int")),
        Value::String(_) => Err(format!("Attempt to read property \"{name}\" on string")),
    }
}

/// `$item->{$property} ?? null`
fn optional<'a>(item: &'a Value, name: &str) -> Option<&'a Value> {
    item.get(name).filter(|value| !value.is_null())
}

/// `(int) $value` of a decoded JSON value.
fn php_int(value: &Value) -> i64 {
    match value {
        Value::Null => 0,
        Value::Bool(bool) => i64::from(*bool),
        Value::Number(number) => number.as_i64().unwrap_or_else(|| {
            number
                .as_f64()
                .map_or(0, |float| if float.is_finite() { float as i64 } else { 0 })
        }),
        Value::String(string) => php::int(string),
        Value::Array(items) => i64::from(!items.is_empty()),
        Value::Object(_) => 1,
    }
}

/// `is_numeric($value)`
fn is_numeric(value: &Value) -> bool {
    match value {
        Value::Number(_) => true,
        Value::String(string) => php::numeric(string).is_some(),
        _ => false,
    }
}

/// `mb_substr((string) $value, 0, 255) ?: null`
fn stream_type(item: &Value) -> Cell {
    let value: String = php::to_string(optional(item, "stream_type").unwrap_or(&Value::Null))
        .chars()
        .take(255)
        .collect();
    (!php::falsy(&value)).then_some(value)
}

pub struct Imported {
    pub outcome: Outcome,
    pub deferred: Deferred,
}

/// Runs the import up to the staged rows. On failure the [`Deferred`] steps gathered so far
/// still go back to the editor.
pub async fn stage(options: &Options) -> (Result<Outcome, Failure>, Deferred) {
    let mut deferred = Deferred::default();
    let result = run(options, &mut deferred).await;
    (result, deferred)
}

async fn run(options: &Options, deferred: &mut Deferred) -> Result<Outcome, Failure> {
    let pool = sql::pool().await?;
    let timezone = php_time::timezone(options.timezone.as_deref());
    let provider = Provider {
        user_agent: options.user_agent.clone(),
        verify_tls: options.verify_tls,
        throttle: options.throttle.clone(),
    };
    let url_rules = UrlRules::new(options.url_rules.clone());

    let base = &options.base_url;
    let credentials = format!("username={}&password={}", options.username, options.password);
    let api = |action: &str| format!("{base}/player_api.php?{credentials}&action={action}");

    let live_enabled = options.import_options.iter().any(|option| option == "live");
    let vod_enabled = options.import_options.iter().any(|option| option == "vod");
    let series_enabled = options.import_options.iter().any(|option| option == "series");

    let mut live_filter = GroupFilter::new(
        options.selected_groups.clone(),
        &options.included_group_prefixes,
        options.use_regex,
    );
    let mut vod_filter = GroupFilter::new(
        options.selected_vod_groups.clone(),
        &options.included_vod_group_prefixes,
        options.use_regex,
    );
    let mut series_filter = GroupFilter::new(
        options.selected_categories.clone(),
        &options.included_category_prefixes,
        options.use_regex,
    );
    let preprocessing_live = options.preprocess && live_filter.is_empty();
    let preprocessing_vod = options.preprocess && vod_filter.is_empty();

    let user_info = provider
        .get(&format!("{base}/player_api.php?{credentials}"), 30)
        .await?;
    if user_info.status().as_u16() == 200 {
        deferred.user_info = Some(provider::json(&user_info));
    }

    tokio::fs::create_dir_all(&options.folder)
        .await
        .map_err(|error| error.to_string())?;

    // Live categories and streams
    let mut live_categories = Categories::new(Vec::new());
    let mut live_streams: Vec<PathBuf> = Vec::new();
    let mut temporary_files: Vec<PathBuf> = Vec::new();
    if live_enabled {
        let response = provider.get(&api("get_live_categories"), 60 * 5).await?;
        if response.status().as_u16() != 200 {
            let error = response.text().into_owned();
            return Err(Failure::SendError {
                message: format!("Error processing Live categories: {error}"),
                error,
            });
        }
        live_categories = Categories::new(listed(provider::json(&response)));

        let live_file = options.folder.join("live_streams.json");
        let _ = tokio::fs::remove_file(&live_file).await;
        if !preprocessing_live {
            if options.import_via_category {
                for category in live_categories.items.clone() {
                    let category_id = php::to_string(category.get("category_id").unwrap_or(&Value::Null));
                    if options.preprocess && !live_filter.includes(&category_name(Some(&category)))? {
                        continue;
                    }
                    let file =
                        options
                            .folder
                            .join(format!("live_cat_{}_{}.json", options.batch_no, temporary_files.len()));
                    temporary_files.push(file.clone());
                    provider
                        .download(
                            &format!("{}&category_id={category_id}", api("get_live_streams")),
                            &file,
                            60,
                        )
                        .await?;
                    live_streams.push(file);
                }
            } else {
                let status = provider.download(&api("get_live_streams"), &live_file, 60 * 5).await?;
                if status != 200 {
                    let error = tokio::fs::read_to_string(&live_file).await.unwrap_or_default();
                    return Err(Failure::SendError {
                        message: format!("Error processing Live streams: {error}"),
                        error,
                    });
                }
                live_streams.push(live_file);
            }
            set_progress(&pool, options.playlist_id, "progress", 5.0, &timezone).await?;
        }
    }

    // VOD categories and streams
    let mut vod_categories = Categories::new(Vec::new());
    let mut vod_streams: Vec<PathBuf> = Vec::new();
    if vod_enabled {
        let response = provider.get(&api("get_vod_categories"), 60).await?;
        if response.status().as_u16() != 200 {
            let error = response.text().into_owned();
            return Err(Failure::SendError {
                message: format!("Error processing VOD categories: {error}"),
                error,
            });
        }
        vod_categories = Categories::new(listed(provider::json(&response)));

        let vod_file = options.folder.join("vod_streams.json");
        let _ = tokio::fs::remove_file(&vod_file).await;
        if !preprocessing_vod {
            if options.import_via_category {
                for category in vod_categories.items.clone() {
                    let category_id = php::to_string(category.get("category_id").unwrap_or(&Value::Null));
                    if options.preprocess && !vod_filter.includes(&category_name(Some(&category)))? {
                        continue;
                    }
                    let file =
                        options
                            .folder
                            .join(format!("vod_cat_{}_{}.json", options.batch_no, temporary_files.len()));
                    temporary_files.push(file.clone());
                    provider
                        .download(
                            &format!("{}&category_id={category_id}", api("get_vod_streams")),
                            &file,
                            60,
                        )
                        .await?;
                    vod_streams.push(file);
                }
            } else {
                let status = provider.download(&api("get_vod_streams"), &vod_file, 60 * 5).await?;
                if status != 200 {
                    let error = tokio::fs::read_to_string(&vod_file).await.unwrap_or_default();
                    return Err(Failure::SendError {
                        message: format!("Error processing VOD streams: {error}"),
                        error,
                    });
                }
                vod_streams.push(vod_file);
            }
            set_progress(&pool, options.playlist_id, "vod_progress", 5.0, &timezone).await?;
        }
    }

    // Series categories (malformed, non-array entries are dropped)
    let series_categories: Option<Vec<Value>> = if series_enabled {
        let response = provider.get(&api("get_series_categories"), 60).await?;
        if response.status().as_u16() != 200 {
            let error = response.text().into_owned();
            return Err(Failure::SendError {
                message: format!("Error processing Series categories: {error}"),
                error,
            });
        }
        Some(
            listed(provider::json(&response))
                .into_iter()
                .filter(|category| category.is_object() || category.is_array())
                .collect(),
        )
    } else {
        None
    };

    let result = import_collections(
        options,
        &pool,
        &timezone,
        &url_rules,
        Collections {
            live_enabled,
            vod_enabled,
            live_categories,
            vod_categories,
            live_streams,
            vod_streams,
            series_categories,
        },
        Filters {
            live: &mut live_filter,
            vod: &mut vod_filter,
            series: &mut series_filter,
        },
        deferred,
    )
    .await;

    for file in temporary_files {
        let _ = tokio::fs::remove_file(file).await;
    }
    result
}

struct Collections {
    live_enabled: bool,
    vod_enabled: bool,
    live_categories: Categories,
    vod_categories: Categories,
    live_streams: Vec<PathBuf>,
    vod_streams: Vec<PathBuf>,
    series_categories: Option<Vec<Value>>,
}

struct Filters<'a> {
    live: &'a mut GroupFilter,
    vod: &'a mut GroupFilter,
    series: &'a mut GroupFilter,
}

/// `processXtreamChannelCollections()`
async fn import_collections(
    options: &Options,
    pool: &PgPool,
    timezone: &TimeZone,
    url_rules: &UrlRules,
    mut collections: Collections,
    filters: Filters<'_>,
    deferred: &mut Deferred,
) -> Result<Outcome, Failure> {
    let playlist_id = options.playlist_id;
    let now = || wall_clock(php_time::now(timezone), timezone);

    // Source groups first, so renamed selections apply to this sync's channels
    let live_groups = if collections.live_enabled {
        collections.live_categories.items.clone()
    } else {
        Vec::new()
    };
    let vod_groups = if collections.vod_enabled {
        collections.vod_categories.items.clone()
    } else {
        Vec::new()
    };
    let live_sync = sync_source_groups(
        pool,
        options,
        &live_groups,
        "live",
        "selected_groups",
        filters.live,
        deferred,
        &now,
    )
    .await?;
    let vod_sync = sync_source_groups(
        pool,
        options,
        &vod_groups,
        "vod",
        "selected_vod_groups",
        filters.vod,
        deferred,
        &now,
    )
    .await?;

    // applyRenamesToEnabledGroupSnapshot()
    let rename = |names: &[Value], renames: &[(String, Value)]| -> Vec<Value> {
        names
            .iter()
            .map(|name| {
                let key = Key::from_php_string(&php::to_string(name));
                renames
                    .iter()
                    .rev()
                    .find(|(old, _)| Key::from_php_string(old) == key)
                    .map_or_else(|| name.clone(), |(_, new)| new.clone())
            })
            .collect()
    };
    let enabled_live_groups = rename(&options.enabled_live_groups, &live_sync.renames);
    let enabled_vod_groups = rename(&options.enabled_vod_groups, &vod_sync.renames);

    let (mut group_order, live_positions, vod_positions) = if options.auto_sort_groups {
        (
            Some(live_groups.len() as i64 + vod_groups.len() as i64 + 1),
            category_positions(&live_groups, 0),
            category_positions(&vod_groups, live_groups.len() as i64),
        )
    } else {
        (None, HashMap::new(), HashMap::new())
    };

    let preprocessing_live = options.preprocess && filters.live.is_empty();
    let preprocessing_vod = options.preprocess && filters.vod.is_empty();

    let stage_file = options.folder.join(format!("rust-import-{}.jsonl", options.batch_no));
    let mut stage = staging::Writer::create(&stage_file).map_err(|error| error.to_string())?;
    let mut live_chunks = 0;
    let mut vod_chunks = 0;

    for kind in [Kind::Live, Kind::Vod] {
        let (enabled, files, categories, filter, enabled_groups, by_default, positions, sync, preprocessing) =
            match kind {
                Kind::Live => (
                    collections.live_enabled,
                    &collections.live_streams,
                    &mut collections.live_categories,
                    &*filters.live,
                    &enabled_live_groups,
                    options.enable_channels,
                    &live_positions,
                    &live_sync,
                    preprocessing_live,
                ),
                Kind::Vod => (
                    collections.vod_enabled,
                    &collections.vod_streams,
                    &mut collections.vod_categories,
                    &*filters.vod,
                    &enabled_vod_groups,
                    options.enable_vod_channels,
                    &vod_positions,
                    &vod_sync,
                    preprocessing_vod,
                ),
            };
        if !enabled || files.is_empty() {
            continue;
        }

        // Build every row, grouped by provider group in first-seen order (`groupBy('group')`)
        let mut groups: Vec<(String, Vec<ChannelRow>)> = Vec::new();
        let mut group_index: HashMap<Key, usize> = HashMap::new();
        let mut channel_no = 0_i64;
        for file in files {
            let file = file.clone();
            let mut on_item = |item: Value| -> Result<(), String> {
                channel_no += 1;
                let category_id = optional(&item, "category_id").cloned().unwrap_or(Value::Null);
                let group = category_name(categories.first_where(&category_id));
                if options.preprocess && !filter.includes(&group)? {
                    return Ok(());
                }

                let row = build_row(kind, &item, &group, channel_no, options, url_rules, timezone)?;
                let enabled = by_default || enabled_groups.iter().any(|name| php::loose_eq(name, &group));
                let row = ChannelRow { enabled, ..row };

                let key = Key::from_php_string(&php::to_string(&group));
                let index = *group_index.entry(key.clone()).or_insert_with(|| {
                    let name = match &key {
                        Key::Int(int) => int.to_string(),
                        Key::Str(string) => string.clone(),
                    };
                    groups.push((name, Vec::new()));
                    groups.len() - 1
                });
                groups[index].1.push(row);
                Ok(())
            };
            tokio::task::block_in_place(|| provider::for_each_item(&file, &mut on_item))?;
        }
        let progress_column = if kind == Kind::Live { "progress" } else { "vod_progress" };
        set_progress(pool, playlist_id, progress_column, 10.0, timezone).await?;

        if preprocessing {
            continue;
        }

        for (group_name, rows) in groups {
            let source_group_id = sync
                .groups_by_name
                .get(&Key::from_php_string(&group_name))
                .and_then(|category| category.get("category_id"))
                .filter(|id| !id.is_null())
                .cloned();
            let group = upsert_group(
                pool,
                options,
                kind,
                &group_name,
                source_group_id.as_ref(),
                positions,
                &mut group_order,
                &now(),
            )
            .await?;

            for rows in rows.chunks(50) {
                stage
                    .write(&StagedChunk {
                        format: super::Format::Xtream,
                        kind,
                        group_id: group.id,
                        group_name: group.name.clone(),
                        rows: rows.to_vec(),
                    })
                    .map_err(|error| error.to_string())?;
                match kind {
                    Kind::Live => live_chunks += 1,
                    Kind::Vod => vod_chunks += 1,
                }
            }
        }
    }
    stage.finish().map_err(|error| error.to_string())?;

    // The previous series sync's batch, before this sync stamps the categories
    let previous_series_batch_no: Option<String> = sqlx::query_scalar(
        "select max(\"import_batch_no\") from \"categories\" where \"playlist_id\" = $1 and \"source_category_id\" is not null and \"import_batch_no\" != $2",
    )
    .bind(playlist_id)
    .bind(&options.batch_no)
    .fetch_one(pool)
    .await?;

    let mut series_to_import = Vec::new();
    if let Some(series_categories) = &collections.series_categories {
        if !series_categories.is_empty() {
            sync_source_categories(pool, options, series_categories, filters.series, deferred, &now).await?;
            let positions = if options.auto_sort_categories {
                category_positions(series_categories, 0)
            } else {
                HashMap::new()
            };
            for category in series_categories {
                if options.preprocess && !filters.series.includes(&category_name(Some(category)))? {
                    continue;
                }
                upsert_category(pool, options, category, &positions, &now()).await?;
            }
        }

        for category in series_categories {
            let name = category_name(Some(category));
            if options.preprocess && !filters.series.includes(&name)? {
                continue;
            }
            series_to_import.push(SeriesCategory {
                category_id: category.get("category_id").cloned().unwrap_or(Value::Null),
                category_name: category.get("category_name").cloned().unwrap_or(Value::Null),
                auto_enable: options.enable_series
                    || options
                        .enabled_categories
                        .iter()
                        .any(|enabled| php::loose_eq(enabled, &name)),
            });
        }
    }

    if preprocessing_live && preprocessing_vod {
        let _ = std::fs::remove_file(&stage_file);
        return Ok(Outcome::Preprocessed {
            live_enabled: collections.live_enabled,
            vod_enabled: collections.vod_enabled,
        });
    }

    clear_previous_new_flags(pool, playlist_id, &options.batch_no, &now()).await?;

    Ok(Outcome::Staged {
        stage_file,
        live_enabled: collections.live_enabled,
        vod_enabled: collections.vod_enabled,
        live_chunks,
        vod_chunks,
        series_categories: series_to_import,
        previous_series_batch_no,
    })
}

/// One channel row as the live/VOD stream generators build it.
fn build_row(
    kind: Kind,
    item: &Value,
    group: &Value,
    channel_no: i64,
    options: &Options,
    url_rules: &UrlRules,
    timezone: &TimeZone,
) -> Result<ChannelRow, String> {
    let base = &options.base_url;
    let (user, password) = (&options.username, &options.password);

    let (url_prefix, extension) = match kind {
        Kind::Live => (format!("{base}/live/{user}/{password}"), None),
        Kind::Vod => {
            let extension = optional(item, "container_extension")
                .cloned()
                .unwrap_or_else(|| Value::String("mp4".into()));
            (format!("{base}/movie/{user}/{password}"), Some(extension))
        }
    };

    let name = sql::cell(property(item, "name")?);
    let stream_id = property(item, "stream_id")?;
    let url = match &extension {
        None => format!("{url_prefix}/{}.{}", php::to_string(stream_id), options.output),
        Some(extension) => format!(
            "{url_prefix}/{}.{}",
            php::to_string(stream_id),
            php::to_string(extension)
        ),
    };
    let logo =
        php::to_string(optional(item, "stream_icon").unwrap_or(&Value::String(String::new()))).replace(' ', "%20");
    let (channel, channel_minor) = rules::channel_number(optional(item, "num"));
    let group_text = sql::cell(group);

    let mut row = ChannelRow {
        title: name.clone(),
        name,
        url: Some(url_rules.apply(url)),
        logo_internal: Some(logo),
        channel: channel.map(|number| number.to_string()),
        channel_minor: channel_minor.map(|number| number.to_string()),
        group_internal: group_text,
        stream_id: None,
        enabled: false,
        catchup: None,
        shift: 0,
        stream_type: stream_type(item),
        container_extension: None,
        year: None,
        has_year: false,
        rating: None,
        rating_5based: None,
        source_added_at: None,
        source_id: sql::cell(stream_id),
        sort: options.auto_sort.then_some(channel_no),
        station_id: None,
        lang: None,
        country: None,
        catchup_source: None,
        tvg_shift: None,
        extvlcopt: None,
        kodidrop: None,
        source_key: None,
    };

    match kind {
        Kind::Live => {
            // Prefer the EPG id for mapping, when set (`??` keeps an empty string)
            row.stream_id = sql::cell(optional(item, "epg_channel_id").unwrap_or(stream_id));
            row.catchup = optional(item, "tv_archive").and_then(sql::cell);
            row.shift = php_int(optional(item, "tv_archive_duration").unwrap_or(&Value::Null)) * 24;
        }
        Kind::Vod => {
            row.stream_id = sql::cell(stream_id);
            row.container_extension = extension.as_ref().and_then(sql::cell);
            let year = optional(item, "year");
            row.has_year = year.is_some_and(php::filled);
            row.year = year.and_then(sql::cell);
            row.rating = optional(item, "rating").and_then(sql::cell);
            row.rating_5based = optional(item, "rating_5based").and_then(sql::cell);
            row.source_added_at = optional(item, "added")
                .filter(|added| is_numeric(added) && php_int(added) > 0)
                .and_then(|added| Timestamp::from_second(php_int(added)).ok())
                .map(|added| wall_clock(added, timezone));
        }
    }

    Ok(row)
}

/// `Y-m-d H:i:s` in the app timezone, as Carbon's `toDateTimeString()`.
pub fn wall_clock(timestamp: Timestamp, timezone: &TimeZone) -> String {
    timestamp
        .to_zoned_datetime(timezone.clone())
        .datetime()
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string()
}

/// `$playlist->update([$column => $value])` for the import's progress markers.
pub async fn set_progress(
    pool: &PgPool,
    playlist_id: i64,
    column: &str,
    value: f64,
    timezone: &TimeZone,
) -> Result<(), sqlx::Error> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "update \"playlists\" set \"{column}\" = $1, \"updated_at\" = $2::timestamp where \"id\" = $3"
    )))
    .bind(value)
    .bind(wall_clock(php_time::now(timezone), timezone))
    .bind(playlist_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// `providerCategoryPositions()`: each category id's 1-based position, after `offset`.
fn category_positions(categories: &[Value], offset: i64) -> HashMap<Key, i64> {
    let mut positions = HashMap::new();
    for (index, category) in categories.iter().enumerate() {
        if let Some(id) = category.get("category_id").filter(|id| !id.is_null()) {
            positions.insert(Key::from_php_string(&php::to_string(id)), offset + index as i64 + 1);
        }
    }
    positions
}

/// `resolveGroupSortOrder()`
fn group_sort_order(
    source_group_id: Option<&Value>,
    positions: &HashMap<Key, i64>,
    group_order: &mut Option<i64>,
) -> Option<i64> {
    let order = group_order.as_mut()?;
    if let Some(position) = source_group_id.and_then(|id| positions.get(&Key::from_php_string(&php::to_string(id)))) {
        return Some(*position);
    }
    let resolved = *order;
    *order += 1;
    Some(resolved)
}

struct GroupRow {
    id: i64,
    name: String,
}

/// The group lookup, create and update for one provider group.
#[allow(clippy::too_many_arguments)]
async fn upsert_group(
    pool: &PgPool,
    options: &Options,
    kind: Kind,
    group_name: &str,
    source_group_id: Option<&Value>,
    positions: &HashMap<Key, i64>,
    group_order: &mut Option<i64>,
    now: &str,
) -> Result<GroupRow, Failure> {
    let kind_name = kind.as_str();
    let find = |column: &'static str, value: Cell| async move {
        let cast = if column == "source_group_id" { "::bigint" } else { "" };
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "select \"id\", \"name\", \"name_internal\", \"deleted_at\" is not null as \"trashed\" from \"groups\" \
             where (\"{column}\" = $1{cast} and \"playlist_id\" = $2 and \"user_id\" = $3 and \"custom\" = false and \"type\" = $4) limit 1"
        )))
        .bind(value)
        .bind(options.playlist_id)
        .bind(options.user_id)
        .bind(kind_name)
        .fetch_optional(pool)
        .await
    };

    let mut existing = None;
    if let Some(source_group_id) = source_group_id {
        existing = find("source_group_id", sql::cell(source_group_id)).await?;
    }
    if existing.is_none() {
        existing = find("name_internal", sql::text(group_name)).await?;
    }

    let source_group_cell = source_group_id.and_then(sql::cell);
    let Some(existing) = existing else {
        let sort_order = group_sort_order(source_group_id, positions, group_order);
        let id: i64 = sqlx::query_scalar(
            "insert into \"groups\" (\"name\", \"name_internal\", \"source_group_id\", \"playlist_id\", \"user_id\", \"import_batch_no\", \"new\", \"type\", \"sort_order\", \"updated_at\", \"created_at\") \
             values ($1, $1, $2::bigint, $3, $4, $5, true, $6, coalesce($7::numeric, 9999), $8::timestamp, $8::timestamp) returning \"id\"",
        )
        .bind(group_name)
        .bind(source_group_cell)
        .bind(options.playlist_id)
        .bind(options.user_id)
        .bind(&options.batch_no)
        .bind(kind_name)
        .bind(sort_order.map(|order| order.to_string()))
        .bind(now)
        .fetch_one(pool)
        .await?;
        return Ok(GroupRow {
            id,
            name: group_name.to_string(),
        });
    };

    let id: i64 = existing.try_get("id")?;
    let name: Option<String> = existing.try_get("name")?;
    let name_internal: Option<String> = existing.try_get("name_internal")?;
    let trashed: bool = existing.try_get("trashed")?;

    // A provider rename syncs name_internal, and the name when the user hasn't customized it
    let renamed = name_internal.as_deref() != Some(group_name);
    let rename_name = renamed && name == name_internal;
    let sort_order = group_sort_order(source_group_id, positions, group_order);

    sqlx::query(
        "update \"groups\" set \"import_batch_no\" = $2, \"new\" = $3, \"source_group_id\" = $4::bigint, \
         \"name_internal\" = case when $5 then $6 else \"name_internal\" end, \
         \"name\" = case when $7 then $6 else \"name\" end, \
         \"sort_order\" = coalesce($8::numeric, \"sort_order\"), \"deleted_at\" = null, \"updated_at\" = $9::timestamp \
         where \"id\" = $1",
    )
    .bind(id)
    .bind(&options.batch_no)
    .bind(trashed)
    .bind(source_group_cell)
    .bind(renamed)
    .bind(group_name)
    .bind(rename_name)
    .bind(sort_order.map(|order| order.to_string()))
    .bind(now)
    .execute(pool)
    .await?;

    let name = if rename_name {
        // Group::updated: channels follow the group's new name
        sqlx::query("update \"channels\" set \"group\" = $1, \"updated_at\" = $2::timestamp where \"group_id\" = $3")
            .bind(group_name)
            .bind(now)
            .bind(id)
            .execute(pool)
            .await?;
        group_name.to_string()
    } else {
        name.unwrap_or_default()
    };

    Ok(GroupRow { id, name })
}

struct SourceGroupSync {
    renames: Vec<(String, Value)>,
    groups_by_name: HashMap<Key, Value>,
}

/// `syncSourceGroupType()`
#[allow(clippy::too_many_arguments)]
async fn sync_source_groups(
    pool: &PgPool,
    options: &Options,
    groups: &[Value],
    kind: &str,
    selected_key: &str,
    filter: &mut GroupFilter,
    deferred: &mut Deferred,
    now: &impl Fn() -> String,
) -> Result<SourceGroupSync, Failure> {
    let playlist_id = options.playlist_id;
    let field = |group: &Value, name: &str| group.get(name).cloned().unwrap_or(Value::Null);
    let category_ids = loose_unique(
        groups
            .iter()
            .map(|group| field(group, "category_id"))
            .filter(|id| !id.is_null()),
    );
    let id_cells: Vec<Cell> = category_ids.iter().map(sql::cell).collect();
    let current_names: Vec<Cell> = groups
        .iter()
        .map(|group| sql::cell(&field(group, "category_name")))
        .collect();

    let names_before: HashSet<Key> = sqlx::query_scalar::<_, Option<String>>(
        "select \"name\" from \"source_groups\" where \"playlist_id\" = $1 and \"type\" = $2",
    )
    .bind(playlist_id)
    .bind(kind)
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|name| Key::from_php_string(&name.unwrap_or_default()))
    .collect();

    // Prune stale rows first, so a rename below can claim a name a stale row held
    if !groups.is_empty() {
        sqlx::query(
            "delete from \"source_groups\" where \"playlist_id\" = $1 and \"type\" = $2 and \
             ((\"source_group_id\" is not null and \"source_group_id\" <> all($3::text[]::bigint[])) \
              or (\"source_group_id\" is null and \"name\" <> all($4::text[])))",
        )
        .bind(playlist_id)
        .bind(kind)
        .bind(&id_cells)
        .bind(&current_names)
        .execute(pool)
        .await?;
    }

    #[derive(Clone)]
    struct SourceGroup {
        id: i64,
        name: Option<String>,
        source_group_id: Option<i64>,
    }
    let id_cells = &id_cells;
    let load = |query: &'static str| async move {
        sqlx::query(query)
            .bind(playlist_id)
            .bind(kind)
            .bind(id_cells)
            .fetch_all(pool)
            .await
            .map(|rows| {
                rows.into_iter()
                    .map(|row| SourceGroup {
                        id: row.get("id"),
                        name: row.get("name"),
                        source_group_id: row.get("source_group_id"),
                    })
                    .collect::<Vec<_>>()
            })
    };

    let mut existing_by_source_id: HashMap<Key, SourceGroup> = HashMap::new();
    if !category_ids.is_empty() {
        for row in load(
            "select \"id\", \"name\", \"source_group_id\" from \"source_groups\" where \"playlist_id\" = $1 and \"type\" = $2 \
             and \"source_group_id\" = any($3::text[]::bigint[])",
        )
        .await?
        {
            if let Some(source_group_id) = row.source_group_id {
                existing_by_source_id.insert(Key::Int(source_group_id), row);
            }
        }
    }
    let mut name_index: HashMap<Key, SourceGroup> = HashMap::new();
    for row in load(
        "select \"id\", \"name\", \"source_group_id\" from \"source_groups\" where \"playlist_id\" = $1 and \"type\" = $2 \
         and $3::text[] is not null",
    )
    .await?
    {
        name_index.insert(Key::from_php_string(row.name.as_deref().unwrap_or("")), row);
    }

    let mut renames: Vec<(String, Value)> = Vec::new();
    let mut conflicted: Vec<Value> = Vec::new();
    for group in groups {
        let category_id = field(group, "category_id");
        if category_id.is_null() {
            continue;
        }
        let category_name = field(group, "category_name");
        let Some(existing) = existing_by_source_id
            .get(&Key::from_php_string(&php::to_string(&category_id)))
            .cloned()
        else {
            continue;
        };
        let existing_name = existing.name.clone().unwrap_or_default();
        if !strictly_equal(existing.name.as_deref(), &category_name) {
            let new_key = Key::from_php_string(&php::to_string(&category_name));
            if let Some(conflict) = name_index.get(&new_key).filter(|conflict| conflict.id != existing.id) {
                if conflict.source_group_id.is_none() {
                    // A legacy row absorbs the rename; the id-tracked row is superseded
                    sqlx::query("delete from \"source_groups\" where \"id\" = $1")
                        .bind(existing.id)
                        .execute(pool)
                        .await?;
                    renames.push((existing_name.clone(), category_name.clone()));
                    name_index.remove(&Key::from_php_string(&existing_name));
                    continue;
                }
                // A different current category owns the name: skip this one this run
                conflicted.push(category_id.clone());
                continue;
            }

            renames.push((existing_name.clone(), category_name.clone()));
            name_index.insert(new_key, existing.clone());
            name_index.remove(&Key::from_php_string(&existing_name));
            if php::to_string(&category_name) != existing_name {
                sqlx::query(
                    "update \"source_groups\" set \"name\" = $1, \"updated_at\" = $2::timestamp where \"id\" = $3",
                )
                .bind(sql::cell(&category_name))
                .bind(now())
                .bind(existing.id)
                .execute(pool)
                .await?;
            }
        }
    }

    if !renames.is_empty() {
        filter.apply_renames(&renames);
        deferred
            .import_prefs
            .insert(selected_key.to_string(), Value::Array(filter.selected.clone()));
        deferred.renames.push((kind.to_string(), renames.clone()));
    }

    for chunk in groups.chunks(50) {
        let mut seen: HashSet<String> = HashSet::new();
        let mut rows: Vec<Vec<Cell>> = Vec::new();
        for group in chunk {
            let category_id = field(group, "category_id");
            if category_id.is_null() || conflicted.contains(&category_id) {
                continue;
            }
            let category_name = field(group, "category_name");
            let unique = format!("{}{playlist_id}{kind}", php::to_string(&category_name));
            if !loose_insert(&mut seen, unique) {
                continue;
            }
            let timestamp = now();
            rows.push(vec![
                sql::cell(&category_name),
                sql::int(playlist_id),
                sql::cell(&category_id),
                sql::text(kind),
                sql::text(timestamp.clone()),
                sql::text(timestamp),
            ]);
        }
        sql::upsert(
            pool,
            "source_groups",
            &[
                sql::column("name", "varchar"),
                sql::column("playlist_id", "bigint"),
                sql::column("source_group_id", "bigint"),
                sql::column("type", "varchar"),
                sql::column("created_at", "timestamp"),
                sql::column("updated_at", "timestamp"),
            ],
            &rows,
            &["name", "playlist_id", "type"],
            &["source_group_id", "updated_at"],
        )
        .await?;
    }

    let new_names: Vec<Value> = loose_unique(groups.iter().map(|group| field(group, "category_name")))
        .into_iter()
        .filter(|name| {
            let key = Key::from_php_string(&php::to_string(name));
            !name.is_null() && !name_index.contains_key(&key) && !names_before.contains(&key)
        })
        .collect();
    deferred.new_group_names.push((kind.to_string(), new_names));

    // `$groups->unique('category_name')->keyBy('category_name')`
    let mut groups_by_name = HashMap::new();
    for group in loose_unique_by(groups.iter().cloned(), |group| field(group, "category_name")) {
        groups_by_name.insert(
            Key::from_php_string(&php::to_string(&field(&group, "category_name"))),
            group,
        );
    }

    Ok(SourceGroupSync {
        renames,
        groups_by_name,
    })
}

/// `syncSourceCategories()`
async fn sync_source_categories(
    pool: &PgPool,
    options: &Options,
    categories: &[Value],
    filter: &mut GroupFilter,
    deferred: &mut Deferred,
    now: &impl Fn() -> String,
) -> Result<(), Failure> {
    let playlist_id = options.playlist_id;
    let field = |category: &Value, name: &str| category.get(name).cloned().unwrap_or(Value::Null);
    let categories = loose_unique_by(
        categories
            .iter()
            .filter(|category| !field(category, "category_id").is_null() && !field(category, "category_name").is_null())
            .cloned(),
        |category| field(category, "category_id"),
    );
    let ids: Vec<Cell> = categories
        .iter()
        .map(|category| sql::cell(&field(category, "category_id")))
        .collect();

    sqlx::query(
        "delete from \"source_categories\" where \"playlist_id\" = $1 and \"source_category_id\" <> all($2::text[]::bigint[])",
    )
    .bind(playlist_id)
    .bind(&ids)
    .execute(pool)
    .await?;

    let mut existing_names: HashMap<Key, Option<String>> = HashMap::new();
    for row in
        sqlx::query("select \"name\", \"source_category_id\" from \"source_categories\" where \"playlist_id\" = $1")
            .bind(playlist_id)
            .fetch_all(pool)
            .await?
    {
        let id: Option<i64> = row.get("source_category_id");
        let key = id.map_or(Key::Str(String::new()), Key::Int);
        existing_names.insert(key, row.get("name"));
    }

    let mut renames = Vec::new();
    for category in &categories {
        let key = Key::from_php_string(&php::to_string(&field(category, "category_id")));
        if let Some(Some(old)) = existing_names.get(&key) {
            let name = field(category, "category_name");
            if !strictly_equal(Some(old), &name) {
                renames.push((old.clone(), name));
            }
        }
    }

    for chunk in categories.chunks(50) {
        let rows: Vec<Vec<Cell>> = chunk
            .iter()
            .map(|category| {
                let timestamp = now();
                vec![
                    sql::cell(&field(category, "category_name")),
                    sql::int(playlist_id),
                    sql::cell(&field(category, "category_id")),
                    sql::text(timestamp.clone()),
                    sql::text(timestamp),
                ]
            })
            .collect();
        sql::upsert(
            pool,
            "source_categories",
            &[
                sql::column("name", "varchar"),
                sql::column("playlist_id", "bigint"),
                sql::column("source_category_id", "bigint"),
                sql::column("created_at", "timestamp"),
                sql::column("updated_at", "timestamp"),
            ],
            &rows,
            &["source_category_id", "playlist_id"],
            &["name", "updated_at"],
        )
        .await?;
    }

    if !renames.is_empty() {
        filter.apply_renames(&renames);
        deferred
            .import_prefs
            .insert("selected_categories".into(), Value::Array(filter.selected.clone()));
        deferred.renames.push(("series".into(), renames));
    }
    Ok(())
}

/// The series category create or update.
async fn upsert_category(
    pool: &PgPool,
    options: &Options,
    category: &Value,
    positions: &HashMap<Key, i64>,
    now: &str,
) -> Result<(), Failure> {
    let category_id = category.get("category_id").cloned().unwrap_or(Value::Null);
    let name = category
        .get("category_name")
        .ok_or_else(|| "Undefined array key \"category_name\"".to_string())?;
    let sort_order = positions
        .get(&Key::from_php_string(&php::to_string(&category_id)))
        .map(|order| order.to_string());

    let id_condition = if category_id.is_null() {
        "\"source_category_id\" is null"
    } else {
        "\"source_category_id\" = $2::integer"
    };
    let existing: Option<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "select \"id\" from \"categories\" where (\"playlist_id\" = $1 and {id_condition}) limit 1"
    )))
    .bind(options.playlist_id)
    .bind(sql::cell(&category_id))
    .fetch_optional(pool)
    .await?;

    match existing {
        None => {
            sqlx::query(
                "insert into \"categories\" (\"playlist_id\", \"name\", \"name_internal\", \"source_category_id\", \"user_id\", \"import_batch_no\", \"sort_order\", \"updated_at\", \"created_at\") \
                 values ($1, $2, $2, $3::integer, $4, $5, coalesce($6::numeric, 9999), $7::timestamp, $7::timestamp)",
            )
            .bind(options.playlist_id)
            .bind(sql::cell(name))
            .bind(sql::cell(&category_id))
            .bind(options.user_id)
            .bind(&options.batch_no)
            .bind(sort_order)
            .bind(now)
            .execute(pool)
            .await?;
        }
        Some(id) => {
            sqlx::query(
                "update \"categories\" set \"name_internal\" = $2, \"import_batch_no\" = $3, \
                 \"sort_order\" = coalesce($4::numeric, \"sort_order\"), \"updated_at\" = $5::timestamp where \"id\" = $1",
            )
            .bind(id)
            .bind(sql::cell(name))
            .bind(&options.batch_no)
            .bind(sort_order)
            .bind(now)
            .execute(pool)
            .await?;
        }
    }
    Ok(())
}

/// `clearPreviousNewFlags()`
pub(super) async fn clear_previous_new_flags(
    pool: &PgPool,
    playlist_id: i64,
    batch_no: &str,
    now: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "update \"groups\" set \"new\" = false, \"updated_at\" = $3::timestamp where \"groups\".\"playlist_id\" = $1 \
         and \"groups\".\"playlist_id\" is not null and \"new\" = true and (\"import_batch_no\" is null or \"import_batch_no\" != $2) \
         and \"groups\".\"deleted_at\" is null",
    )
    .bind(playlist_id)
    .bind(batch_no)
    .bind(now)
    .execute(pool)
    .await?;
    for table in ["channels", "series"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "update \"{table}\" set \"new\" = false, \"updated_at\" = $2::timestamp where \"{table}\".\"playlist_id\" = $1 \
             and \"{table}\".\"playlist_id\" is not null and \"new\" = true"
        )))
        .bind(playlist_id)
        .bind(now)
        .execute(pool)
        .await?;
    }
    Ok(())
}

/// PHP's `$databaseString === $providerValue`.
fn strictly_equal(stored: Option<&str>, provider: &Value) -> bool {
    match (stored, provider) {
        (None, Value::Null) => true,
        (Some(stored), Value::String(value)) => stored == value,
        _ => false,
    }
}

/// `Collection::unique()` (loose comparison), keeping first occurrences.
fn loose_unique(values: impl Iterator<Item = Value>) -> Vec<Value> {
    loose_unique_by(values, Clone::clone)
}

fn loose_unique_by(values: impl Iterator<Item = Value>, key: impl Fn(&Value) -> Value) -> Vec<Value> {
    let mut kept: Vec<(Value, Value)> = Vec::new();
    for value in values {
        let id = key(&value);
        if !kept.iter().any(|(seen, _)| php::loose_eq(seen, &id)) {
            kept.push((id, value));
        }
    }
    kept.into_iter().map(|(_, value)| value).collect()
}

/// Insert into a set of strings compared like PHP's loose `==`; false when already present.
pub fn loose_insert(seen: &mut HashSet<String>, value: String) -> bool {
    let canonical = match php::numeric(&value) {
        Some(number) => match value.trim().parse::<i64>() {
            Ok(int) => format!("#i{int}"),
            Err(_) => format!("#f{}", number.to_bits()),
        },
        None => format!("s{value}"),
    };
    seen.insert(canonical)
}

/// The payload of the editor callbacks: deferred steps plus the outcome or failure.
pub fn callback_data(options: &Options, deferred: &Deferred, extra: Value, context: &Value) -> Value {
    json!({
        "playlist_id": options.playlist_id,
        "batch_no": options.batch_no,
        "deferred": deferred,
        "result": extra,
        "context": context,
    })
}
