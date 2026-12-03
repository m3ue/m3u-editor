//! `App\Jobs\SyncVodStrmFiles` for a playlist: write a `.strm` file (and optionally a movie
//! `.nfo`) per enabled VOD channel, track each file in `strm_file_mappings` so renames move
//! it, then clean up orphaned files and empty directories.
//!
//! The editor sends what needs its PHP services: the stream file settings (`toSyncSettings()`),
//! the legacy General Settings, and the proxy URL prefix built from the playlist's owner and
//! internal password. It refreshes media servers, notifies and completes the phase afterwards.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use laravel::db::sqlx::{self, PgPool, Row};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::php;
use crate::playlist_import::xtream::wall_clock;
use crate::preg::Pattern;

const CHANNEL_MORPH: &str = "App\\Models\\Channel";

/// What the editor resolves for `SyncVodStrmFiles` before the channels are processed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VodOptions {
    pub playlist_id: i64,
    #[serde(default)]
    pub user_id: Option<i64>,
    /// `default_vod_stream_file_setting_id`
    #[serde(default)]
    pub global_setting_id: Option<i64>,
    /// Every stream file setting a channel or group may use: id => `toSyncSettings()`.
    #[serde(default)]
    pub stream_file_settings: HashMap<String, Map<String, Value>>,
    /// The legacy General Settings' sync settings (`resolveVodSyncSettings()`'s fallback),
    /// without the sync location.
    #[serde(default)]
    pub legacy_settings: Map<String, Value>,
    #[serde(default)]
    pub legacy_sync_location: Option<String>,
    /// `getBaseUrl("/movie/{owner}/{password}/")`: the proxy URL up to the channel id.
    pub proxy_url_prefix: String,
    #[serde(default)]
    pub prefer_media_server_sources: bool,
}

#[derive(Debug, Default, Serialize)]
pub struct VodCounts {
    pub total: usize,
    pub sync_locations: usize,
    pub orphans_removed: usize,
}

/// One `strm_file_mappings` row.
#[derive(Debug, Clone)]
struct Mapping {
    id: i64,
    sync_location: String,
    current_path: String,
    current_url: String,
    path_options: Option<String>,
    nfo_hash: Option<String>,
}

impl Mapping {
    fn from_row(row: &sqlx::postgres::PgRow) -> Self {
        Self {
            id: row.get("id"),
            sync_location: row.get("sync_location"),
            current_path: row.get::<Option<String>, _>("current_path").unwrap_or_default(),
            current_url: row.get::<Option<String>, _>("current_url").unwrap_or_default(),
            path_options: row.get("path_options"),
            nfo_hash: row.get("nfo_hash"),
        }
    }
}

const MAPPING_COLUMNS: &str = "\"id\", \"sync_location\", \"current_path\", \"current_url\", \"path_options\"::text as \"path_options\", \"nfo_hash\"";

/// A VOD channel with the columns the sync reads.
struct Channel {
    id: i64,
    title: Option<String>,
    title_custom: Option<String>,
    url: Option<String>,
    url_custom: Option<String>,
    group: Option<String>,
    group_id: Option<i64>,
    stream_file_setting_id: Option<i64>,
    sync_location: Option<String>,
    sync_settings: Value,
    info: Value,
    movie_data: Value,
    /// The `integer` cast of the text column.
    year: Option<i64>,
    tmdb_id: Option<String>,
    imdb_id: Option<String>,
    edition: Option<String>,
    container_extension: Option<String>,
    stream_stats: Value,
}

struct Group {
    name: Option<String>,
    name_internal: Option<String>,
    stream_file_setting_id: Option<i64>,
}

/// A decoded `array`-cast column: what PHP holds after `json_decode($json, true)`.
fn decode(text: Option<String>) -> Value {
    text.and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .map(php::decoded_as_array)
        .unwrap_or(Value::Null)
}

/// `$array[$key]`, skipping nulls the way `??` does.
fn key<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) => map.get(name).filter(|value| !value.is_null()),
        Value::Array(items) => name
            .parse::<usize>()
            .ok()
            .and_then(|index| items.get(index))
            .filter(|value| !value.is_null()),
        _ => None,
    }
}

/// `$a ?? $b ?? …`
fn coalesce<'a>(values: impl IntoIterator<Item = Option<&'a Value>>) -> Option<&'a Value> {
    values.into_iter().flatten().next()
}

fn is_scalar(value: &Value) -> bool {
    matches!(value, Value::Bool(_) | Value::Number(_) | Value::String(_))
}

/// PHP's `empty()`.
fn empty(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::Bool(bool)) => !bool,
        Some(Value::Number(number)) => number.as_f64() == Some(0.0),
        Some(Value::String(string)) => php::falsy(string),
        Some(Value::Array(items)) => items.is_empty(),
        Some(Value::Object(map)) => map.is_empty(),
    }
}

/// PHP's truthiness.
fn truthy(value: Option<&Value>) -> bool {
    !empty(value)
}

/// Loose `in_array($needle, $haystack)`.
fn in_array(needle: &str, haystack: Option<&Value>) -> bool {
    let needle = Value::String(needle.into());
    match haystack {
        Some(Value::Array(items)) => items.iter().any(|item| php::loose_eq(&needle, item)),
        Some(Value::Object(map)) => map.values().any(|item| php::loose_eq(&needle, item)),
        _ => false,
    }
}

/// A PHP array's values (an object's in key order).
fn values(value: Option<&Value>) -> Vec<Value> {
    match value {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::Object(map)) => map.values().cloned().collect(),
        _ => Vec::new(),
    }
}

/// `PlaylistService::makeFilesystemSafe()`.
pub fn make_filesystem_safe(name: &str, replace_with: Option<&str>) -> String {
    let replace = match replace_with {
        Some("underscore") => "_",
        Some("dash") => "-",
        Some("remove") => "",
        Some("period") => ".",
        _ => " ",
    };
    let mut safe = String::with_capacity(name.len());
    for character in name.chars() {
        if matches!(character, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0') {
            safe.push_str(replace);
        } else {
            safe.push(character);
        }
    }
    // `preg_replace('/\s+/', ' ', trim($safe))`: ASCII whitespace, no `u` flag
    let trimmed = php_trim(&safe, " \t\n\r\0\x0B");
    let mut collapsed = String::with_capacity(trimmed.len());
    let mut in_space = false;
    for character in trimmed.chars() {
        if matches!(character, ' ' | '\t' | '\n' | '\r' | '\x0B' | '\x0C') {
            if !in_space {
                collapsed.push(' ');
            }
            in_space = true;
        } else {
            collapsed.push(character);
            in_space = false;
        }
    }
    let result = php_trim(&collapsed, ". ");
    if php::falsy(result) {
        "Unnamed".into()
    } else {
        result.into()
    }
}

/// `trim($value, $characters)`.
fn php_trim<'a>(value: &'a str, characters: &str) -> &'a str {
    value.trim_matches(|character| characters.contains(character))
}

/// `PlaylistService::truncateFilename()`: at most 255 bytes with the extension, cut on a
/// character boundary (`mb_strcut()`), then right-trimmed.
pub fn truncate_filename(name: &str, extension: &str) -> String {
    let allowed = 255usize.saturating_sub(extension.len());
    if name.len() <= allowed {
        return name.into();
    }
    let mut end = allowed;
    while end > 0 && !name.is_char_boundary(end) {
        end -= 1;
    }
    name[..end]
        .trim_end_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
        .into()
}

/// `str_replace()` of each name filter pattern, then `trim()`.
fn apply_name_filter(name: &str, enabled: bool, patterns: &[Value], strings_only: bool) -> String {
    if !enabled || patterns.is_empty() {
        return name.into();
    }
    let mut name = name.to_string();
    for pattern in patterns {
        if strings_only && !pattern.is_string() {
            continue;
        }
        let pattern = php::to_string(pattern);
        if !pattern.is_empty() {
            name = name.replace(&pattern, "");
        }
    }
    php_trim(&name, " \t\n\r\0\x0B").into()
}

fn now(timezone: &TimeZone) -> String {
    wall_clock(Timestamp::now(), timezone)
}

fn make_dir(path: &Path, mode: u32) -> std::io::Result<()> {
    fs::DirBuilder::new().recursive(true).mode(mode).create(path)
}

fn parent(path: &str) -> PathBuf {
    Path::new(path).parent().map(Path::to_path_buf).unwrap_or_default()
}

/// The sync over a playlist's enabled VOD channels, then the global cleanup.
pub async fn sync_vod(pool: &PgPool, options: &VodOptions, timezone: &TimeZone) -> Result<VodCounts, sqlx::Error> {
    let mut counts = VodCounts::default();
    let sync = VodSync {
        pool,
        options,
        timezone,
    };

    // `getBaseChannelsQuery()`, 50 per batch, 25 per chunk, in id order
    let ids: Vec<i64> = sqlx::query_scalar(
        "select \"id\" from \"channels\" where \"is_vod\" = true and \"enabled\" = true \
         and ($1::bigint is null or \"user_id\" = $1) and \"playlist_id\" = $2 \
         and \"is_aio_failover_clone\" = false order by \"id\" asc",
    )
    .bind(options.user_id)
    .bind(options.playlist_id)
    .fetch_all(pool)
    .await?;
    counts.total = ids.len();

    for chunk in ids.chunks(25) {
        sync.chunk(chunk).await?;
    }

    // `performGlobalCleanup()`
    let locations: Vec<String> = sqlx::query_scalar(
        "select distinct \"sync_location\" from \"strm_file_mappings\" where \"syncable_type\" = $1 \
         and exists (select * from \"channels\" where \"strm_file_mappings\".\"syncable_id\" = \"channels\".\"id\" \
         and ($2::bigint is null or \"user_id\" = $2) and \"playlist_id\" = $3 and \"is_aio_failover_clone\" = false)",
    )
    .bind(CHANNEL_MORPH)
    .bind(options.user_id)
    .bind(options.playlist_id)
    .fetch_all(pool)
    .await?;
    counts.sync_locations = locations.len();
    for location in &locations {
        counts.orphans_removed += cleanup_orphaned(pool, location).await?;
        cleanup_empty_directories_in_location(location);
    }
    Ok(counts)
}

struct VodSync<'a> {
    pool: &'a PgPool,
    options: &'a VodOptions,
    timezone: &'a TimeZone,
}

impl VodSync<'_> {
    fn setting(&self, id: Option<i64>) -> Option<&Map<String, Value>> {
        id.and_then(|id| self.options.stream_file_settings.get(&id.to_string()))
    }

    /// `resolveVodSyncSettings()`: channel, then group, then global stream file setting,
    /// else the legacy settings merged with the channel's own.
    fn resolve_settings(&self, channel: &Channel, group: Option<&Group>) -> (Value, Option<&Map<String, Value>>) {
        let setting = self
            .setting(channel.stream_file_setting_id)
            .or_else(|| group.and_then(|group| self.setting(group.stream_file_setting_id)))
            .or_else(|| self.setting(self.options.global_setting_id));

        if let Some(setting) = setting {
            let mut settings = setting.clone();
            if let Some(location) = channel
                .sync_location
                .as_deref()
                .filter(|location| !php::falsy(location))
            {
                settings.insert("sync_location".into(), Value::String(location.into()));
            }
            return (Value::Object(settings), Some(setting));
        }

        let mut settings = self.options.legacy_settings.clone();
        let location = channel
            .sync_location
            .clone()
            .or_else(|| self.options.legacy_sync_location.clone());
        settings.insert(
            "sync_location".into(),
            location.map(Value::String).unwrap_or(Value::Null),
        );
        // `array_merge($global, $channel->sync_settings ?? [])`
        if let Value::Object(own) = &channel.sync_settings {
            for (name, value) in own {
                settings.insert(name.clone(), value.clone());
            }
        }
        (Value::Object(settings), None)
    }

    /// `processBatch()` for 25 channels (`syncChannels()` with the cleanup deferred).
    async fn chunk(&self, ids: &[i64]) -> Result<(), sqlx::Error> {
        // `whereIn()->get()`: no ORDER BY, as PHP reads them
        let rows = sqlx::query(
            "select \"id\", \"title\", \"title_custom\", \"url\", \"url_custom\", \"group\", \"group_id\", \
             \"stream_file_setting_id\", \"sync_location\", \"sync_settings\"::text as \"sync_settings\", \
             \"info\"::text as \"info\", \"movie_data\"::text as \"movie_data\", \"year\", \"tmdb_id\", \"imdb_id\", \
             \"edition\", \"container_extension\", \"stream_stats\"::text as \"stream_stats\" \
             from \"channels\" where \"id\" = any($1) and \"is_aio_failover_clone\" = false",
        )
        .bind(ids)
        .fetch_all(self.pool)
        .await?;
        let channels: Vec<Channel> = rows
            .iter()
            .map(|row| Channel {
                id: row.get("id"),
                title: row.get("title"),
                title_custom: row.get("title_custom"),
                url: row.get("url"),
                url_custom: row.get("url_custom"),
                group: row.get("group"),
                group_id: row.get("group_id"),
                stream_file_setting_id: row.get("stream_file_setting_id"),
                sync_location: row.get("sync_location"),
                sync_settings: decode(row.get("sync_settings")),
                info: decode(row.get("info")),
                movie_data: decode(row.get("movie_data")),
                year: row.get::<Option<String>, _>("year").map(|year| php::int(&year)),
                tmdb_id: row.get("tmdb_id"),
                imdb_id: row.get("imdb_id"),
                edition: row.get("edition"),
                container_extension: row.get("container_extension"),
                stream_stats: decode(row.get("stream_stats")),
            })
            .collect();

        let group_ids: Vec<i64> = channels.iter().filter_map(|channel| channel.group_id).collect();
        let groups: HashMap<i64, Group> = sqlx::query(
            "select \"id\", \"name\", \"name_internal\", \"stream_file_setting_id\" from \"groups\" \
             where \"id\" = any($1) and \"deleted_at\" is null",
        )
        .bind(&group_ids)
        .fetch_all(self.pool)
        .await?
        .into_iter()
        .map(|row| {
            (
                row.get("id"),
                Group {
                    name: row.get("name"),
                    name_internal: row.get("name_internal"),
                    stream_file_setting_id: row.get("stream_file_setting_id"),
                },
            )
        })
        .collect();

        let media_urls = if self.options.prefer_media_server_sources {
            self.media_server_urls(ids).await?
        } else {
            HashMap::new()
        };

        let resolved: Vec<_> = channels
            .iter()
            .map(|channel| {
                let group = channel.group_id.and_then(|id| groups.get(&id));
                self.resolve_settings(channel, group)
            })
            .collect();

        // One query for the chunk's mappings, keyed by location then channel
        let mut cache: Option<HashMap<String, HashMap<i64, Mapping>>> = None;
        if channels.len() > 1 {
            let locations: Vec<String> = resolved
                .iter()
                .filter_map(|(settings, _)| key(settings, "sync_location"))
                .map(php::to_string)
                .filter(|location| !php::falsy(location))
                .map(|location| location.trim_end_matches('/').to_string())
                .filter(|location| !php::falsy(location))
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            if !locations.is_empty() {
                let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                    "select {MAPPING_COLUMNS}, \"syncable_id\" from \"strm_file_mappings\" where \"syncable_type\" = $1 \
                     and \"syncable_id\" = any($2) and \"sync_location\" = any($3) order by \"id\""
                )))
                .bind(CHANNEL_MORPH)
                .bind(ids)
                .bind(&locations)
                .fetch_all(self.pool)
                .await?;
                let mut by_location: HashMap<String, HashMap<i64, Mapping>> = HashMap::new();
                for row in rows {
                    let mapping = Mapping::from_row(&row);
                    by_location
                        .entry(mapping.sync_location.clone())
                        .or_default()
                        .insert(row.get("syncable_id"), mapping);
                }
                cache = Some(by_location);
            }
        }

        for (channel, (settings, setting)) in channels.iter().zip(&resolved) {
            let group = channel.group_id.and_then(|id| groups.get(&id));
            let location_cache = cache.as_ref().map(|cache| {
                let location = key(settings, "sync_location").map(php::to_string).unwrap_or_default();
                cache.get(location.trim_end_matches('/'))
            });
            self.channel(
                channel,
                group,
                settings,
                *setting,
                location_cache,
                media_urls.get(&channel.id),
            )
            .await?;
        }
        Ok(())
    }

    /// `mediaSourceMatch.mediaChannel`: the matched media server channel's URL, when enabled.
    async fn media_server_urls(&self, ids: &[i64]) -> Result<HashMap<i64, Option<String>>, sqlx::Error> {
        let rows = sqlx::query(
            "select \"media_source_matches\".\"channel_id\", \"media\".\"url\", \"media\".\"enabled\" \
             from \"media_source_matches\" inner join \"channels\" as \"media\" on \"media\".\"id\" = \"media_source_matches\".\"media_channel_id\" \
             and \"media\".\"is_aio_failover_clone\" = false where \"media_source_matches\".\"channel_id\" = any($1) \
             order by \"media_source_matches\".\"id\"",
        )
        .bind(ids)
        .fetch_all(self.pool)
        .await?;
        let mut urls = HashMap::new();
        for row in rows {
            let channel_id: i64 = row.get("channel_id");
            if row.get::<Option<bool>, _>("enabled").unwrap_or(false) {
                urls.entry(channel_id)
                    .or_insert_with(|| row.get::<Option<String>, _>("url"));
            } else {
                urls.entry(channel_id).or_insert(None);
            }
        }
        Ok(urls)
    }

    /// One channel of `syncChannels()`.
    async fn channel(
        &self,
        channel: &Channel,
        group: Option<&Group>,
        settings: &Value,
        setting: Option<&Map<String, Value>>,
        mapping_cache: Option<Option<&HashMap<i64, Mapping>>>,
        media_url: Option<&Option<String>>,
    ) -> Result<(), sqlx::Error> {
        let settings_json = settings;
        if !truthy(key(settings_json, "enabled")) {
            return Ok(());
        }

        let title_raw = channel
            .title_custom
            .clone()
            .or_else(|| channel.title.clone())
            .unwrap_or_default();
        let location_raw = key(settings_json, "sync_location")
            .map(php::to_string)
            .unwrap_or_default();
        let sync_location = location_raw.trim_end_matches('/').to_string();
        let mut path = sync_location.clone();
        if !Path::new(&path).is_dir() {
            if path.is_empty() || make_dir(Path::new(&path), 0o755).is_err() {
                tracing::error!(
                    "Error sync .strm files for VOD channel \"{}\": Sync location \"{path}\" does not exist.",
                    channel.title.as_deref().unwrap_or("")
                );
                return Ok(());
            }
            let restored = restore_for_sync_location(self.pool, &sync_location).await?;
            tracing::info!(
                sync_location,
                restored,
                "STRM Sync: Created missing sync location and restored files"
            );
        }

        let path_structure = key(settings_json, "path_structure")
            .cloned()
            .unwrap_or_else(|| json!(["group"]));
        let replace_char = key(settings_json, "replace_char")
            .cloned()
            .unwrap_or_else(|| json!("space"));
        let clean_special_chars = key(settings_json, "clean_special_chars")
            .cloned()
            .unwrap_or(Value::Bool(false));
        let filename_metadata = key(settings_json, "filename_metadata")
            .cloned()
            .unwrap_or_else(|| json!([]));
        let folder_metadata = key(settings_json, "folder_metadata")
            .cloned()
            .unwrap_or_else(|| json!([]));
        let tmdb_id_format = key(settings_json, "tmdb_id_format")
            .cloned()
            .unwrap_or_else(|| json!("square"));
        let remove_consecutive = key(settings_json, "remove_consecutive_chars")
            .cloned()
            .unwrap_or(Value::Bool(false));
        let name_filter_enabled = key(settings_json, "name_filter_enabled")
            .cloned()
            .unwrap_or(Value::Bool(false));
        let name_filter_patterns = key(settings_json, "name_filter_patterns")
            .cloned()
            .unwrap_or_else(|| json!([]));

        let filter_on = truthy(Some(&name_filter_enabled));
        let patterns = values(Some(&name_filter_patterns));
        let filter = |name: &str| {
            if !filter_on || empty(Some(&name_filter_patterns)) {
                name.to_string()
            } else {
                apply_name_filter(name, true, &patterns, false)
            }
        };
        let replace = replace_char
            .as_str()
            .map(str::to_string)
            .or_else(|| Some(php::to_string(&replace_char)));
        let safe = |name: &str| {
            if truthy(Some(&clean_special_chars)) {
                make_filesystem_safe(name, replace.as_deref())
            } else {
                make_filesystem_safe(name, None)
            }
        };
        let bracket = if php::to_string(&tmdb_id_format) == "curly" {
            ("{", "}")
        } else {
            ("[", "]")
        };
        let group_name = || {
            channel
                .group
                .clone()
                .or_else(|| group.and_then(|group| group.name.clone()))
                .or_else(|| group.and_then(|group| group.name_internal.clone()))
                .unwrap_or_else(|| "Uncategorized".into())
        };

        if in_array("group", Some(&path_structure)) {
            let group_path = format!("{path}/{}", safe(&filter(&group_name())));
            if !Path::new(&group_path).is_dir() {
                make_dir(Path::new(&group_path), 0o777).map_err(sqlx::Error::Io)?;
            }
            path = group_path;
        }

        let title = filter(&title_raw);
        let mut file_name = title.clone();

        if in_array("title", Some(&path_structure)) {
            let mut title_folder = title.clone();
            if in_array("year", Some(&folder_metadata))
                && let Some(year) = channel.year.filter(|year| *year != 0)
                && !title_folder.contains(&format!("({year})"))
            {
                title_folder.push_str(&format!(" ({year})"));
            }
            if in_array("tmdb_id", Some(&folder_metadata)) {
                let tmdb_id = channel_tmdb_id(channel).filter(|id| *id != 0);
                let imdb_id = channel_imdb_id(channel).filter(|id| !empty(Some(id)));
                if let Some(tmdb_id) = tmdb_id {
                    title_folder.push_str(&format!(" {}tmdb-{tmdb_id}{}", bracket.0, bracket.1));
                } else if let Some(imdb_id) = imdb_id {
                    title_folder.push_str(&format!(" {}imdb-{}{}", bracket.0, php::to_string(&imdb_id), bracket.1));
                }
            }
            let title_path = format!("{path}/{}", safe(&title_folder));
            if !Path::new(&title_path).is_dir() {
                make_dir(Path::new(&title_path), 0o777).map_err(sqlx::Error::Io)?;
            }
            path = title_path;
        }

        if in_array("year", Some(&filename_metadata))
            && let Some(year) = channel.year.filter(|year| *year != 0)
            && !file_name.contains(&format!("({year})"))
        {
            file_name.push_str(&format!(" ({year})"));
        }

        if let Some(setting) = setting
            && truthy(setting.get("trash_guide_naming_enabled"))
        {
            let extras = movie_extras(channel, setting);
            if !extras.is_empty() {
                file_name.push(' ');
                file_name.push_str(&extras);
            }
        }

        if in_array("tmdb_id", Some(&filename_metadata)) {
            let tmdb_id = coalesce([
                key(&channel.info, "tmdb_id"),
                key(&channel.info, "tmdb"),
                key(&channel.movie_data, "tmdb_id"),
                key(&channel.movie_data, "tmdb"),
            ])
            .filter(|value| is_scalar(value));
            let imdb_id = coalesce([
                key(&channel.info, "imdb_id"),
                key(&channel.info, "imdb"),
                key(&channel.movie_data, "imdb_id"),
                key(&channel.movie_data, "imdb"),
            ])
            .filter(|value| is_scalar(value));
            if !empty(tmdb_id) {
                file_name.push_str(&format!(
                    " {}tmdb-{}{}",
                    bracket.0,
                    php::to_string(tmdb_id.unwrap()),
                    bracket.1
                ));
            } else if !empty(imdb_id) {
                file_name.push_str(&format!(
                    " {}imdb-{}{}",
                    bracket.0,
                    php::to_string(imdb_id.unwrap()),
                    bracket.1
                ));
            }
        }

        if in_array("group", Some(&filename_metadata)) {
            file_name.push_str(&format!(" - {}", filter(&group_name())));
        }

        file_name = safe(&file_name);

        let replace_name = php::to_string(&replace_char);
        if truthy(Some(&remove_consecutive)) && replace_name != "remove" {
            let character = match replace_name.as_str() {
                "space" => ' ',
                "dash" => '-',
                "underscore" => '_',
                _ => '.',
            };
            file_name = collapse_repeats(&file_name, character);
        }

        let file_name = format!("{}.strm", truncate_filename(&file_name, ".strm"));
        let file_path = format!("{path}/{file_name}");

        let url_type = key(settings_json, "url_type")
            .map(php::to_string)
            .unwrap_or_else(|| "proxy".into());
        let url = if url_type == "original" {
            let mut url = channel.url_custom.clone().or_else(|| channel.url.clone());
            if let Some(Some(media_url)) = media_url {
                url = Some(media_url.clone());
            }
            match url {
                Some(url) => url,
                None => {
                    // PHP's syncFileWithCache() takes a string and fails the batch here
                    tracing::warn!(channel_id = channel.id, "STRM Sync: VOD channel has no URL, skipping");
                    return Ok(());
                }
            }
        } else {
            let extension = channel.container_extension.clone().unwrap_or_else(|| "mkv".into());
            format!("{}{}.{extension}", self.options.proxy_url_prefix, channel.id)
                .trim_end_matches('.')
                .to_string()
        };

        let path_options = json!({
            "path_structure": path_structure,
            "filename_metadata": filename_metadata,
            "tmdb_id_format": tmdb_id_format,
            "clean_special_chars": clean_special_chars,
            "replace_char": replace_char,
            "remove_consecutive_chars": remove_consecutive,
            "name_filter_enabled": name_filter_enabled,
            "name_filter_patterns": name_filter_patterns,
        });

        let existing = match mapping_cache {
            Some(Some(cache)) => cache.get(&channel.id).cloned(),
            Some(None) | None => find_mapping(self.pool, channel.id, &sync_location).await?,
        };
        let mut mapping = sync_file(
            self.pool,
            existing,
            channel.id,
            &sync_location,
            &file_path,
            &url,
            &path_options,
            self.timezone,
        )
        .await?;

        if truthy(key(settings_json, "generate_nfo")) {
            let nfo = movie_nfo(channel, &patterns, filter_on);
            if let Some(nfo) = nfo {
                let nfo_path = replace_strm_extension(&file_path);
                write_nfo(self.pool, &nfo_path, &nfo, &mut mapping, self.timezone).await?;
            }
        }
        Ok(())
    }
}

/// PHP's `(int)` cast.
fn int_cast(value: &Value) -> i64 {
    match value {
        Value::Null => 0,
        Value::Bool(bool) => i64::from(*bool),
        Value::Number(number) => number.as_i64().unwrap_or_else(|| number.as_f64().unwrap_or(0.0) as i64),
        Value::String(string) => php::int(string),
        Value::Array(items) => i64::from(!items.is_empty()),
        Value::Object(map) => i64::from(!map.is_empty()),
    }
}

/// `Channel::getTmdbId()`
fn channel_tmdb_id(channel: &Channel) -> Option<i64> {
    let column = channel.tmdb_id.clone().map(Value::String);
    coalesce([
        column.as_ref(),
        key(&channel.info, "tmdb_id"),
        key(&channel.info, "tmdb"),
        key(&channel.movie_data, "tmdb_id"),
        key(&channel.movie_data, "tmdb"),
    ])
    .map(int_cast)
}

/// `Channel::getImdbId()`, kept only when scalar.
fn channel_imdb_id(channel: &Channel) -> Option<Value> {
    let column = channel.imdb_id.clone().map(Value::String);
    coalesce([
        column.as_ref(),
        key(&channel.info, "imdb_id"),
        key(&channel.info, "imdb"),
        key(&channel.movie_data, "imdb_id"),
        key(&channel.movie_data, "imdb"),
    ])
    .filter(|value| is_scalar(value))
    .cloned()
}

/// `preg_replace('/C{2,}/', 'C', $name)`
fn collapse_repeats(name: &str, character: char) -> String {
    let mut collapsed = String::with_capacity(name.len());
    let mut previous = None;
    for current in name.chars() {
        if current == character && previous == Some(character) {
            continue;
        }
        collapsed.push(current);
        previous = Some(current);
    }
    collapsed
}

/// `preg_replace('/\.strm$/i', '.nfo', $path)`
fn replace_strm_extension(path: &str) -> String {
    if path.len() >= 5 && path[path.len() - 5..].eq_ignore_ascii_case(".strm") {
        format!("{}.nfo", &path[..path.len() - 5])
    } else {
        path.into()
    }
}

/// `StrmFileMapping::strmPathToNfoPath()`
fn strm_path_to_nfo_path(path: &str) -> String {
    if path.ends_with('/') || Path::new(path).is_dir() {
        return format!("{}/tvshow.nfo", path.trim_end_matches('/'));
    }
    if path.len() >= 4 && path[path.len() - 4..].eq_ignore_ascii_case(".nfo") {
        return path.into();
    }
    let replaced = replace_strm_extension(path);
    if replaced != path {
        replaced
    } else {
        format!("{path}.nfo")
    }
}

async fn find_mapping(pool: &PgPool, channel_id: i64, sync_location: &str) -> Result<Option<Mapping>, sqlx::Error> {
    Ok(sqlx::query(sqlx::AssertSqlSafe(format!(
        "select {MAPPING_COLUMNS} from \"strm_file_mappings\" where \"syncable_type\" = $1 and \"syncable_id\" = $2 \
         and \"sync_location\" = $3 limit 1"
    )))
    .bind(CHANNEL_MORPH)
    .bind(channel_id)
    .bind(sync_location)
    .fetch_optional(pool)
    .await?
    .as_ref()
    .map(Mapping::from_row))
}

fn write_file(path: &str, contents: &str) -> bool {
    fs::write(path, contents).is_ok()
}

fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

/// `StrmFileMapping::syncFileWithCache()`: create, rename, rewrite or recreate the file.
#[allow(clippy::too_many_arguments)]
async fn sync_file(
    pool: &PgPool,
    existing: Option<Mapping>,
    channel_id: i64,
    sync_location: &str,
    expected_path: &str,
    url: &str,
    path_options: &Value,
    timezone: &TimeZone,
) -> Result<Mapping, sqlx::Error> {
    let options_json = php::json_encode_ascii(path_options);
    let Some(mut mapping) = existing else {
        // createNewFile()
        let directory = parent(expected_path);
        if !directory.is_dir() && make_dir(&directory, 0o755).is_err() {
            return Err(sqlx::Error::Protocol(format!(
                "STRM Sync: Failed to create directory: {}",
                directory.display()
            )));
        }
        if !write_file(expected_path, url) {
            return Err(sqlx::Error::Protocol(format!(
                "STRM Sync: Failed to write file: {expected_path}"
            )));
        }
        let now = now(timezone);
        let id: i64 = sqlx::query_scalar(
            "insert into \"strm_file_mappings\" (\"syncable_type\", \"syncable_id\", \"sync_location\", \"current_path\", \
             \"current_url\", \"path_options\", \"updated_at\", \"created_at\") values ($1, $2, $3, $4, $5, $6::json, $7::timestamp, $7::timestamp) \
             returning \"id\"",
        )
        .bind(CHANNEL_MORPH)
        .bind(channel_id)
        .bind(sync_location)
        .bind(expected_path)
        .bind(url)
        .bind(&options_json)
        .bind(&now)
        .fetch_one(pool)
        .await?;
        return Ok(Mapping {
            id,
            sync_location: sync_location.into(),
            current_path: expected_path.into(),
            current_url: url.into(),
            path_options: Some(options_json),
            nfo_hash: None,
        });
    };

    if mapping.current_path != expected_path {
        rename_file(&mapping, expected_path, url);
        update_mapping(pool, &mapping, Some(expected_path), url, &options_json, timezone).await?;
        mapping.current_path = expected_path.into();
        mapping.current_url = url.into();
        mapping.path_options = Some(options_json);
        return Ok(mapping);
    }

    if mapping.current_url != url {
        // updateFileUrl()
        let path = mapping.current_path.clone();
        if exists(&path) {
            if !write_file(&path, url) {
                tracing::warn!(path, "STRM Sync: Failed to update URL");
            }
        } else {
            let directory = parent(&path);
            if !directory.is_dir() && make_dir(&directory, 0o755).is_err() {
                tracing::warn!(directory = %directory.display(), "STRM Sync: Failed to create directory for URL update");
                return Ok(mapping);
            }
            if !write_file(&path, url) {
                tracing::warn!(path, "STRM Sync: Failed to recreate file with new URL");
                return Ok(mapping);
            }
        }
        update_mapping(pool, &mapping, None, url, &options_json, timezone).await?;
        mapping.current_url = url.into();
        mapping.path_options = Some(options_json);
        return Ok(mapping);
    }

    if !exists(&mapping.current_path) {
        tracing::info!(
            path = mapping.current_path,
            "STRM Sync: File missing from disk, recreating"
        );
        let directory = parent(&mapping.current_path);
        if !directory.is_dir() {
            let _ = make_dir(&directory, 0o755);
        }
        write_file(&mapping.current_path, url);
    }

    // `$mapping->path_options != $pathOptions`
    let stored = mapping
        .path_options
        .as_deref()
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .map(php::decoded_as_array)
        .unwrap_or(Value::Null);
    if !php::loose_eq(&stored, path_options) {
        sqlx::query(
            "update \"strm_file_mappings\" set \"path_options\" = $1::json, \"updated_at\" = $2::timestamp where \"id\" = $3",
        )
        .bind(&options_json)
        .bind(now(timezone))
        .bind(mapping.id)
        .execute(pool)
        .await?;
        mapping.path_options = Some(options_json);
    }
    Ok(mapping)
}

async fn update_mapping(
    pool: &PgPool,
    mapping: &Mapping,
    path: Option<&str>,
    url: &str,
    options_json: &str,
    timezone: &TimeZone,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "update \"strm_file_mappings\" set \"current_path\" = coalesce($1, \"current_path\"), \"current_url\" = $2, \
         \"path_options\" = $3::json, \"updated_at\" = $4::timestamp where \"id\" = $5",
    )
    .bind(path)
    .bind(url)
    .bind(options_json)
    .bind(now(timezone))
    .bind(mapping.id)
    .execute(pool)
    .await?;
    Ok(())
}

/// `renameFile()`'s file moves: the whole directory when only it changed, else the file
/// (and its NFO), writing the URL when it changed or the move failed.
fn rename_file(mapping: &Mapping, new_path: &str, url: &str) {
    let old_path = mapping.current_path.as_str();
    let old_directory = parent(old_path);
    let new_directory = parent(new_path);
    let same_name = Path::new(old_path).file_name() == Path::new(new_path).file_name();

    if same_name
        && old_directory != new_directory
        && try_rename_directory(&old_directory, &new_directory, &mapping.sync_location)
    {
        if mapping.current_url != url && !write_file(new_path, url) {
            tracing::warn!(
                path = new_path,
                "STRM Sync: Failed to update URL after directory rename"
            );
        }
        return;
    }

    if !new_directory.is_dir() && make_dir(&new_directory, 0o755).is_err() {
        tracing::error!(directory = %new_directory.display(), "STRM Sync: Failed to create directory");
        return;
    }
    let renamed = exists(old_path) && try_rename_or_copy(old_path, new_path);
    let old_nfo = strm_path_to_nfo_path(old_path);
    if old_nfo != old_path && exists(&old_nfo) {
        try_rename_or_copy(&old_nfo, &strm_path_to_nfo_path(new_path));
    }
    if !renamed {
        write_file(new_path, url);
    } else if mapping.current_url != url && !write_file(new_path, url) {
        tracing::warn!(path = new_path, "STRM Sync: Failed to update URL in renamed file");
    }
    cleanup_empty_directories(&old_directory, &mapping.sync_location);
}

fn try_rename_directory(old_directory: &Path, new_directory: &Path, sync_location: &str) -> bool {
    let Ok(real_location) = fs::canonicalize(sync_location.trim_end_matches('/')) else {
        return false;
    };
    let Ok(real_old) = fs::canonicalize(old_directory) else {
        return false;
    };
    if !format!("{}/", real_old.display()).starts_with(&format!("{}/", real_location.display())) {
        return false;
    }
    if let Some(new_parent) = new_directory.parent()
        && !new_parent.is_dir()
        && make_dir(new_parent, 0o755).is_err()
    {
        return false;
    }
    if new_directory.is_dir() {
        return false;
    }
    fs::rename(old_directory, new_directory).is_ok()
}

fn try_rename_or_copy(old_path: &str, new_path: &str) -> bool {
    if fs::rename(old_path, new_path).is_ok() {
        return true;
    }
    if fs::copy(old_path, new_path).is_ok() {
        let _ = fs::remove_file(old_path);
        return true;
    }
    false
}

fn is_directory_empty(directory: &Path) -> bool {
    directory.is_dir() && fs::read_dir(directory).is_ok_and(|mut entries| entries.next().is_none())
}

/// `cleanupEmptyDirectories()`: remove empty directories upward, stopping at the location.
fn cleanup_empty_directories(directory: &Path, sync_location: &str) {
    let Ok(real_location) = fs::canonicalize(sync_location.trim_end_matches('/')) else {
        return;
    };
    let Ok(mut current) = fs::canonicalize(directory) else {
        return;
    };
    if !format!("{}/", current.display()).starts_with(&format!("{}/", real_location.display())) {
        return;
    }
    while current != real_location && current.as_os_str().len() > real_location.as_os_str().len() {
        if is_directory_empty(&current) && fs::remove_dir(&current).is_ok() {
            match current.parent() {
                Some(parent) => current = parent.to_path_buf(),
                None => break,
            }
        } else {
            break;
        }
    }
}

/// `restoreForSyncLocation()`: rewrite every tracked file of a recreated location.
async fn restore_for_sync_location(pool: &PgPool, sync_location: &str) -> Result<usize, sqlx::Error> {
    let root = sync_location.trim_end_matches('/');
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "select {MAPPING_COLUMNS} from \"strm_file_mappings\" where \"sync_location\" = $1"
    )))
    .bind(root)
    .fetch_all(pool)
    .await?;
    let mut restored = 0;
    for row in rows {
        let mapping = Mapping::from_row(&row);
        let path = &mapping.current_path;
        if !(path.starts_with(&format!("{root}/")) || path == root) {
            continue;
        }
        let directory = parent(path);
        if !directory.is_dir() && make_dir(&directory, 0o755).is_err() {
            continue;
        }
        let up_to_date = fs::read_to_string(path).is_ok_and(|existing| existing == mapping.current_url);
        if !up_to_date {
            if !write_file(path, &mapping.current_url) {
                continue;
            }
            restored += 1;
        }
    }
    Ok(restored)
}

/// `cleanupOrphaned(Channel::class, $location)`: mappings whose channel is gone or disabled,
/// with their files and NFOs.
async fn cleanup_orphaned(pool: &PgPool, sync_location: &str) -> Result<usize, sqlx::Error> {
    let location = sync_location.trim_end_matches('/');
    let rows = sqlx::query(
        "select \"strm_file_mappings\".\"id\", \"strm_file_mappings\".\"current_path\" from \"strm_file_mappings\" \
         left join \"channels\" on \"strm_file_mappings\".\"syncable_id\" = \"channels\".\"id\" \
         where \"strm_file_mappings\".\"syncable_type\" = $1 and \"strm_file_mappings\".\"sync_location\" = $2 \
         and (\"channels\".\"id\" is null or \"channels\".\"enabled\" = false) order by \"strm_file_mappings\".\"id\" asc",
    )
    .bind(CHANNEL_MORPH)
    .bind(location)
    .fetch_all(pool)
    .await?;

    for chunk in rows.chunks(500) {
        let mut ids = Vec::with_capacity(chunk.len());
        for row in chunk {
            ids.push(row.get::<i64, _>("id"));
            if let Some(path) = row
                .get::<Option<String>, _>("current_path")
                .filter(|path| !path.is_empty())
            {
                let _ = fs::remove_file(&path);
                let nfo = strm_path_to_nfo_path(&path);
                if nfo != path && exists(&nfo) {
                    let _ = fs::remove_file(&nfo);
                }
            }
        }
        if let Err(error) = sqlx::query("delete from \"strm_file_mappings\" where \"id\" = any($1)")
            .bind(&ids)
            .execute(pool)
            .await
        {
            tracing::warn!(%error, "STRM Sync: Bulk delete of orphaned mappings failed");
        }
    }
    Ok(rows.len())
}

/// `cleanupEmptyDirectoriesInLocation()`: every directory below the location, deepest first,
/// dropping a lone `tvshow.nfo` and removing it when empty.
pub fn cleanup_empty_directories_in_location(sync_location: &str) {
    let Ok(root) = fs::canonicalize(sync_location.trim_end_matches('/')) else {
        return;
    };
    if root.is_dir() {
        cleanup_children(&root);
    }
}

fn cleanup_children(directory: &Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        // RecursiveDirectoryIterator doesn't descend into symlinked directories
        if !kind.is_dir() {
            continue;
        }
        let path = entry.path();
        cleanup_children(&path);
        let tvshow = path.join("tvshow.nfo");
        if tvshow.exists() && only_nfo_files(&path) {
            let _ = fs::remove_file(&tvshow);
        }
        if is_directory_empty(&path) {
            let _ = fs::remove_dir(&path);
        }
    }
}

fn only_nfo_files(directory: &Path) -> bool {
    fs::read_dir(directory).is_ok_and(|entries| {
        entries
            .flatten()
            .all(|entry| entry.file_name().to_string_lossy().to_lowercase().ends_with(".nfo"))
    })
}

/// `NfoService::writeFileWithHash()`: skip the write when the mapping's hash matches.
async fn write_nfo(
    pool: &PgPool,
    path: &str,
    content: &str,
    mapping: &mut Mapping,
    timezone: &TimeZone,
) -> Result<(), sqlx::Error> {
    let directory = parent(path);
    if !directory.is_dir() && make_dir(&directory, 0o755).is_err() {
        tracing::error!("NfoService: Failed to create directory: {}", directory.display());
        return Ok(());
    }
    let hash: String = Sha256::digest(content.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if mapping.nfo_hash.as_deref() == Some(hash.as_str()) && exists(path) {
        return Ok(());
    }
    if !write_file(path, content) {
        tracing::error!("NfoService: Failed to write file: {path}");
        return Ok(());
    }
    sqlx::query(
        "update \"strm_file_mappings\" set \"nfo_hash\" = $1, \"updated_at\" = $2::timestamp where \"id\" = $3",
    )
    .bind(&hash)
    .bind(now(timezone))
    .bind(mapping.id)
    .execute(pool)
    .await?;
    mapping.nfo_hash = Some(hash);
    Ok(())
}

/// `htmlspecialchars($value, ENT_XML1)`: quotes stay as they are.
fn xml_escape(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// `xmlElement()`: nothing for null, `''` or arrays.
fn xml_element(name: &str, value: &Value, attributes: &[(&str, &str)], indent: usize) -> String {
    match value {
        Value::Null | Value::Array(_) | Value::Object(_) => return String::new(),
        Value::String(string) if string.is_empty() => return String::new(),
        _ => {}
    }
    let attributes: String = attributes
        .iter()
        .map(|(name, value)| format!(" {name}=\"{}\"", xml_escape(value)))
        .collect();
    format!(
        "{}<{name}{attributes}>{}</{name}>\n",
        "    ".repeat(indent),
        xml_escape(&php::to_string(value))
    )
}

/// `getScalarValue()`: an array's first value.
fn scalar_value(value: Option<&Value>) -> Option<Value> {
    match value {
        Some(Value::Array(items)) => items.first().cloned(),
        Some(Value::Object(map)) => map.values().next().cloned(),
        Some(value) => Some(value.clone()),
        None => None,
    }
}

/// A PHP `foreach` over a comma-separated string (trimmed) or an array.
fn list_items(value: &Value) -> Option<Vec<Value>> {
    match value {
        Value::String(string) => Some(
            string
                .split(',')
                .map(|item| Value::String(php_trim(item, " \t\n\r\0\x0B").into()))
                .collect(),
        ),
        Value::Array(_) | Value::Object(_) => Some(values(Some(value))),
        _ => None,
    }
}

/// An item's `name` when it is an array, else itself.
fn item_name(item: &Value) -> Value {
    match item {
        Value::Array(_) | Value::Object(_) => key(item, "name")
            .cloned()
            .unwrap_or_else(|| Value::String(String::new())),
        item => item.clone(),
    }
}

/// `NfoService::generateMovieNfo()`, or none where PHP's catch would skip it.
fn movie_nfo(channel: &Channel, patterns: &[Value], filter_enabled: bool) -> Option<String> {
    let info = &channel.info;
    let movie = &channel.movie_data;
    let tmdb_id = scalar_value(coalesce([
        key(info, "tmdb_id"),
        key(info, "tmdb"),
        key(movie, "tmdb_id"),
        key(movie, "tmdb"),
    ]));
    let imdb_id = scalar_value(coalesce([
        key(info, "imdb_id"),
        key(info, "imdb"),
        key(movie, "imdb_id"),
        key(movie, "imdb"),
    ]));

    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<movie>\n");
    let raw_title = channel.title_custom.clone().or_else(|| channel.title.clone())?;
    let title = Value::String(apply_name_filter(&raw_title, filter_enabled, patterns, true));
    for tag in ["title", "originaltitle", "sorttitle"] {
        xml += &xml_element(tag, &title, &[], 1);
    }

    if let Some(plot) =
        coalesce([key(info, "plot"), key(movie, "plot"), key(movie, "description")]).filter(|plot| !empty(Some(plot)))
    {
        xml += &xml_element("plot", plot, &[], 1);
        let outline: String = php::to_string(plot).chars().take(300).collect();
        xml += &xml_element("outline", &Value::String(outline), &[], 1);
    }

    let year = match channel.year {
        Some(year) => Some(Value::from(year)),
        None => coalesce([key(info, "year"), key(movie, "releasedate")]).cloned(),
    };
    if let Some(year) = year.filter(|year| !empty(Some(year))) {
        let text = php::to_string(&year);
        let year = if text.len() > 4 {
            Value::String(text[..4].into())
        } else {
            year
        };
        xml += &xml_element("year", &year, &[], 1);
    }

    if let Some(rating) = coalesce([
        key(info, "vote_average"),
        key(info, "rating"),
        key(movie, "rating"),
        key(movie, "rating_5based"),
    ])
    .filter(|rating| !empty(Some(rating)))
    {
        let numeric = match rating {
            Value::Number(number) => number.as_f64(),
            Value::String(string) => php::numeric(string),
            _ => None,
        };
        let rating = match numeric {
            Some(number) if number <= 5.0 && key(movie, "rating_5based").is_some() => php_number(number * 2.0, rating),
            _ => rating.clone(),
        };
        xml += &xml_element("rating", &rating, &[], 1);
    }

    if let Some(runtime) =
        coalesce([key(info, "runtime"), key(movie, "duration_secs")]).filter(|runtime| !empty(Some(runtime)))
    {
        let numeric = match runtime {
            Value::Number(number) => number.as_f64(),
            Value::String(string) => php::numeric(string),
            Value::Bool(bool) => Some(f64::from(u8::from(*bool))),
            _ => None,
        };
        let runtime = match numeric {
            Some(seconds) if seconds > 300.0 => Value::String(php::float_to_string((seconds / 60.0).round())),
            Some(_) => runtime.clone(),
            // A non-numeric string compares as a string, and dividing it throws
            None if php::to_string(runtime).as_str() > "300" => return None,
            None => runtime.clone(),
        };
        xml += &xml_element("runtime", &runtime, &[], 1);
    }

    // getContentRating()
    let rating = key(info, "mpaa_rating")
        .filter(|value| truthy(Some(value)))
        .or_else(|| key(info, "tmdb_certification"))
        .filter(|value| php::filled(value));
    if let Some(rating) = rating {
        let rating = Value::String(php::to_string(rating));
        if truthy(Some(&rating)) {
            xml += &xml_element("mpaa", &rating, &[], 1);
        }
    }

    if let Some(studios @ (Value::Array(_) | Value::Object(_))) = key(info, "studios") {
        for studio in values(Some(studios)) {
            let name = item_name(&studio);
            if !empty(Some(&name)) {
                xml += &xml_element("studio", &name, &[], 1);
            }
        }
    }

    if let Some(genres) = coalesce([key(info, "genres"), key(movie, "genre")]).filter(|genres| !empty(Some(genres)))
        && let Some(genres) = list_items(genres)
    {
        for genre in genres {
            let name = item_name(&genre);
            if !empty(Some(&name)) {
                xml += &xml_element("genre", &name, &[], 1);
            }
        }
    }

    if let Some(director) = coalesce([key(info, "director"), key(movie, "director")])
        .filter(|value| !empty(Some(value)) && is_scalar(value))
    {
        xml += &xml_element("director", director, &[], 1);
    }

    if let Some(cast) = coalesce([key(info, "cast"), key(movie, "cast")]).filter(|cast| !empty(Some(cast))) {
        let Some(actors) = list_items(cast) else {
            // foreach over a scalar warns, and the catch skips the NFO
            return None;
        };
        for actor in actors {
            let is_array = matches!(actor, Value::Array(_) | Value::Object(_));
            let name = item_name(&actor);
            if empty(Some(&name)) {
                continue;
            }
            xml += "    <actor>\n";
            xml += &xml_element("name", &name, &[], 2);
            if is_array {
                if let Some(character) = key(&actor, "character").filter(|value| !empty(Some(value))) {
                    xml += &xml_element("role", character, &[], 2);
                }
                if let Some(profile) = key(&actor, "profile_path").filter(|value| !empty(Some(value))) {
                    let thumb = Value::String(format!("https://image.tmdb.org/t/p/w185{}", php::to_string(profile)));
                    xml += &xml_element("thumb", &thumb, &[], 2);
                }
            }
            xml += "    </actor>\n";
        }
    }

    let image = |xml: &mut String, tag: &str, value: Option<&Value>, attributes: &[(&str, &str)]| {
        if let Some(Value::String(url)) = scalar_value(value).filter(|url| !empty(Some(url))) {
            let resolved = if url.starts_with("http") {
                url
            } else {
                format!("https://image.tmdb.org/t/p/original{url}")
            };
            *xml += &xml_element(tag, &Value::String(resolved), attributes, 1);
        }
    };
    image(
        &mut xml,
        "thumb",
        coalesce([
            key(info, "poster_path"),
            key(movie, "cover_big"),
            key(movie, "movie_image"),
        ]),
        &[("aspect", "poster")],
    );
    image(
        &mut xml,
        "fanart",
        coalesce([key(info, "backdrop_path"), key(movie, "backdrop_path")]),
        &[],
    );
    image(
        &mut xml,
        "thumb",
        coalesce([key(info, "clearlogo"), key(movie, "clearlogo")]),
        &[("aspect", "clearlogo")],
    );

    if let Some(country) =
        coalesce([key(info, "production_countries"), key(movie, "country")]).filter(|value| !empty(Some(value)))
    {
        match country {
            Value::Array(_) | Value::Object(_) => {
                for entry in values(Some(country)) {
                    let name = match &entry {
                        Value::Array(_) | Value::Object(_) => {
                            coalesce([key(&entry, "name"), key(&entry, "iso_3166_1")])
                                .cloned()
                                .unwrap_or_else(|| Value::String(String::new()))
                        }
                        other => other.clone(),
                    };
                    if !empty(Some(&name)) {
                        xml += &xml_element("country", &name, &[], 1);
                    }
                }
            }
            country => xml += &xml_element("country", country, &[], 1),
        }
    }

    if let Some(tmdb_id) = tmdb_id.filter(|id| !empty(Some(id))) {
        xml += &xml_element("uniqueid", &tmdb_id, &[("type", "tmdb"), ("default", "true")], 1);
        xml += &xml_element("tmdbid", &tmdb_id, &[], 1);
    }
    if let Some(imdb_id) = imdb_id.filter(|id| !empty(Some(id))) {
        xml += &xml_element("uniqueid", &imdb_id, &[("type", "imdb")], 1);
        xml += &xml_element("imdbid", &imdb_id, &[], 1);
    }
    xml += "</movie>\n";
    Some(xml)
}

/// The result of PHP arithmetic: an int when both operands were ints and it fits.
fn php_number(result: f64, operand: &Value) -> Value {
    let int_operand = match operand {
        Value::Number(number) => number.is_i64(),
        Value::String(string) => string.trim().parse::<i64>().is_ok(),
        _ => false,
    };
    if int_operand && result.fract() == 0.0 && result.abs() < 9.2e18 {
        Value::from(result as i64)
    } else {
        Value::String(php::float_to_string(result))
    }
}

/// `trim((string) $value)` for scalars, else `''` (`VodFileNameService::stringValue()`).
fn string_value(value: Option<&Value>) -> String {
    match value {
        Some(value) if is_scalar(value) => php_trim(&php::to_string(value), " \t\n\r\0\x0B").into(),
        _ => String::new(),
    }
}

/// `VodFileNameService::generateMovieExtras()`: edition, then `[quality video audio hdr]`.
/// The channel and setting have no manual quality/codec columns, so those come from the
/// probed stream stats only.
fn movie_extras(channel: &Channel, setting: &Map<String, Value>) -> String {
    let default_components = json!(["quality", "video", "audio", "hdr"]);
    let components = setting
        .get("trash_movie_components")
        .filter(|value| !value.is_null())
        .unwrap_or(&default_components);
    let use_plex_marker = setting
        .get("group_versions")
        .filter(|value| !value.is_null())
        .is_none_or(|value| truthy(Some(value)));
    let stats = normalize_stats(&channel.stream_stats);
    let has_stats = !empty(Some(&stats));

    let edition = {
        let explicit = string_value(channel.edition.clone().map(Value::String).as_ref());
        if !explicit.is_empty() {
            explicit
        } else {
            let from = |source: &Value| {
                ["edition", "movie_edition", "release_name"]
                    .iter()
                    .map(|name| string_value(key(source, name)))
                    .find(|value| !value.is_empty())
                    .unwrap_or_default()
            };
            let info = from(&channel.info);
            if info.is_empty() {
                from(&channel.movie_data)
            } else {
                info
            }
        }
    };
    let detected = |name: &str| -> String {
        if !has_stats {
            return String::new();
        }
        match name {
            "quality" => detect_quality(&stats),
            "video" => detect_video_codec(&stats),
            "audio" => detect_audio(&stats),
            _ => detect_hdr(&stats),
        }
    };
    // in_array() with strict comparison
    let wants = |name: &str| match components {
        Value::Array(items) => items.iter().any(|item| item.as_str() == Some(name)),
        Value::Object(map) => map.values().any(|item| item.as_str() == Some(name)),
        _ => false,
    };

    let mut out = String::new();
    if wants("edition") && !edition.is_empty() {
        out += &if use_plex_marker {
            format!(" {{edition-{edition}}}")
        } else {
            format!(" {edition}")
        };
    }
    let bracket: Vec<String> = ["quality", "video", "audio", "hdr"]
        .iter()
        .filter(|name| wants(name))
        .map(|name| detected(name))
        .filter(|value| !value.is_empty())
        .collect();
    if !bracket.is_empty() {
        out += &format!(" [{}]", bracket.join(" "));
    }
    // trim(preg_replace('/\s+/', ' ', $out))
    out.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
}

/// `StreamStatsService::normalize()`: the first video and audio stream's fields.
fn normalize_stats(stats: &Value) -> Value {
    let Value::Array(entries) = stats else {
        if let Value::Object(map) = stats
            && [
                "resolution",
                "video_codec",
                "audio_codec",
                "hdr",
                "video_profile",
                "color_transfer",
            ]
            .iter()
            .any(|name| map.get(*name).is_some_and(|value| !value.is_null()))
        {
            return stats.clone();
        }
        return normalized(None, None);
    };
    let mut video = None;
    let mut audio = None;
    for entry in entries {
        if !matches!(entry, Value::Object(_) | Value::Array(_)) {
            continue;
        }
        let stream = key(entry, "stream").unwrap_or(entry);
        if !matches!(stream, Value::Object(_)) {
            continue;
        }
        match key(stream, "codec_type").and_then(Value::as_str) {
            Some("video") if video.is_none() => video = Some(stream),
            Some("audio") if audio.is_none() => audio = Some(stream),
            _ => {}
        }
    }
    normalized(video, audio)
}

fn normalized(video: Option<&Value>, audio: Option<&Value>) -> Value {
    let field = |stream: Option<&Value>, name: &str| {
        stream
            .and_then(|stream| key(stream, name))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let width = field(video, "width");
    let height = field(video, "height");
    let resolution = if truthy(Some(&width)) && truthy(Some(&height)) {
        Value::String(format!("{}x{}", php::to_string(&width), php::to_string(&height)))
    } else {
        Value::Null
    };
    json!({
        "resolution": resolution,
        "width": width,
        "height": height,
        "video_codec": field(video, "codec_name"),
        "video_profile": field(video, "profile"),
        "hdr": field(video, "hdr"),
        "color_transfer": field(video, "color_transfer"),
        "color_space": field(video, "color_space"),
        "color_primaries": field(video, "color_primaries"),
        "color_range": field(video, "color_range"),
        "pix_fmt": field(video, "pix_fmt"),
        "codec_tag_string": field(video, "codec_tag_string"),
        "side_data_list": field(video, "side_data_list"),
        "audio_codec": field(audio, "codec_name"),
        "audio_profile": field(audio, "profile"),
        "audio_channels": coalesce([audio.and_then(|audio| key(audio, "channels")), audio.and_then(|audio| key(audio, "channel_layout"))]).cloned().unwrap_or(Value::Null),
    })
}

/// `(int)` of a numeric value, else none (`intValue()`).
fn int_value(value: Option<&Value>) -> Option<i64> {
    match value {
        Some(Value::Number(number)) => Some(number.as_i64().unwrap_or_else(|| number.as_f64().unwrap_or(0.0) as i64)),
        Some(Value::String(string)) if php::numeric(string).is_some() => Some(php::int(string)),
        _ => None,
    }
}

static RESOLUTION: std::sync::LazyLock<Pattern> = std::sync::LazyLock::new(|| {
    Pattern::compile("/(?<width>\\d{3,5})\\s*[x×]\\s*(?<height>\\d{3,5})/i").expect("valid pattern")
});
static RESOLUTION_HEIGHT: std::sync::LazyLock<Pattern> =
    std::sync::LazyLock::new(|| Pattern::compile("/(?<height>2160|1440|1080|720|480|576)p?/i").expect("valid pattern"));

/// `StreamStatsService::detectQuality()`
fn detect_quality(stats: &Value) -> String {
    let resolution = string_value(key(stats, "resolution"));
    let mut width = None;
    let mut height = None;
    if !resolution.is_empty() {
        if let Some(captures) = RESOLUTION.captures(&resolution) {
            width = captures.get("width").map(|value| php::int(value));
            height = captures.get("height").map(|value| php::int(value));
        } else if let Some(captures) = RESOLUTION_HEIGHT.captures(&resolution) {
            height = captures.get("height").map(|value| php::int(value));
        } else if resolution.to_lowercase().contains("4k") {
            return "4K".into();
        }
    }
    let width = width.or_else(|| int_value(key(stats, "width")));
    let height = height.or_else(|| int_value(key(stats, "height")));
    if width.is_some_and(|width| width >= 3800) || height.is_some_and(|height| height >= 2000) {
        return "4K".into();
    }
    if width.is_some_and(|width| width >= 1900) || height.is_some_and(|height| height >= 1080) {
        return "1080p".into();
    }
    if width.is_some_and(|width| width >= 1260) || height.is_some_and(|height| height >= 720) {
        return "720p".into();
    }
    match height {
        Some(height) if height > 0 => format!("{height}p"),
        _ => String::new(),
    }
}

/// `Str::of($value)->lower()->replace(['_', '-'], ' ')->squish()`
fn codec_key(value: &str) -> String {
    value
        .to_lowercase()
        .replace(['_', '-'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// `StreamStatsService::detectVideoCodec()`
fn detect_video_codec(stats: &Value) -> String {
    let raw = string_value(coalesce([key(stats, "video_codec"), key(stats, "codec_name")]));
    match codec_key(&raw).as_str() {
        "h264" | "h 264" | "avc" | "mpeg4 avc" => "H.264".into(),
        "h265" | "h 265" | "hevc" => "H.265".into(),
        "av1" => "AV1".into(),
        "vp9" => "VP9".into(),
        "vp8" => "VP8".into(),
        "mpeg2video" | "mpeg 2 video" | "mpeg2" => "MPEG-2".into(),
        _ => raw.to_uppercase(),
    }
}

/// `StreamStatsService::detectAudio()`
fn detect_audio(stats: &Value) -> String {
    let codec = string_value(key(stats, "audio_codec"));
    let codec = match codec_key(&codec).as_str() {
        "aac" => "AAC".to_string(),
        "ac3" => "AC-3".into(),
        "eac3" | "e ac3" | "e ac 3" => "E-AC-3".into(),
        "dts" => "DTS".into(),
        "truehd" => "TrueHD".into(),
        "flac" => "FLAC".into(),
        "mp3" => "MP3".into(),
        "opus" => "Opus".into(),
        _ => codec.to_uppercase(),
    };
    let raw_channels = coalesce([key(stats, "audio_channels"), key(stats, "channels")]);
    let channels_text = string_value(raw_channels);
    let channels = match channels_text.to_lowercase().replace([' ', '_'], "").as_str() {
        "1" | "mono" => "1.0".to_string(),
        "2" | "stereo" => "2.0".into(),
        "6" | "5.1" | "5-1" => "5.1".into(),
        "8" | "7.1" | "7-1" => "7.1".into(),
        _ => channels_text.clone(),
    };
    // array_filter() drops '' and '0'
    [codec, channels]
        .into_iter()
        .filter(|part| !php::falsy(part))
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

/// `StreamStatsService::detectHdr()`
fn detect_hdr(stats: &Value) -> String {
    let lower = |names: &[&str]| string_value(coalesce(names.iter().map(|name| key(stats, name)))).to_lowercase();
    let hdr = lower(&["hdr", "dynamic_range"]);
    let profile = lower(&["video_profile", "profile"]);
    let transfer = lower(&["color_transfer"]);
    let space = lower(&["color_space"]);
    let primaries = lower(&["color_primaries"]);
    let codec_tag = lower(&["codec_tag_string"]);
    let side_data = match key(stats, "side_data_list") {
        Some(side_data @ (Value::Array(_) | Value::Object(_))) => {
            let mut flat = Vec::new();
            walk_scalars(side_data, &mut flat);
            flat.join(" ").to_ascii_lowercase()
        }
        _ => String::new(),
    };
    let combined = format!("{hdr} {profile} {transfer} {space} {primaries} {codec_tag} {side_data}");
    let any = |needles: &[&str]| needles.iter().any(|needle| combined.contains(needle));

    if any(&[
        "dolby vision",
        "dovi",
        "dvhe",
        "dvh1",
        "dolby_vision",
        "dovi configuration",
    ]) || codec_tag == "dav1"
        || codec_tag == "dva1"
    {
        return "DV".into();
    }
    if any(&[
        "hdr10+",
        "hdr10plus",
        "smpte2094-40",
        "smpte 2094-40",
        "smpte2094_40",
        "st2094-40",
    ]) {
        return "HDR10+".into();
    }
    let has_pq = transfer.contains("smpte2084") || transfer.contains("st2084");
    let has_mastering = side_data.contains("mastering display") || side_data.contains("content light level");
    if (has_pq && has_mastering) || any(&["hdr10"]) {
        return "HDR10".into();
    }
    if any(&["hdr", "smpte2084", "st2084", "arib-std-b67", "hlg", "bt2020"]) {
        return "HDR".into();
    }
    String::new()
}

/// `array_walk_recursive()` collecting scalars as strings.
fn walk_scalars(value: &Value, flat: &mut Vec<String>) {
    match value {
        Value::Array(items) => items.iter().for_each(|item| walk_scalars(item, flat)),
        Value::Object(map) => map.values().for_each(|item| walk_scalars(item, flat)),
        Value::Null => {}
        scalar => flat.push(php::to_string(scalar)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filesystem_safe_names_follow_php() {
        assert_eq!(make_filesystem_safe("  A: B / C?  ", None), "A B C");
        assert_eq!(make_filesystem_safe("A:B", Some("dash")), "A-B");
        assert_eq!(make_filesystem_safe("...", None), "Unnamed");
        assert_eq!(make_filesystem_safe("0", None), "Unnamed");
        assert_eq!(collapse_repeats("a--b---c", '-'), "a-b-c");
    }

    #[test]
    fn truncates_on_a_character_boundary() {
        let name = "é".repeat(200);
        let truncated = truncate_filename(&name, ".strm");
        assert!(truncated.len() <= 250);
        assert_eq!(truncated.chars().count(), 125);
    }

    #[test]
    fn detects_stream_qualities() {
        let stats = normalize_stats(&json!([
            {"stream": {"codec_type": "video", "codec_name": "hevc", "width": 3840, "height": 2160, "color_transfer": "smpte2084", "side_data_list": [{"side_data_type": "Mastering display metadata"}]}},
            {"stream": {"codec_type": "audio", "codec_name": "eac3", "channels": 6}}
        ]));
        assert_eq!(detect_quality(&stats), "4K");
        assert_eq!(detect_video_codec(&stats), "H.265");
        assert_eq!(detect_audio(&stats), "E-AC-3 5.1");
        assert_eq!(detect_hdr(&stats), "HDR10");
    }

    #[test]
    fn escapes_xml_like_ent_xml1() {
        assert_eq!(
            xml_element("t", &json!("a&b<\"'"), &[], 1),
            "    <t>a&amp;b&lt;\"'</t>\n"
        );
        assert_eq!(xml_element("t", &json!(false), &[], 1), "    <t></t>\n");
        assert_eq!(xml_element("t", &json!(""), &[], 1), "");
    }
}
