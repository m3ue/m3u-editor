//! `App\Jobs\SyncVodStrmFiles` for a playlist: write a `.strm` file (and optionally a movie
//! `.nfo`) per enabled VOD channel, track each file in `strm_file_mappings` so renames move
//! it, then clean up orphaned files and empty directories.
//!
//! The editor sends what needs its PHP services: the stream file settings (`toSyncSettings()`),
//! the legacy General Settings, and the proxy URL prefix built from the playlist's owner and
//! internal password. It refreshes media servers, notifies and completes the phase afterwards.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use laravel::db::{self, Raw, col, values};
use laravel::model::update;
use laravel::stream::TryStreamExt;
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::models::{self, MediaSourceMatch, StrmFileMapping};
use crate::support::{app_time, json, numbers, pcre::Pattern, strings, xml};

const CHANNEL_MORPH: &str = "App\\Models\\Channel";
const EPISODE_MORPH: &str = "App\\Models\\Episode";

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
    /// The raw naming fields of each setting (`trash_*_components`, `group_versions`), which
    /// `toSyncSettings()` flattens but the naming services read with their own defaults.
    #[serde(default)]
    pub naming_settings: HashMap<String, Map<String, Value>>,
    #[serde(default)]
    pub legacy_settings: Map<String, Value>,
    #[serde(default)]
    pub legacy_sync_location: Option<String>,
    /// `getBaseUrl("/movie/{owner}/{password}/")`: the proxy URL up to the channel id.
    pub proxy_url_prefix: String,
    #[serde(default)]
    pub prefer_media_server_sources: bool,
    /// Only these channels of the playlist (the sync actions on a selection, a group or one
    /// channel), as `SyncVodStrmFiles`' `channel_ids`.
    #[serde(default)]
    pub channel_ids: Option<Vec<i64>>,
}

/// The movies or series whose sync location doesn't exist and couldn't be created, so nothing of
/// theirs was written (#1985).
#[derive(Debug, Default, Serialize)]
pub struct Blocked {
    #[serde(rename = "blocked")]
    pub count: usize,
    #[serde(rename = "blocked_locations")]
    pub locations: BTreeSet<String>,
    /// Whether any other movie or series was synced.
    #[serde(skip)]
    pub others_synced: bool,
}

impl Blocked {
    fn add(&mut self, written: Written) {
        match written {
            Written::Synced => self.others_synced = true,
            Written::Skipped => {}
            Written::Blocked(location) => {
                self.count += 1;
                self.locations.insert(location);
            }
        }
    }
}

/// What a movie's or series' sync did.
enum Written {
    Synced,
    /// Its files are off, or it has none.
    Skipped,
    /// Its sync location, which couldn't be created.
    Blocked(String),
}

#[derive(Debug, Default, Serialize)]
pub struct VodCounts {
    pub total: usize,
    #[serde(flatten)]
    pub blocked: Blocked,
    pub sync_locations: usize,
    pub orphans_removed: usize,
    /// The movies whose files couldn't be written (#1987).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<SyncError>,
}

/// One `strm_file_mappings` row.
#[derive(Debug, Clone)]
struct Mapping {
    id: i64,
    sync_location: String,
    current_path: String,
    current_url: String,
    /// Decoded as the model's `array` cast does.
    path_options: Value,
    nfo_hash: Option<String>,
}

impl From<StrmFileMapping> for Mapping {
    fn from(mapping: StrmFileMapping) -> Self {
        Self {
            id: mapping.id,
            sync_location: mapping.sync_location,
            current_path: mapping.current_path,
            current_url: mapping.current_url.unwrap_or_default(),
            path_options: decode(mapping.path_options),
            nfo_hash: mapping.nfo_hash,
        }
    }
}

/// `path_options` is a plain `json` column, which keeps the text as written: the framework
/// binds JSON through serde, so it is bound as PHP's `json_encode()` text and cast, keeping the
/// stored bytes identical to the editor's (`\\/` and `\\uXXXX` escapes).
fn path_options_value(encoded: &str) -> Raw {
    db::raw!("{encoded}::json")
}

/// A stream file setting: its `toSyncSettings()` and its raw naming fields.
#[derive(Clone, Copy)]
struct Setting<'a> {
    sync: &'a Map<String, Value>,
    naming: Option<&'a Map<String, Value>>,
}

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
fn decode(value: Option<Value>) -> Value {
    value.map(json::decoded_as_array).unwrap_or(Value::Null)
}

impl From<models::Channel> for Channel {
    fn from(channel: models::Channel) -> Self {
        Self {
            id: channel.id,
            title: channel.title,
            title_custom: channel.title_custom,
            url: channel.url,
            url_custom: channel.url_custom,
            group: channel.group,
            group_id: channel.group_id,
            stream_file_setting_id: channel.stream_file_setting_id,
            sync_location: channel.sync_location,
            sync_settings: decode(channel.sync_settings),
            info: decode(channel.info),
            movie_data: decode(channel.movie_data),
            year: channel.year.map(|year| numbers::int(&year)),
            tmdb_id: channel.tmdb_id,
            imdb_id: channel.imdb_id,
            edition: channel.edition,
            container_extension: channel.container_extension,
            stream_stats: decode(channel.stream_stats),
        }
    }
}

impl From<models::Group> for Group {
    fn from(group: models::Group) -> Self {
        Self {
            name: group.name,
            name_internal: group.name_internal,
            stream_file_setting_id: group.stream_file_setting_id,
        }
    }
}

impl From<models::Category> for Group {
    fn from(category: models::Category) -> Self {
        Self {
            name: category.name,
            name_internal: category.name_internal,
            stream_file_setting_id: category.stream_file_setting_id,
        }
    }
}

/// `StrmFileMapping::bulkLoadForSyncables()`: the mappings of `ids` at `locations`, by id.
async fn bulk_load(morph: &str, ids: &[i64], locations: &[String]) -> laravel::Result<Vec<StrmFileMapping>> {
    StrmFileMapping::query()
        .filter(
            StrmFileMapping::syncable_type.eq(morph)
                & StrmFileMapping::syncable_id.is_in(ids.iter().copied())
                & StrmFileMapping::sync_location.is_in(locations.iter().cloned()),
        )
        .order_by(StrmFileMapping::id.asc())
        .get()
        .await
}

/// `performGlobalCleanup()`'s locations: `distinct()->pluck('sync_location')` over the
/// mappings whose channel or episode (`whereHasMorph('syncable')`) is in the playlist.
/// With `only` (a column of `table` and the ids it may hold), just the mappings of the selected
/// channels, or of the selected series' episodes (`whereIntegerInRaw()`, chunked here).
async fn mapped_locations(
    morph: &str,
    table: &str,
    user_id: Option<i64>,
    playlist_id: i64,
    only: Option<(&str, &[i64])>,
) -> laravel::Result<Vec<String>> {
    let owned = |ids: Option<&[i64]>| {
        let mut owned = db::table(table).filter(
            col(format!("{table}.id")).eq(col("strm_file_mappings.syncable_id"))
                & col("playlist_id").eq(playlist_id)
                & col("is_aio_failover_clone").eq(false),
        );
        if let Some(user_id) = user_id {
            owned = owned.filter(col("user_id").eq(user_id));
        }
        if let (Some((column, _)), Some(ids)) = (only, ids) {
            owned = owned.filter(col(format!("{table}.{column}")).is_in(ids.iter().copied()));
        }
        owned
    };
    let Some((_, ids)) = only else {
        return StrmFileMapping::query()
            .filter(StrmFileMapping::syncable_type.eq(morph) & db::exists(owned(None)))
            .distinct()
            .pluck(StrmFileMapping::sync_location)
            .await;
    };
    let mut locations: Vec<String> = Vec::new();
    for chunk in ids.chunks(ID_CHUNK) {
        for location in StrmFileMapping::query()
            .filter(StrmFileMapping::syncable_type.eq(morph) & db::exists(owned(Some(chunk))))
            .distinct()
            .pluck(StrmFileMapping::sync_location)
            .await?
        {
            if !locations.contains(&location) {
                locations.push(location);
            }
        }
    }
    Ok(locations)
}

/// Ids per `IN (...)` list, under PostgreSQL's limit on bound parameters.
const ID_CHUNK: usize = 10_000;

pub(crate) fn key<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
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
pub(crate) fn coalesce<'a>(values: impl IntoIterator<Item = Option<&'a Value>>) -> Option<&'a Value> {
    values.into_iter().flatten().next()
}

pub(crate) fn is_scalar(value: &Value) -> bool {
    matches!(value, Value::Bool(_) | Value::Number(_) | Value::String(_))
}

/// PHP's `empty()`.
pub(crate) fn empty(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::Bool(bool)) => !bool,
        Some(Value::Number(number)) => number.as_f64() == Some(0.0),
        Some(Value::String(string)) => strings::falsy(string),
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
        Some(Value::Array(items)) => items.iter().any(|item| json::loose_eq(&needle, item)),
        Some(Value::Object(map)) => map.values().any(|item| json::loose_eq(&needle, item)),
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
    if strings::falsy(result) {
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
        let pattern = json::to_string(pattern);
        if !pattern.is_empty() {
            name = name.replace(&pattern, "");
        }
    }
    php_trim(&name, " \t\n\r\0\x0B").into()
}

fn make_dir(path: &Path, mode: u32) -> std::io::Result<()> {
    fs::DirBuilder::new().recursive(true).mode(mode).create(path)
}

fn parent(path: &str) -> PathBuf {
    Path::new(path).parent().map(Path::to_path_buf).unwrap_or_default()
}

/// Whether a movie's or series' own Location Override counts: it names a folder on the server to
/// write to, so only when its owner may use stream file sync.
async fn may_override_location(user_id: Option<i64>) -> laravel::Result<bool> {
    let Some(user_id) = user_id else {
        return Ok(false);
    };
    Ok(models::User::query()
        .find(user_id)
        .await?
        .is_some_and(|user| user.has_permission("use_stream_file_sync")))
}

/// The sync over a playlist's enabled VOD channels, then the global cleanup.
pub async fn sync_vod(options: &VodOptions, timezone: &TimeZone) -> laravel::Result<VodCounts> {
    let mut counts = VodCounts::default();
    let sync = VodSync {
        options,
        timezone,
        location_overrides: may_override_location(options.user_id).await?,
    };

    // `getBaseChannelsQuery()`, 50 per batch, 25 per chunk, in id order
    let mut query = models::Channel::query().filter(
        models::Channel::is_vod.eq(true)
            & models::Channel::enabled.eq(true)
            & models::Channel::playlist_id.eq(options.playlist_id)
            & models::Channel::is_aio_failover_clone.eq(false),
    );
    if let Some(user_id) = options.user_id {
        query = query.filter(models::Channel::user_id.eq(user_id));
    }
    let ids: Vec<i64> = match options.channel_ids.as_deref() {
        None => {
            query
                .order_by(models::Channel::id.asc())
                .pluck(models::Channel::id)
                .await?
        }
        Some(selected) => {
            let mut ids = Vec::new();
            for chunk in selected.chunks(ID_CHUNK) {
                ids.extend(
                    query
                        .clone()
                        .filter(models::Channel::id.is_in(chunk.iter().copied()))
                        .pluck(models::Channel::id)
                        .await?,
                );
            }
            ids.sort_unstable();
            ids.dedup();
            ids
        }
    };
    counts.total = ids.len();

    for chunk in ids.chunks(25) {
        sync.chunk(chunk, &mut counts).await?;
    }

    // `performGlobalCleanup()`
    let only = options.channel_ids.as_deref().map(|ids| ("id", ids));
    let locations = mapped_locations(CHANNEL_MORPH, "channels", options.user_id, options.playlist_id, only).await?;
    counts.sync_locations = locations.len();
    for location in &locations {
        counts.orphans_removed += cleanup_orphaned(CHANNEL_MORPH, location).await?;
        cleanup_empty_directories_in_location(location);
    }
    Ok(counts)
}

struct VodSync<'a> {
    options: &'a VodOptions,
    timezone: &'a TimeZone,
    location_overrides: bool,
}

impl VodSync<'_> {
    fn setting(&self, id: Option<i64>) -> Option<Setting<'_>> {
        let id = id?.to_string();
        Some(Setting {
            sync: self.options.stream_file_settings.get(&id)?,
            naming: self.options.naming_settings.get(&id),
        })
    }

    /// `resolveVodSyncSettings()`: channel, then group, then global stream file setting,
    /// else the legacy settings merged with the channel's own.
    fn resolve_settings(&self, channel: &Channel, group: Option<&Group>) -> (Value, Option<Setting<'_>>) {
        let setting = self
            .setting(channel.stream_file_setting_id)
            .or_else(|| group.and_then(|group| self.setting(group.stream_file_setting_id)))
            .or_else(|| self.setting(self.options.global_setting_id));

        if let Some(setting) = setting {
            let mut settings = setting.sync.clone();
            if let Some(location) = channel
                .sync_location
                .as_deref()
                .filter(|location| self.location_overrides && !strings::falsy(location))
            {
                settings.insert("sync_location".into(), Value::String(location.into()));
            }
            return (Value::Object(settings), Some(setting));
        }

        let mut settings = self.options.legacy_settings.clone();
        let location = channel
            .sync_location
            .clone()
            .filter(|_| self.location_overrides)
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
    async fn chunk(&self, ids: &[i64], counts: &mut VodCounts) -> laravel::Result<()> {
        // `whereIn()->get()`: no ORDER BY, as PHP reads them
        let channels: Vec<Channel> = models::Channel::query()
            .filter(models::Channel::id.is_in(ids.iter().copied()) & models::Channel::is_aio_failover_clone.eq(false))
            .get()
            .await?
            .into_iter()
            .map(Channel::from)
            .collect();

        // `with('group')`
        let group_ids: Vec<i64> = channels.iter().filter_map(|channel| channel.group_id).collect();
        let groups: HashMap<i64, Group> = models::Group::query()
            .filter(models::Group::id.is_in(group_ids) & models::Group::deleted_at.is_null())
            .get()
            .await?
            .into_iter()
            .map(|group| (group.id, Group::from(group)))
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
                .map(json::to_string)
                .filter(|location| !strings::falsy(location))
                .map(|location| location.trim_end_matches('/').to_string())
                .filter(|location| !strings::falsy(location))
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            if !locations.is_empty() {
                let mut by_location: HashMap<String, HashMap<i64, Mapping>> = HashMap::new();
                for mapping in bulk_load(CHANNEL_MORPH, ids, &locations).await? {
                    let syncable_id = mapping.syncable_id;
                    let mapping = Mapping::from(mapping);
                    by_location
                        .entry(mapping.sync_location.clone())
                        .or_default()
                        .insert(syncable_id, mapping);
                }
                cache = Some(by_location);
            }
        }

        for (channel, (settings, setting)) in channels.iter().zip(&resolved) {
            let group = channel.group_id.and_then(|id| groups.get(&id));
            let location_cache = cache.as_ref().map(|cache| {
                let location = key(settings, "sync_location").map(json::to_string).unwrap_or_default();
                cache.get(location.trim_end_matches('/'))
            });
            let written = self
                .channel(
                    channel,
                    group,
                    settings,
                    *setting,
                    location_cache,
                    media_urls.get(&channel.id),
                )
                .await;
            // One movie's failure doesn't end the others' sync
            match written {
                Ok(written) => counts.blocked.add(written),
                Err(error) => {
                    tracing::error!(channel_id = channel.id, %error, "STRM Sync: a movie's files couldn't be written");
                    counts.errors.push(SyncError {
                        name: channel
                            .title_custom
                            .clone()
                            .or_else(|| channel.title.clone())
                            .unwrap_or_default(),
                        message: error.to_string(),
                    });
                }
            }
        }
        Ok(())
    }

    /// `mediaSourceMatch.mediaChannel`: the matched media server channel's URL, when enabled.
    async fn media_server_urls(&self, ids: &[i64]) -> laravel::Result<HashMap<i64, Option<String>>> {
        let matches = MediaSourceMatch::query()
            .filter(MediaSourceMatch::channel_id.is_in(ids.iter().copied()))
            .order_by(MediaSourceMatch::id.asc())
            .get()
            .await?;
        let media_ids: Vec<i64> = matches.iter().filter_map(|found| found.media_channel_id).collect();
        let media: HashMap<i64, models::Channel> = models::Channel::query()
            .filter(models::Channel::id.is_in(media_ids) & models::Channel::is_aio_failover_clone.eq(false))
            .get()
            .await?
            .into_iter()
            .map(|channel| (channel.id, channel))
            .collect();
        let mut urls = HashMap::new();
        for found in matches {
            let media_channel = found.media_channel_id.and_then(|id| media.get(&id));
            let (Some(channel_id), Some(channel)) = (found.channel_id, media_channel) else {
                continue;
            };
            if channel.enabled.unwrap_or(false) {
                urls.entry(channel_id).or_insert_with(|| channel.url.clone());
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
        setting: Option<Setting<'_>>,
        mapping_cache: Option<Option<&HashMap<i64, Mapping>>>,
        media_url: Option<&Option<String>>,
    ) -> laravel::Result<Written> {
        let settings_json = settings;
        if !truthy(key(settings_json, "enabled")) {
            return Ok(Written::Skipped);
        }

        let title_raw = channel
            .title_custom
            .clone()
            .or_else(|| channel.title.clone())
            .unwrap_or_default();
        let location_raw = key(settings_json, "sync_location")
            .map(json::to_string)
            .unwrap_or_default();
        let sync_location = location_raw.trim_end_matches('/').to_string();
        let mut path = sync_location.clone();
        if !Path::new(&path).is_dir() {
            if path.is_empty() || make_dir(Path::new(&path), 0o755).is_err() {
                tracing::error!(
                    "Error sync .strm files for VOD channel \"{}\": Sync location \"{path}\" does not exist.",
                    channel.title.as_deref().unwrap_or("")
                );
                return Ok(Written::Blocked(sync_location));
            }
            let restored = restore_for_sync_location(&sync_location).await?;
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
            .or_else(|| Some(json::to_string(&replace_char)));
        let safe = |name: &str| {
            if truthy(Some(&clean_special_chars)) {
                make_filesystem_safe(name, replace.as_deref())
            } else {
                make_filesystem_safe(name, None)
            }
        };
        let bracket = if json::to_string(&tmdb_id_format) == "curly" {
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
                make_dir(Path::new(&group_path), 0o777)?;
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
                    title_folder.push_str(&format!(
                        " {}imdb-{}{}",
                        bracket.0,
                        json::to_string(&imdb_id),
                        bracket.1
                    ));
                }
            }
            let title_path = format!("{path}/{}", safe(&title_folder));
            if !Path::new(&title_path).is_dir() {
                make_dir(Path::new(&title_path), 0o777)?;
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
            && truthy(setting.sync.get("trash_guide_naming_enabled"))
        {
            let extras = movie_extras(channel, setting.naming);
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
                    json::to_string(tmdb_id.unwrap()),
                    bracket.1
                ));
            } else if !empty(imdb_id) {
                file_name.push_str(&format!(
                    " {}imdb-{}{}",
                    bracket.0,
                    json::to_string(imdb_id.unwrap()),
                    bracket.1
                ));
            }
        }

        if in_array("group", Some(&filename_metadata)) {
            file_name.push_str(&format!(" - {}", filter(&group_name())));
        }

        file_name = safe(&file_name);

        let replace_name = json::to_string(&replace_char);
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
            .map(json::to_string)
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
                    return Ok(Written::Synced);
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
            Some(None) | None => find_mapping(CHANNEL_MORPH, channel.id, &sync_location).await?,
        };
        let mut mapping = sync_file(
            existing,
            CHANNEL_MORPH,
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
                write_nfo(&nfo_path, &nfo, &mut mapping, self.timezone).await?;
            }
        }
        Ok(Written::Synced)
    }
}

/// PHP's `(int)` cast.
fn int_cast(value: &Value) -> i64 {
    match value {
        Value::Null => 0,
        Value::Bool(bool) => i64::from(*bool),
        Value::Number(number) => number.as_i64().unwrap_or_else(|| number.as_f64().unwrap_or(0.0) as i64),
        Value::String(string) => numbers::int(string),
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

async fn find_mapping(morph: &str, syncable_id: i64, sync_location: &str) -> laravel::Result<Option<Mapping>> {
    Ok(StrmFileMapping::query()
        .filter(
            StrmFileMapping::syncable_type.eq(morph)
                & StrmFileMapping::syncable_id.eq(syncable_id)
                & StrmFileMapping::sync_location.eq(sync_location),
        )
        .first()
        .await?
        .map(Mapping::from))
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
    existing: Option<Mapping>,
    morph: &str,
    syncable_id: i64,
    sync_location: &str,
    expected_path: &str,
    url: &str,
    path_options: &Value,
    timezone: &TimeZone,
) -> laravel::Result<Mapping> {
    let options_json = json::json_encode_ascii(path_options);
    let Some(mut mapping) = existing else {
        // createNewFile()
        let directory = parent(expected_path);
        if !directory.is_dir() && make_dir(&directory, 0o755).is_err() {
            return Err(laravel::Error::msg(format!(
                "STRM Sync: Failed to create directory: {}",
                directory.display()
            )));
        }
        if !write_file(expected_path, url) {
            return Err(laravel::Error::msg(format!(
                "STRM Sync: Failed to write file: {expected_path}"
            )));
        }
        // `StrmFileMapping::create()`, through the query builder for the `json` column's text
        let now = app_time::now(timezone);
        let id = db::table("strm_file_mappings")
            .insert_get_id(
                values! {
                    syncable_type: morph,
                    syncable_id: syncable_id,
                    sync_location: sync_location,
                    current_path: expected_path,
                    current_url: url,
                    path_options: path_options_value(&options_json),
                    updated_at: now,
                    created_at: now,
                },
                "id",
            )
            .await?;
        return Ok(Mapping {
            id,
            sync_location: sync_location.into(),
            current_path: expected_path.into(),
            current_url: url.into(),
            path_options: path_options.clone(),
            nfo_hash: None,
        });
    };

    if mapping.current_path != expected_path {
        rename_file(&mapping, expected_path, url);
        update_mapping(&mapping, Some(expected_path), url, &options_json, timezone).await?;
        mapping.current_path = expected_path.into();
        mapping.current_url = url.into();
        mapping.path_options = path_options.clone();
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
        update_mapping(&mapping, None, url, &options_json, timezone).await?;
        mapping.current_url = url.into();
        mapping.path_options = path_options.clone();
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
    if !json::loose_eq(&mapping.path_options, path_options) {
        let now = app_time::now(timezone);
        StrmFileMapping::query()
            .filter(StrmFileMapping::id.eq(mapping.id))
            .update_values(values! { path_options: path_options_value(&options_json), updated_at: now })
            .await?;
        mapping.path_options = path_options.clone();
    }
    Ok(mapping)
}

async fn update_mapping(
    mapping: &Mapping,
    path: Option<&str>,
    url: &str,
    options_json: &str,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let now = app_time::now(timezone);
    let mut changes = values! { current_url: url, path_options: path_options_value(options_json), updated_at: now };
    if let Some(path) = path {
        changes = changes.set("current_path", path);
    }
    StrmFileMapping::query()
        .filter(StrmFileMapping::id.eq(mapping.id))
        .update_values(changes)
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
async fn restore_for_sync_location(sync_location: &str) -> laravel::Result<usize> {
    let root = sync_location.trim_end_matches('/');
    let mappings = StrmFileMapping::query()
        .filter(StrmFileMapping::sync_location.eq(root))
        .get()
        .await?;
    let mut restored = 0;
    for mapping in mappings.into_iter().map(Mapping::from) {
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

#[derive(db::FromRow)]
struct OrphanedMapping {
    id: i64,
    current_path: Option<String>,
}

/// `cleanupOrphaned(Channel::class, $location)`: mappings whose channel is gone or disabled,
/// with their files and NFOs, by id 500 at a time.
async fn cleanup_orphaned(morph: &str, sync_location: &str) -> laravel::Result<usize> {
    let location = sync_location.trim_end_matches('/');
    let table = if morph == EPISODE_MORPH { "episodes" } else { "channels" };
    let mut query = db::table("strm_file_mappings")
        .filter(
            col("strm_file_mappings.syncable_type").eq(morph) & col("strm_file_mappings.sync_location").eq(location),
        )
        .left_join(
            table,
            col("strm_file_mappings.syncable_id").eq(col(format!("{table}.id"))),
        );
    let mut orphaned = col(format!("{table}.id")).is_null() | col(format!("{table}.enabled")).eq(false);
    // Disabling a series leaves its episodes enabled, so an episode's files are also orphaned
    // once its series is disabled or gone
    if morph == EPISODE_MORPH {
        query = query.left_join("series", col("series.id").eq(col("episodes.series_id")));
        orphaned = orphaned | col("series.id").is_null() | col("series.enabled").eq(false);
    }
    let mut pages = query
        .filter(orphaned)
        .select(["strm_file_mappings.id", "strm_file_mappings.current_path"])
        .chunk_by_id::<OrphanedMapping>(500, "strm_file_mappings.id");

    let mut count = 0;
    while let Some(rows) = pages.try_next().await? {
        let mut ids = Vec::with_capacity(rows.len());
        for row in &rows {
            ids.push(row.id);
            if let Some(path) = row.current_path.as_deref().filter(|path| !path.is_empty()) {
                let _ = fs::remove_file(path);
                let nfo = strm_path_to_nfo_path(path);
                if nfo != path && exists(&nfo) {
                    let _ = fs::remove_file(&nfo);
                }
            }
        }
        count += rows.len();
        if let Err(error) = StrmFileMapping::query()
            .filter(StrmFileMapping::id.is_in(ids))
            .delete()
            .await
        {
            tracing::warn!(%error, "STRM Sync: Bulk delete of orphaned mappings failed");
        }
    }
    Ok(count)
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
async fn write_nfo(path: &str, content: &str, mapping: &mut Mapping, timezone: &TimeZone) -> laravel::Result<()> {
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
    update!(StrmFileMapping::query().filter(StrmFileMapping::id.eq(mapping.id)) {
        nfo_hash: Some(hash.clone()),
        updated_at: Some(app_time::now(timezone)),
    })
    .await?;
    mapping.nfo_hash = Some(hash);
    Ok(())
}

/// `xmlElement()`: nothing for null, `''` or arrays.
pub(crate) fn xml_element(name: &str, value: &Value, attributes: &[(&str, &str)], indent: usize) -> String {
    match value {
        Value::Null | Value::Array(_) | Value::Object(_) => return String::new(),
        Value::String(string) if string.is_empty() => return String::new(),
        _ => {}
    }
    let attributes: String = attributes
        .iter()
        .map(|(name, value)| format!(" {name}=\"{}\"", xml::escape_text(value)))
        .collect();
    format!(
        "{}<{name}{attributes}>{}</{name}>\n",
        "    ".repeat(indent),
        xml::escape_text(&json::to_string(value))
    )
}

/// `getScalarValue()`: an array's first value.
pub(crate) fn scalar_value(value: Option<&Value>) -> Option<Value> {
    match value {
        Some(Value::Array(items)) => items.first().cloned(),
        Some(Value::Object(map)) => map.values().next().cloned(),
        Some(value) => Some(value.clone()),
        None => None,
    }
}

/// A PHP `foreach` over a comma-separated string (trimmed) or an array.
pub(crate) fn list_items(value: &Value) -> Option<Vec<Value>> {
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
pub(crate) fn item_name(item: &Value) -> Value {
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
        let outline: String = json::to_string(plot).chars().take(300).collect();
        xml += &xml_element("outline", &Value::String(outline), &[], 1);
    }

    let year = match channel.year {
        Some(year) => Some(Value::from(year)),
        None => coalesce([key(info, "year"), key(movie, "releasedate")]).cloned(),
    };
    if let Some(year) = year.filter(|year| !empty(Some(year))) {
        let text = json::to_string(&year);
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
            Value::String(string) => numbers::numeric(string),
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
            Value::String(string) => numbers::numeric(string),
            Value::Bool(bool) => Some(f64::from(u8::from(*bool))),
            _ => None,
        };
        let runtime = match numeric {
            Some(seconds) if seconds > 300.0 => Value::String(numbers::float_to_string((seconds / 60.0).round())),
            Some(_) => runtime.clone(),
            // A non-numeric string compares as a string, and dividing it throws
            None if json::to_string(runtime).as_str() > "300" => return None,
            None => runtime.clone(),
        };
        xml += &xml_element("runtime", &runtime, &[], 1);
    }

    // getContentRating()
    let rating = key(info, "mpaa_rating")
        .filter(|value| truthy(Some(value)))
        .or_else(|| key(info, "tmdb_certification"))
        .filter(|value| json::filled(value));
    if let Some(rating) = rating {
        let rating = Value::String(json::to_string(rating));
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
                    let thumb = Value::String(format!("https://image.tmdb.org/t/p/w185{}", json::to_string(profile)));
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
        Value::String(numbers::float_to_string(result))
    }
}

/// `trim((string) $value)` for scalars, else `''` (`VodFileNameService::stringValue()`).
fn string_value(value: Option<&Value>) -> String {
    match value {
        Some(value) if is_scalar(value) => php_trim(&json::to_string(value), " \t\n\r\0\x0B").into(),
        _ => String::new(),
    }
}

/// `VodFileNameService::generateMovieExtras()`: edition, then `[quality video audio hdr]`.
/// The channel and setting have no manual quality/codec columns, so those come from the
/// probed stream stats only.
fn movie_extras(channel: &Channel, naming: Option<&Map<String, Value>>) -> String {
    let default_components = json!(["quality", "video", "audio", "hdr"]);
    let field = |name: &str| {
        naming
            .and_then(|naming| naming.get(name))
            .filter(|value| !value.is_null())
    };
    let components = field("trash_movie_components").unwrap_or(&default_components);
    let use_plex_marker = field("group_versions").is_none_or(|value| truthy(Some(value)));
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
        Value::String(format!("{}x{}", json::to_string(&width), json::to_string(&height)))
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
        Some(Value::String(string)) if numbers::numeric(string).is_some() => Some(numbers::int(string)),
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
            width = captures.get("width").map(|value| numbers::int(value));
            height = captures.get("height").map(|value| numbers::int(value));
        } else if let Some(captures) = RESOLUTION_HEIGHT.captures(&resolution) {
            height = captures.get("height").map(|value| numbers::int(value));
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
        .filter(|part| !strings::falsy(part))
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
        scalar => flat.push(json::to_string(scalar)),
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

/// What the editor resolves for `SyncSeriesStrmFiles` before the series are processed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeriesOptions {
    pub playlist_id: i64,
    pub user_id: i64,
    /// `default_series_stream_file_setting_id`
    #[serde(default)]
    pub global_setting_id: Option<i64>,
    #[serde(default)]
    pub stream_file_settings: HashMap<String, Map<String, Value>>,
    /// The raw naming fields of each setting (`trash_*_components`, `group_versions`), which
    /// `toSyncSettings()` flattens but the naming services read with their own defaults.
    #[serde(default)]
    pub naming_settings: HashMap<String, Map<String, Value>>,
    #[serde(default)]
    pub legacy_settings: Map<String, Value>,
    #[serde(default)]
    pub legacy_sync_location: Option<String>,
    /// `getBaseUrl("/series/{owner}/{password}/")`, or none when the playlist has no owner or
    /// password (episodes are then skipped, as PHP does).
    #[serde(default)]
    pub proxy_url_prefix: Option<String>,
    #[serde(default)]
    pub prefer_media_server_sources: bool,
    /// Only these series of the playlist (the sync actions on a selection, a category or one
    /// series), as `SyncSeriesStrmFiles`' `series_ids`.
    #[serde(default)]
    pub series_ids: Option<Vec<i64>>,
}

/// A series that failed to sync, for the editor's error notification.
#[derive(Debug, Serialize, Deserialize)]
pub struct SyncError {
    #[serde(rename = "series_name")]
    pub name: String,
    pub message: String,
}

#[derive(Debug, Default, Serialize)]
pub struct SeriesCounts {
    pub total: usize,
    #[serde(flatten)]
    pub blocked: Blocked,
    pub sync_locations: usize,
    pub orphans_removed: usize,
    pub errors: Vec<SyncError>,
}

struct SeriesRow {
    id: i64,
    name: Option<String>,
    enabled: bool,
    release_date: Option<String>,
    /// The `integer` casts of the text columns.
    tmdb_id: Option<i64>,
    tvdb_id: Option<i64>,
    imdb_id: Option<String>,
    metadata: Value,
    cover: Option<String>,
    backdrop_path: Value,
    sync_location: Option<String>,
    sync_settings: Value,
    stream_file_setting_id: Option<i64>,
    category_id: Option<i64>,
}

struct EpisodeRow {
    id: i64,
    title: Option<String>,
    season: Option<i32>,
    episode_num: Option<i32>,
    info: Value,
    tmdb_id: Option<i32>,
    url: Option<String>,
    container_extension: Option<String>,
    stream_stats: Value,
}

/// The sync over a playlist's enabled series, then the global cleanup.
pub async fn sync_series(options: &SeriesOptions, timezone: &TimeZone) -> laravel::Result<SeriesCounts> {
    let mut counts = SeriesCounts::default();
    let query = models::Series::query().filter(
        models::Series::enabled.eq(true)
            & models::Series::user_id.eq(options.user_id)
            & models::Series::playlist_id.eq(options.playlist_id),
    );
    let ids: Vec<i64> = match options.series_ids.as_deref() {
        None => {
            query
                .order_by(models::Series::id.asc())
                .pluck(models::Series::id)
                .await?
        }
        Some(selected) => {
            let mut ids = Vec::new();
            for chunk in selected.chunks(ID_CHUNK) {
                ids.extend(
                    query
                        .clone()
                        .filter(models::Series::id.is_in(chunk.iter().copied()))
                        .pluck(models::Series::id)
                        .await?,
                );
            }
            ids.sort_unstable();
            ids.dedup();
            ids
        }
    };
    counts.total = ids.len();

    let sync = SeriesSync {
        options,
        timezone,
        location_overrides: may_override_location(Some(options.user_id)).await?,
    };
    for chunk in ids.chunks(10) {
        sync.chunk(chunk, &mut counts).await?;
    }

    let only = options.series_ids.as_deref().map(|ids| ("series_id", ids));
    let locations = mapped_locations(
        EPISODE_MORPH,
        "episodes",
        Some(options.user_id),
        options.playlist_id,
        only,
    )
    .await?;
    counts.sync_locations = locations.len();
    for location in &locations {
        counts.orphans_removed += cleanup_orphaned(EPISODE_MORPH, location).await?;
        cleanup_empty_directories_in_location(location);
    }
    Ok(counts)
}

struct SeriesSync<'a> {
    options: &'a SeriesOptions,
    timezone: &'a TimeZone,
    location_overrides: bool,
}

impl From<models::Series> for SeriesRow {
    fn from(series: models::Series) -> Self {
        Self {
            id: series.id,
            name: series.name,
            enabled: series.enabled.unwrap_or(false),
            release_date: series.release_date,
            tmdb_id: int_column(series.tmdb_id),
            tvdb_id: int_column(series.tvdb_id),
            imdb_id: series.imdb_id,
            metadata: decode(series.metadata),
            cover: series.cover,
            backdrop_path: decode(series.backdrop_path),
            sync_location: series.sync_location,
            sync_settings: decode(series.sync_settings),
            stream_file_setting_id: series.stream_file_setting_id,
            category_id: series.category_id,
        }
    }
}

impl From<models::Episode> for EpisodeRow {
    fn from(episode: models::Episode) -> Self {
        Self {
            id: episode.id,
            title: episode.title,
            season: episode.season,
            episode_num: episode.episode_num,
            info: decode(episode.info),
            tmdb_id: episode.tmdb_id,
            url: episode.url,
            container_extension: episode.container_extension,
            stream_stats: decode(episode.stream_stats),
        }
    }
}

/// A text column under the model's `integer` cast.
fn int_column(value: Option<String>) -> Option<i64> {
    value.map(|value| numbers::int(&value))
}

impl SeriesSync<'_> {
    fn setting(&self, id: Option<i64>) -> Option<Setting<'_>> {
        let id = id?.to_string();
        Some(Setting {
            sync: self.options.stream_file_settings.get(&id)?,
            naming: self.options.naming_settings.get(&id),
        })
    }

    /// `resolveSeriesSyncSettings()`
    fn resolve_settings(&self, series: &SeriesRow, category: Option<&Group>) -> (Value, Option<Setting<'_>>) {
        let setting = self
            .setting(series.stream_file_setting_id)
            .or_else(|| category.and_then(|category| self.setting(category.stream_file_setting_id)))
            .or_else(|| self.setting(self.options.global_setting_id));
        if let Some(setting) = setting {
            let mut settings = setting.sync.clone();
            if let Some(location) = series
                .sync_location
                .as_deref()
                .filter(|location| self.location_overrides && !strings::falsy(location))
            {
                settings.insert("sync_location".into(), Value::String(location.into()));
            }
            return (Value::Object(settings), Some(setting));
        }
        let mut settings = self.options.legacy_settings.clone();
        let location = series
            .sync_location
            .clone()
            .filter(|_| self.location_overrides)
            .or_else(|| self.options.legacy_sync_location.clone());
        settings.insert(
            "sync_location".into(),
            location.map(Value::String).unwrap_or(Value::Null),
        );
        if let Value::Object(own) = &series.sync_settings {
            for (name, value) in own {
                settings.insert(name.clone(), value.clone());
            }
        }
        (Value::Object(settings), None)
    }

    async fn chunk(&self, ids: &[i64], counts: &mut SeriesCounts) -> laravel::Result<()> {
        let series: Vec<SeriesRow> = models::Series::query()
            .filter(models::Series::id.is_in(ids.iter().copied()))
            .get()
            .await?
            .into_iter()
            .map(SeriesRow::from)
            .collect();

        // `with('enabled_episodes')`: one query, no ORDER BY, grouped in the order returned
        let mut episodes: HashMap<i64, Vec<EpisodeRow>> = HashMap::new();
        let enabled_episodes = models::Episode::query()
            .filter(
                models::Episode::series_id.is_in(ids.iter().copied())
                    & models::Episode::enabled.eq(true)
                    & models::Episode::is_aio_failover_clone.eq(false),
            )
            .get()
            .await?;
        for episode in enabled_episodes {
            if let Some(series_id) = episode.series_id {
                episodes.entry(series_id).or_default().push(EpisodeRow::from(episode));
            }
        }

        // `with('category')`
        let category_ids: Vec<i64> = series.iter().filter_map(|series| series.category_id).collect();
        let categories: HashMap<i64, Group> = models::Category::query()
            .filter(models::Category::id.is_in(category_ids))
            .get()
            .await?
            .into_iter()
            .map(|category| (category.id, Group::from(category)))
            .collect();

        let media_urls = if self.options.prefer_media_server_sources {
            self.media_server_urls(ids).await?
        } else {
            HashMap::new()
        };

        for series in &series {
            let category = series.category_id.and_then(|id| categories.get(&id));
            let series_episodes = episodes.get(&series.id).map(Vec::as_slice).unwrap_or_default();
            // `catch (\Exception $e)`: notified, and the next series goes on
            match self.series(series, category, series_episodes, &media_urls).await {
                Ok(written) => counts.blocked.add(written),
                Err(error) => {
                    tracing::error!(series_id = series.id, %error, "STRM Sync: Exception during fetchMetadataForSeries");
                    counts.errors.push(SyncError {
                        name: series.name.clone().unwrap_or_default(),
                        message: error.to_string(),
                    });
                }
            }
        }
        Ok(())
    }

    /// `mediaSourceMatch.mediaEpisode`: the matched media server episode's URL, when enabled.
    async fn media_server_urls(&self, series_ids: &[i64]) -> laravel::Result<HashMap<i64, Option<String>>> {
        let series_episodes = models::Episode::query()
            .filter(models::Episode::series_id.is_in(series_ids.iter().copied()))
            .select_column(models::Episode::id);
        let matches = MediaSourceMatch::query()
            .filter(MediaSourceMatch::episode_id.is_in(series_episodes))
            .order_by(MediaSourceMatch::id.asc())
            .get()
            .await?;
        let media_ids: Vec<i64> = matches.iter().filter_map(|found| found.media_episode_id).collect();
        let media: HashMap<i64, models::Episode> = models::Episode::query()
            .filter(models::Episode::id.is_in(media_ids) & models::Episode::is_aio_failover_clone.eq(false))
            .get()
            .await?
            .into_iter()
            .map(|episode| (episode.id, episode))
            .collect();
        let mut urls = HashMap::new();
        for found in matches {
            let media_episode = found.media_episode_id.and_then(|id| media.get(&id));
            let (Some(episode_id), Some(episode)) = (found.episode_id, media_episode) else {
                continue;
            };
            let url = if episode.enabled { episode.url.clone() } else { None };
            urls.entry(episode_id).or_insert(url);
        }
        Ok(urls)
    }

    /// `fetchMetadataForSeries()`
    async fn series(
        &self,
        series: &SeriesRow,
        category: Option<&Group>,
        episodes: &[EpisodeRow],
        media_urls: &HashMap<i64, Option<String>>,
    ) -> laravel::Result<Written> {
        if !series.enabled {
            return Ok(Written::Skipped);
        }
        let (settings, _) = self.resolve_settings(series, category);
        if !truthy(key(&settings, "enabled")) || episodes.is_empty() {
            return Ok(Written::Skipped);
        }

        let sync_location = key(&settings, "sync_location")
            .map(json::to_string)
            .unwrap_or_default()
            .trim_end_matches('/')
            .to_string();
        let series_name = series.name.clone().unwrap_or_default();
        if !Path::new(&sync_location).is_dir() {
            if sync_location.is_empty() || make_dir(Path::new(&sync_location), 0o755).is_err() {
                tracing::error!(
                    "Error sync .strm files for series \"{series_name}\": Sync location \"{sync_location}\" does not exist."
                );
                return Ok(Written::Blocked(sync_location));
            }
            let restored = restore_for_sync_location(&sync_location).await?;
            tracing::info!(
                sync_location,
                restored,
                "STRM Sync: Created missing sync location and restored files"
            );
        }

        // `bulkLoadForSyncables()`: always a cache, so a mapping it lacks is created
        let episode_ids: Vec<i64> = episodes.iter().map(|episode| episode.id).collect();
        let cache: HashMap<i64, Mapping> = bulk_load(EPISODE_MORPH, &episode_ids, std::slice::from_ref(&sync_location))
            .await?
            .into_iter()
            .map(|mapping| (mapping.syncable_id, Mapping::from(mapping)))
            .collect();

        let setting_or = |name: &str, default: Value| key(&settings, name).cloned().unwrap_or(default);
        let path_structure = setting_or("path_structure", json!(["category", "series", "season"]));
        let replace_char = setting_or("replace_char", json!("space"));
        let clean_special_chars = setting_or("clean_special_chars", Value::Bool(false));
        let tmdb_id_format = setting_or("tmdb_id_format", json!("square"));
        let filename_metadata = setting_or("filename_metadata", json!([]));
        let tmdb_apply_to = setting_or("tmdb_id_apply_to", json!("episodes"));
        let name_filter_enabled = setting_or("name_filter_enabled", Value::Bool(false));
        let name_filter_patterns = setting_or("name_filter_patterns", json!([]));
        let remove_consecutive = setting_or("remove_consecutive_chars", Value::Bool(false));

        // Strict in_array()
        let strict_contains =
            |haystack: &Value, needle: &str| values(Some(haystack)).iter().any(|item| item.as_str() == Some(needle));
        let tmdb_enabled = strict_contains(&filename_metadata, "tmdb_id");
        let apply_to = tmdb_apply_to.as_str().unwrap_or("");
        let tmdb_on_series = tmdb_enabled && matches!(apply_to, "series" | "both");
        let tmdb_on_episodes = tmdb_enabled && matches!(apply_to, "episodes" | "both");

        let filter_on = truthy(Some(&name_filter_enabled));
        let patterns = values(Some(&name_filter_patterns));
        let filter = |name: &str| {
            if !filter_on || empty(Some(&name_filter_patterns)) {
                name.to_string()
            } else {
                apply_name_filter(name, true, &patterns, false)
            }
        };
        let replace = Some(json::to_string(&replace_char));
        let safe = |name: &str| {
            if truthy(Some(&clean_special_chars)) {
                make_filesystem_safe(name, replace.as_deref())
            } else {
                make_filesystem_safe(name, None)
            }
        };
        let bracket = if json::to_string(&tmdb_id_format) == "curly" {
            ("{", "}")
        } else {
            ("[", "]")
        };
        let category_name = || {
            category
                .and_then(|category| category.name.clone())
                .or_else(|| category.and_then(|category| category.name_internal.clone()))
                .unwrap_or_else(|| "Uncategorized".into())
        };

        let mut path = sync_location.clone();
        if in_array("category", Some(&path_structure)) {
            path = format!("{path}/{}", safe(&filter(&category_name())));
        }
        let release_date = series.release_date.clone().filter(|date| !strings::falsy(date));
        if in_array("series", Some(&path_structure)) {
            let mut folder = filter(&series_name);
            if let Some(date) = &release_date {
                let year = substr4(date);
                if !folder.contains(&format!("({year})")) {
                    folder.push_str(&format!(" ({year})"));
                }
            }
            // The series' own ids only: an episode's would name another title (#2000)
            let (tmdb, tvdb, imdb) = series_movie_db_ids(series);
            let tmdb = tmdb.filter(is_scalar);
            let tvdb = tvdb.filter(is_scalar);
            let imdb = imdb.filter(is_scalar);
            if tmdb_on_series {
                if !empty(tmdb.as_ref()) {
                    folder.push_str(&format!(
                        " {}tmdb-{}{}",
                        bracket.0,
                        json::to_string(tmdb.as_ref().unwrap()),
                        bracket.1
                    ));
                } else if !empty(tvdb.as_ref()) {
                    folder.push_str(&format!(
                        " {}tvdb-{}{}",
                        bracket.0,
                        json::to_string(tvdb.as_ref().unwrap()),
                        bracket.1
                    ));
                } else if !empty(imdb.as_ref()) {
                    folder.push_str(&format!(
                        " {}imdb-{}{}",
                        bracket.0,
                        json::to_string(imdb.as_ref().unwrap()),
                        bracket.1
                    ));
                }
            }
            path = format!("{path}/{}", safe(&folder));
        }
        let series_folder = path.clone();

        let generate_nfo = truthy(key(&settings, "generate_nfo"));
        if generate_nfo {
            write_series_nfo(series, &series_folder, filter_on, &patterns);
        }

        let Some(prefix) = self.options.proxy_url_prefix.as_deref() else {
            tracing::warn!(
                series_id = series.id,
                "STRM Sync: Series has no associated playlist user, skipping episode URL generation"
            );
            return Ok(Written::Synced);
        };

        // Trash Guide naming: series, then category, then global setting (no legacy)
        let naming_setting = self
            .setting(series.stream_file_setting_id)
            .or_else(|| category.and_then(|category| self.setting(category.stream_file_setting_id)))
            .or_else(|| self.setting(self.options.global_setting_id))
            .filter(|setting| truthy(setting.sync.get("trash_guide_naming_enabled")));

        let url_type = key(&settings, "url_type")
            .map(json::to_string)
            .unwrap_or_else(|| "proxy".into());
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

        for episode in episodes {
            let pad = |value: Option<i32>| format!("{:0>2}", value.map(|value| value.to_string()).unwrap_or_default());
            let prefix_code = format!("S{}E{}", pad(episode.season), pad(episode.episode_num));
            let title = match &episode.title {
                Some(title) => filter(title),
                None => String::new(),
            };
            let mut file_name = format!("{prefix_code} - {title}");
            if in_array("year", Some(&filename_metadata))
                && let Some(date) = &release_date
            {
                file_name.push_str(&format!(" ({})", substr4(date)));
            }
            if let Some(setting) = naming_setting {
                let extras = episode_extras(&episode.stream_stats, setting.naming);
                if !extras.is_empty() {
                    file_name.push(' ');
                    file_name.push_str(&extras);
                }
            }
            if tmdb_on_episodes {
                // The episode's own id only: its series' would name another title (#2000)
                let column = episode.tmdb_id.filter(|id| *id != 0).map(Value::from);
                let tmdb = coalesce([column.as_ref(), key(&episode.info, "tmdb_id")]).filter(|value| is_scalar(value));
                if !empty(tmdb) {
                    file_name.push_str(&format!(
                        " {}tmdb-{}{}",
                        bracket.0,
                        json::to_string(tmdb.unwrap()),
                        bracket.1
                    ));
                }
            }
            if in_array("category", Some(&filename_metadata)) {
                file_name.push_str(&format!(" - {}", filter(&category_name())));
            }
            file_name = safe(&file_name);
            let replace_name = json::to_string(&replace_char);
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
            let file_path = if in_array("season", Some(&path_structure)) {
                format!("{path}/Season {}/{file_name}", pad(episode.season))
            } else {
                format!("{path}/{file_name}")
            };

            let url = if url_type == "original" {
                let mut url = episode.url.clone();
                if let Some(Some(media_url)) = media_urls.get(&episode.id) {
                    url = Some(media_url.clone());
                }
                match url {
                    Some(url) => url,
                    None => {
                        tracing::warn!(episode_id = episode.id, "STRM Sync: Episode has no URL, skipping");
                        continue;
                    }
                }
            } else {
                let extension = episode.container_extension.clone().unwrap_or_else(|| "mp4".into());
                format!("{prefix}{}.{extension}", episode.id)
                    .trim_end_matches('.')
                    .to_string()
            };

            let existing = cache.get(&episode.id).cloned();
            let mut mapping = sync_file(
                existing,
                EPISODE_MORPH,
                episode.id,
                &sync_location,
                &file_path,
                &url,
                &path_options,
                self.timezone,
            )
            .await?;
            if generate_nfo && let Some(nfo) = episode_nfo(episode, series, filter_on, &patterns) {
                write_nfo(&replace_strm_extension(&file_path), &nfo, &mut mapping, self.timezone).await?;
            }
        }
        Ok(Written::Synced)
    }
}

/// `substr($date, 0, 4)`
pub(crate) fn substr4(value: &str) -> String {
    String::from_utf8_lossy(&value.as_bytes()[..value.len().min(4)]).into_owned()
}

/// `Series::getMovieDbIds()`: tmdb as an int, tvdb and imdb as they are.
fn series_movie_db_ids(series: &SeriesRow) -> (Option<Value>, Option<Value>, Option<Value>) {
    let metadata = &series.metadata;
    let tvdb_column = series.tvdb_id.map(Value::from);
    let tmdb_column = series.tmdb_id.map(Value::from);
    let imdb_column = series.imdb_id.clone().map(Value::String);
    let tvdb = coalesce([tvdb_column.as_ref(), key(metadata, "tvdb_id"), key(metadata, "tvdb")]).cloned();
    let tmdb = coalesce([tmdb_column.as_ref(), key(metadata, "tmdb_id"), key(metadata, "tmdb")])
        .map(|value| Value::from(int_cast(value)));
    let imdb = coalesce([imdb_column.as_ref(), key(metadata, "imdb_id"), key(metadata, "imdb")]).cloned();
    (tmdb, tvdb, imdb)
}

/// `NfoService::getSeriesProviderId()`
fn series_provider_id(series: &SeriesRow, provider: &str) -> Option<Value> {
    let dedicated = match provider {
        "tmdb" => series.tmdb_id.map(Value::from),
        "tvdb" => series.tvdb_id.map(Value::from),
        _ => series.imdb_id.clone().map(Value::String),
    };
    let dedicated = scalar_value(dedicated.as_ref());
    if !empty(dedicated.as_ref()) {
        return dedicated;
    }
    scalar_value(coalesce([
        key(&series.metadata, &format!("{provider}_id")),
        key(&series.metadata, provider),
    ]))
}

/// `getFirstUsableImage()`
fn first_usable_image(values: &[Option<&Value>]) -> Option<Value> {
    for value in values.iter().flatten() {
        let candidates = match value {
            Value::Array(items) => items.clone(),
            Value::Object(map) => map.values().cloned().collect(),
            other => vec![(*other).clone()],
        };
        for candidate in candidates {
            if let Some(Value::String(image)) = scalar_value(Some(&candidate))
                && !image.trim().is_empty()
            {
                return Some(Value::String(image));
            }
        }
    }
    None
}

pub(crate) fn append_scalar(xml: &mut String, tag: &str, value: Option<&Value>) {
    if let Some(value) = value.filter(|value| !empty(Some(value)) && is_scalar(value)) {
        *xml += &xml_element(tag, value, &[], 1);
    }
}

fn append_image(xml: &mut String, tag: &str, value: Option<&Value>, attributes: &[(&str, &str)]) {
    if let Some(Value::String(url)) = scalar_value(value).filter(|url| !empty(Some(url))) {
        *xml += &xml_element(tag, &Value::String(tmdb_image_url(url)), attributes, 1);
    }
}

/// `tmdbImageUrl()`: a bare TMDB path made absolute, a full URL as it is.
pub(crate) fn tmdb_image_url(url: String) -> String {
    if url.starts_with("http") {
        url
    } else {
        format!("https://image.tmdb.org/t/p/original{url}")
    }
}

/// `NfoService::generateSeriesNfo()`: `tvshow.nfo` in the series folder, rewritten only when
/// its content changed (no mapping tracks it).
fn write_series_nfo(series: &SeriesRow, folder: &str, filter_enabled: bool, patterns: &[Value]) {
    let metadata = &series.metadata;
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<tvshow>\n");
    let Some(name) = &series.name else {
        // applyNameFilter(string) with null throws, and the catch skips the NFO
        return;
    };
    let name = Value::String(apply_name_filter(name, filter_enabled, patterns, true));
    for tag in ["title", "originaltitle", "sorttitle"] {
        xml += &xml_element(tag, &name, &[], 1);
    }
    if let Some(plot @ Value::String(_)) = key(metadata, "plot").filter(|plot| !empty(Some(plot))) {
        xml += &xml_element("plot", plot, &[], 1);
        xml += &xml_element("outline", plot, &[], 1);
    }
    if let Some(date) = series.release_date.as_ref().filter(|date| !strings::falsy(date)) {
        xml += &xml_element("year", &Value::String(substr4(date)), &[], 1);
        xml += &xml_element("premiered", &Value::String(date.clone()), &[], 1);
    }
    append_scalar(&mut xml, "rating", key(metadata, "vote_average"));
    append_scalar(&mut xml, "votes", key(metadata, "vote_count"));
    if let Some(status @ Value::String(_)) = key(metadata, "status").filter(|status| !empty(Some(status))) {
        xml += &xml_element("status", status, &[], 1);
    }
    // Series::getContentRating()
    if let Some(rating) = coalesce([key(metadata, "content_rating"), key(metadata, "official_rating")])
        .filter(|value| json::filled(value))
    {
        append_scalar(&mut xml, "mpaa", Some(&Value::String(json::to_string(rating))));
    }
    if let Some(genres) = key(metadata, "genres").filter(|genres| !empty(Some(genres)))
        && let Some(genres) = list_items(genres)
    {
        for genre in genres {
            let name = item_name(&genre);
            if !empty(Some(&name)) {
                xml += &xml_element("genre", &name, &[], 1);
            }
        }
    }
    if let Some(networks @ (Value::Array(_) | Value::Object(_))) = key(metadata, "networks") {
        for network in values(Some(networks)) {
            let name = item_name(&network);
            if !empty(Some(&name)) {
                xml += &xml_element("studio", &name, &[], 1);
            }
        }
    }
    let cover = series.cover.clone().map(Value::String);
    let poster = first_usable_image(&[cover.as_ref(), key(metadata, "cover"), key(metadata, "poster_path")]);
    let backdrop = first_usable_image(&[
        Some(&series.backdrop_path).filter(|value| !value.is_null()),
        key(metadata, "backdrop_path"),
    ]);
    append_image(&mut xml, "thumb", poster.as_ref(), &[("aspect", "poster")]);
    append_image(&mut xml, "fanart", backdrop.as_ref(), &[]);
    append_image(
        &mut xml,
        "thumb",
        key(metadata, "clearlogo"),
        &[("aspect", "clearlogo")],
    );
    for (provider, extra) in [("tmdb", true), ("tvdb", false), ("imdb", false)] {
        if let Some(id) = series_provider_id(series, provider).filter(|id| !empty(Some(id))) {
            let attributes: Vec<(&str, &str)> = if extra {
                vec![("type", provider), ("default", "true")]
            } else {
                vec![("type", provider)]
            };
            xml += &xml_element("uniqueid", &id, &attributes, 1);
            xml += &xml_element(&format!("{provider}id"), &id, &[], 1);
        }
    }
    xml += "</tvshow>\n";

    if !Path::new(folder).is_dir() && make_dir(Path::new(folder), 0o755).is_err() {
        tracing::error!("NfoService: Failed to create directory: {folder}");
        return;
    }
    let path = format!("{}/tvshow.nfo", folder.trim_end_matches('/'));
    if fs::read_to_string(&path).is_ok_and(|existing| existing == xml) {
        return;
    }
    if !write_file(&path, &xml) {
        tracing::error!("NfoService: Failed to write file: {path}");
    }
}

/// `NfoService::generateEpisodeNfo()`
fn episode_nfo(episode: &EpisodeRow, series: &SeriesRow, filter_enabled: bool, patterns: &[Value]) -> Option<String> {
    let info = &episode.info;
    // The episode's own ids only: its series' would name another title (#2000)
    let column = episode.tmdb_id.filter(|id| *id != 0).map(Value::from);
    let tmdb_id = [
        column.as_ref(),
        key(info, "tmdb_episode_id"),
        key(info, "tmdb_id"),
        key(info, "tmdb"),
    ]
    .into_iter()
    .map(scalar_value)
    .find(|id| !empty(id.as_ref()))
    .flatten();
    let tvdb_id = scalar_value(coalesce([key(info, "tvdb_id"), key(info, "tvdb")]));
    let imdb_id = scalar_value(coalesce([key(info, "imdb_id"), key(info, "imdb")]));

    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<episodedetails>\n");
    // applyNameFilter(string) with a null title or name throws, and the catch skips the NFO
    let title = apply_name_filter(episode.title.as_deref()?, filter_enabled, patterns, true);
    let show = apply_name_filter(series.name.as_deref()?, filter_enabled, patterns, true);
    xml += &xml_element("title", &Value::String(title), &[], 1);
    xml += &xml_element("showtitle", &Value::String(show), &[], 1);
    xml += &xml_element(
        "season",
        &episode.season.map(Value::from).unwrap_or(Value::Null),
        &[],
        1,
    );
    xml += &xml_element(
        "episode",
        &episode.episode_num.map(Value::from).unwrap_or(Value::Null),
        &[],
        1,
    );
    append_scalar(&mut xml, "plot", key(info, "plot"));
    append_scalar(
        &mut xml,
        "aired",
        coalesce([key(info, "air_date"), key(info, "releasedate")]),
    );
    append_scalar(
        &mut xml,
        "rating",
        coalesce([key(info, "vote_average"), key(info, "rating")]),
    );
    if !empty(key(info, "runtime")) {
        xml += &xml_element("runtime", key(info, "runtime").unwrap(), &[], 1);
    } else if !empty(key(info, "duration_secs")) {
        let seconds = key(info, "duration_secs").unwrap();
        let numeric = match seconds {
            Value::Number(number) => number.as_f64(),
            Value::String(string) => numbers::numeric(string),
            Value::Bool(bool) => Some(f64::from(u8::from(*bool))),
            // Dividing a non-numeric value throws, and the catch skips the NFO
            _ => None,
        }?;
        xml += &xml_element(
            "runtime",
            &Value::String(numbers::float_to_string((numeric / 60.0).round())),
            &[],
            1,
        );
    }
    let still = scalar_value(key(info, "still_path"));
    let movie_image = scalar_value(key(info, "movie_image"));
    if let Some(Value::String(still)) = still.filter(|value| !empty(Some(value))) {
        let url = if still.starts_with("http") {
            still
        } else {
            format!("https://image.tmdb.org/t/p/original{still}")
        };
        xml += &xml_element("thumb", &Value::String(url), &[], 1);
    } else if let Some(image @ Value::String(_)) = movie_image.filter(|value| !empty(Some(value))) {
        xml += &xml_element("thumb", &image, &[], 1);
    }
    if let Some(id) = tmdb_id {
        xml += &xml_element("uniqueid", &id, &[("type", "tmdb"), ("default", "true")], 1);
    }
    if let Some(id) = tvdb_id.filter(|id| !empty(Some(id))) {
        xml += &xml_element("uniqueid", &id, &[("type", "tvdb")], 1);
    }
    if let Some(id) = imdb_id.filter(|id| !empty(Some(id))) {
        xml += &xml_element("uniqueid", &id, &[("type", "imdb")], 1);
    }
    xml += "</episodedetails>\n";
    Some(xml)
}

/// `SerieFileNameService::generateEpisodeExtras()`: `[quality video audio hdr]` from the
/// probed stream stats.
fn episode_extras(stream_stats: &Value, naming: Option<&Map<String, Value>>) -> String {
    let stats = normalize_stats(stream_stats);
    let default_components = json!(["quality", "video", "audio", "hdr"]);
    let components = naming
        .and_then(|naming| naming.get("trash_episode_components"))
        .filter(|value| !value.is_null())
        .unwrap_or(&default_components);
    let wants = |name: &str| values(Some(components)).iter().any(|item| item.as_str() == Some(name));
    let parts: Vec<String> = [
        ("quality", detect_quality(&stats)),
        ("video", detect_video_codec(&stats)),
        ("audio", detect_audio(&stats)),
        ("hdr", detect_hdr(&stats)),
    ]
    .into_iter()
    .filter(|(name, value)| wants(name) && !strings::falsy(value))
    .map(|(_, value)| value)
    .collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!("[{}]", parts.join(" "))
    }
}
