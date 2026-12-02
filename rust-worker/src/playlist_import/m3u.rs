//! `ProcessM3uImport::processM3uPlus()` and `processChannelCollection()`: download or open
//! the playlist file, parse it like `sparkison/m3u-parser`, create or update its groups,
//! hash each channel's `source_id`, and stage the rows for `chunks::import()`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use laravel::db::sqlx::{self, PgPool, Row};
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::m3u_parser::{self, Tag};
use super::provider::{Provider, Throttle};
use super::rules::{self, GroupFilter, UrlRule, UrlRules};
use super::sql::{self, Cell};
use super::xtream::{Failure, set_progress, wall_clock};
use super::{ChannelRow, Format, Kind, StagedChunk, collision, staging};
use crate::php::{self, Key};
use crate::php_time;

/// The playlist file: downloaded from the provider, or read from disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Source {
    /// An `http(s)` URL (spaces already `%20`), saved to `file` after emptying `folder`.
    Download { url: String, timeout_seconds: i64 },
    /// An upload or local path.
    File { path: PathBuf },
    /// Nothing to read: the import fails as an invalid playlist file.
    Missing,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub playlist_id: i64,
    pub user_id: i64,
    pub batch_no: String,
    pub source: Source,
    /// `Storage::disk('local')->path($playlist->file_path)`
    pub file: PathBuf,
    /// `Storage::disk('local')->path($playlist->folder_path)`
    pub folder: PathBuf,
    pub user_agent: String,
    #[serde(default = "default_true")]
    pub verify_tls: bool,
    #[serde(default)]
    pub ignored_file_types: Vec<String>,
    /// `config('dev.max_channels') + 1`
    pub max_items: i64,
    #[serde(default)]
    pub preprocess: bool,
    #[serde(default)]
    pub use_regex: bool,
    #[serde(default)]
    pub selected_groups: Vec<Value>,
    #[serde(default)]
    pub included_group_prefixes: Vec<String>,
    /// Every enabled group's provider name, live or VOD (M3U has no types).
    #[serde(default)]
    pub enabled_groups: Vec<Value>,
    #[serde(default)]
    pub url_rules: Vec<UrlRule>,
    #[serde(default)]
    pub enable_channels: bool,
    #[serde(default)]
    pub auto_sort: bool,
    #[serde(default)]
    pub auto_sort_groups: bool,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub throttle: Throttle,
}

fn default_true() -> bool {
    true
}

/// How the staging ended, for the editor's `PlaylistImportStaged`.
#[derive(Debug, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    Preprocessed {
        mode: &'static str,
        parse_errors: Vec<String>,
    },
    Staged {
        mode: &'static str,
        stage_file: PathBuf,
        live_chunks: usize,
        max_hit: bool,
        parse_errors: Vec<String>,
    },
}

/// The M3U import's failures: an unreadable file, an exception, or a PHP `Error` the job
/// itself dies of (the editor only sends the import-failed alert, as PHP's `failed()` does).
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum M3uFailure {
    InvalidFile,
    M3uException { message: String },
    Fatal { message: String },
}

impl From<Failure> for M3uFailure {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::SendError { message, .. } | Failure::Exception { message } => M3uFailure::M3uException { message },
        }
    }
}

impl From<String> for M3uFailure {
    fn from(message: String) -> Self {
        M3uFailure::M3uException { message }
    }
}

impl From<sqlx::Error> for M3uFailure {
    fn from(error: sqlx::Error) -> Self {
        M3uFailure::M3uException {
            message: error.to_string(),
        }
    }
}

impl From<laravel::Error> for M3uFailure {
    fn from(error: laravel::Error) -> Self {
        M3uFailure::M3uException {
            message: error.to_string(),
        }
    }
}

/// The JSON encoding failure PHP hits staging a row with invalid UTF-8.
const MALFORMED_UTF8: &str = "Unable to encode attribute [payload] for model [App\\Models\\Job] to JSON: Malformed UTF-8 characters, possibly incorrectly encoded.";

/// `#EXTINF` attributes copied to channel columns, in `$attributes` order.
const ATTRIBUTES: [(&str, &[u8]); 13] = [
    ("name", b"tvg-name"),
    ("stream_id", b"tvg-id"),
    ("station_id", b"tvc-guide-stationid"),
    ("logo_internal", b"tvg-logo"),
    ("group", b"group-title"),
    ("group_internal", b"group-title"),
    ("channel", b"tvg-chno"),
    ("lang", b"tvg-language"),
    ("country", b"tvg-country"),
    ("catchup", b"catchup"),
    ("catchup_source", b"catchup-source"),
    ("tvg_shift", b"tvg-shift"),
    ("stream_type", b"tvg-type"),
];

/// One channel while it's built: values as PHP's row array holds them (bytes until yielded).
#[derive(Clone, Default)]
struct Building {
    title: Option<Vec<u8>>,
    name: Vec<u8>,
    url: Vec<u8>,
    logo_internal: Option<Vec<u8>>,
    channel: Option<i64>,
    channel_minor: Option<i64>,
    group: Vec<u8>,
    stream_id: Option<Vec<u8>>,
    station_id: Option<Vec<u8>>,
    lang: Option<Vec<u8>>,
    country: Option<Vec<u8>>,
    catchup: Option<Vec<u8>>,
    catchup_source: Option<Vec<u8>>,
    tvg_shift: Option<Vec<u8>>,
    stream_type: Option<String>,
    shift: i64,
    extvlcopt: Option<String>,
    kodidrop: Option<String>,
    enabled: bool,
}

/// Runs the import up to the staged rows.
pub async fn stage(options: &Options) -> Result<Outcome, M3uFailure> {
    let pool = sql::pool().await?;
    let timezone = php_time::timezone(options.timezone.as_deref());

    let file = match &options.source {
        Source::Download { url, timeout_seconds } => {
            let provider = Provider {
                user_agent: options.user_agent.clone(),
                verify_tls: options.verify_tls,
                throttle: options.throttle.clone(),
            };
            let download = options.folder.with_extension("rust-download");
            let status = provider
                .download(url, &download, *timeout_seconds)
                .await
                .map_err(Failure::from)?;
            if status == 200 {
                // Remove previously saved files, then keep the download as the playlist file
                let _ = tokio::fs::remove_dir_all(&options.folder).await;
                tokio::fs::create_dir_all(&options.folder)
                    .await
                    .map_err(|error| error.to_string())?;
                tokio::fs::rename(&download, &options.file)
                    .await
                    .map_err(|error| error.to_string())?;
                Some(options.file.clone())
            } else {
                let _ = tokio::fs::remove_file(&download).await;
                None
            }
        }
        Source::File { path } => Some(path.clone()),
        Source::Missing => None,
    };

    set_progress(&pool, options.playlist_id, "progress", 5.0, &timezone).await?;
    let Some(file) = file else {
        return Err(M3uFailure::InvalidFile);
    };
    set_progress(&pool, options.playlist_id, "progress", 10.0, &timezone).await?;

    let (built, parse_errors) = tokio::task::block_in_place(|| parse_and_build(options, &file))?;
    let filter = group_filter(options);

    set_progress(&pool, options.playlist_id, "progress", 15.0, &timezone).await?;
    import_channels(options, &pool, &timezone, &filter, built, parse_errors).await
}

fn group_filter(options: &Options) -> GroupFilter {
    GroupFilter::new(
        options.selected_groups.clone(),
        &options.included_group_prefixes,
        options.use_regex,
    )
}

/// Parse the playlist file and build its channel rows, grouped, with the parser's per-line
/// errors. No database access: the parity test runs this on the shared fixture.
pub fn parse_and_build(options: &Options, file: &std::path::Path) -> Result<(Built, Vec<String>), M3uFailure> {
    let parsed = m3u_parser::parse_file(file, 65536)?;
    let url_rules = UrlRules::new(options.url_rules.clone());
    let built = build_channels(options, &parsed.entries, &group_filter(options), &url_rules)?;
    Ok((built, parsed.errors))
}

pub struct Built {
    /// Channels grouped by group name, in first-seen order (`groupBy('group')`).
    pub groups: Vec<(String, Vec<ChannelRow>)>,
    /// Every group name seen, before filtering (`$this->groups`).
    pub seen_groups: Vec<Vec<u8>>,
    pub max_hit: bool,
}

/// The `LazyCollection` generator of `processM3uPlus()`, run to the end.
fn build_channels(
    options: &Options,
    entries: &[m3u_parser::Entry],
    filter: &GroupFilter,
    url_rules: &UrlRules,
) -> Result<Built, M3uFailure> {
    let mut built = Built {
        groups: Vec::new(),
        seen_groups: Vec::new(),
        max_hit: false,
    };
    let mut group_index: HashMap<Key, usize> = HashMap::new();
    let mut count: i64 = 0;
    let mut channel_no: i64 = 0;

    for entry in entries {
        channel_no += 1;
        // `getPath()` on an entry the file ended inside is a TypeError: the job itself fails
        let Some(path) = &entry.path else {
            return Err(M3uFailure::Fatal {
                message: "M3uParser\\M3uEntry::getPath(): Return value must be of type string, null returned".into(),
            });
        };

        let mut url = path.clone();
        if url.starts_with(b"http//") {
            url = [b"http://".as_slice(), &url[6..]].concat();
        } else if url.starts_with(b"https//") {
            url = [b"https://".as_slice(), &url[7..]].concat();
        }
        if options
            .ignored_file_types
            .iter()
            .any(|ignored| url.ends_with(ignored.as_bytes()))
        {
            continue;
        }

        let mut channel = Building {
            url,
            ..Building::default()
        };
        let mut extvlcopt: Vec<Value> = Vec::new();
        let mut kodidrop: Vec<Value> = Vec::new();
        for tag in &entry.tags {
            match tag {
                Tag::ExtGrp(value) => channel.group = value.clone(),
                Tag::ExtInf { title, .. } => {
                    channel.title = Some(title.clone());
                    apply_attributes(&mut channel, tag);
                    channel.stream_type = channel.stream_type.take().and_then(|value| {
                        let value: String = value.chars().take(255).collect();
                        (!php::falsy(&value)).then_some(value)
                    });
                    for attribute in [&b"catchup-days"[..], b"tvg-rec", b"timeshift"] {
                        if let Some(value) = tag.attribute(attribute) {
                            channel.shift = php::int(&lossy(m3u_parser::trim(value))) * 24;
                            break;
                        }
                    }
                }
                Tag::ExtVlcOpt(key, value) => extvlcopt.push(json!({"key": lossy(key), "value": lossy(value)})),
                Tag::KodiDrop(key, value) => kodidrop.push(json!({"key": lossy(key), "value": lossy(value)})),
                Tag::Other => {}
            }
        }
        if !extvlcopt.is_empty() {
            channel.extvlcopt = Some(Value::Array(extvlcopt).to_string());
        }
        if !kodidrop.is_empty() {
            channel.kodidrop = Some(Value::Array(kodidrop).to_string());
        }
        if channel.title.is_none() {
            // Name is required: the stream id, else the name
            channel.title = Some(channel.stream_id.clone().unwrap_or_else(|| channel.name.clone()));
        }

        let groups: Vec<Vec<u8>> = channel.group.split(|byte| *byte == b';').map(<[u8]>::to_vec).collect();
        for group in groups {
            built.seen_groups.push(group.clone());
            let group_value = Value::String(lossy(&group));
            if options.preprocess && !filter.includes(&group_value)? {
                continue;
            }
            let over_limit = count >= options.max_items;
            count += 1;
            if over_limit {
                built.max_hit = true;
                continue;
            }

            // The same row array is reused for each group, so `enabled` sticks once set
            if options.enable_channels
                || options
                    .enabled_groups
                    .iter()
                    .any(|name| php::loose_eq(name, &group_value))
            {
                channel.enabled = true;
            }
            let row = to_row(&channel, &group, channel_no, options, url_rules)?;

            let key = Key::from_php_string(&lossy(&group));
            let index = *group_index.entry(key.clone()).or_insert_with(|| {
                let name = match &key {
                    Key::Int(int) => int.to_string(),
                    Key::Str(string) => string.clone(),
                };
                built.groups.push((name, Vec::new()));
                built.groups.len() - 1
            });
            built.groups[index].1.push(row);
        }
    }

    Ok(built)
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The `#EXTINF` attribute mapping of `processM3uPlus()`.
fn apply_attributes(channel: &mut Building, tag: &Tag) {
    for (key, attribute) in ATTRIBUTES {
        let Some(value) = tag.attribute(attribute) else {
            continue;
        };
        let trimmed = m3u_parser::trim(value);
        if attribute == b"tvg-chno" {
            // Sub-channels ("5.1") keep their minor part; an empty value imports as 0
            let (major, minor) = rules::channel_number(Some(&Value::String(lossy(trimmed))));
            channel.channel = Some(major.unwrap_or(0));
            channel.channel_minor = minor;
            continue;
        }
        if attribute == b"tvg-logo" {
            channel.logo_internal = Some(replace_bytes(trimmed, b" ", b"%20"));
            continue;
        }

        let cleaned: Vec<u8> = trimmed
            .iter()
            .copied()
            .filter(|byte| !matches!(byte, b',' | b'"' | b'\''))
            .collect();
        match key {
            "name" => channel.name = cleaned,
            "stream_id" => channel.stream_id = Some(cleaned),
            "station_id" => channel.station_id = Some(cleaned),
            "group" | "group_internal" => channel.group = cleaned,
            "lang" => channel.lang = Some(cleaned),
            "country" => channel.country = Some(cleaned),
            "catchup" => channel.catchup = Some(cleaned),
            "catchup_source" => channel.catchup_source = Some(cleaned),
            "tvg_shift" => channel.tvg_shift = Some(cleaned),
            "stream_type" => channel.stream_type = Some(lossy(&cleaned)),
            _ => {}
        }
    }
}

fn replace_bytes(value: &[u8], find: &[u8], replace: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(value.len());
    let mut index = 0;
    while index < value.len() {
        if value[index..].starts_with(find) {
            out.extend_from_slice(replace);
            index += find.len();
        } else {
            out.push(value[index]);
            index += 1;
        }
    }
    out
}

/// The yielded row for one of the channel's groups. Invalid UTF-8 fails like PHP's JSON
/// encoding of the staged payload.
fn to_row(
    channel: &Building,
    group: &[u8],
    channel_no: i64,
    options: &Options,
    url_rules: &UrlRules,
) -> Result<ChannelRow, M3uFailure> {
    let text = |bytes: &[u8]| -> Result<String, M3uFailure> {
        String::from_utf8(bytes.to_vec()).map_err(|_| M3uFailure::M3uException {
            message: MALFORMED_UTF8.into(),
        })
    };
    let optional = |bytes: &Option<Vec<u8>>| -> Result<Cell, M3uFailure> { bytes.as_deref().map(text).transpose() };

    let title = text(channel.title.as_deref().unwrap_or_default())?;
    let name = text(&channel.name)?;
    let group = text(group)?;
    let url = text(&channel.url)?;

    Ok(ChannelRow {
        source_key: Some(format!("{title}{name}{group}")),
        title: Some(title),
        name: Some(name),
        url: Some(url_rules.apply(url)),
        logo_internal: optional(&channel.logo_internal)?,
        channel: channel.channel.map(|number| number.to_string()),
        channel_minor: channel.channel_minor.map(|number| number.to_string()),
        group_internal: Some(group),
        stream_id: optional(&channel.stream_id)?,
        enabled: channel.enabled,
        catchup: optional(&channel.catchup)?,
        shift: channel.shift,
        stream_type: channel.stream_type.clone(),
        container_extension: None,
        year: None,
        has_year: false,
        rating: None,
        rating_5based: None,
        source_added_at: None,
        source_id: None,
        sort: options.auto_sort.then_some(channel_no),
        station_id: optional(&channel.station_id)?,
        lang: optional(&channel.lang)?,
        country: optional(&channel.country)?,
        catchup_source: optional(&channel.catchup_source)?,
        tvg_shift: optional(&channel.tvg_shift)?,
        extvlcopt: channel.extvlcopt.clone(),
        kodidrop: channel.kodidrop.clone(),
    })
}

/// `processChannelCollection()`
async fn import_channels(
    options: &Options,
    pool: &PgPool,
    timezone: &TimeZone,
    filter: &GroupFilter,
    built: Built,
    parse_errors: Vec<String>,
) -> Result<Outcome, M3uFailure> {
    let now = || wall_clock(laravel::time::Timestamp::now(), timezone);
    let preprocessing = options.preprocess && filter.is_empty();
    let mut group_order = options.auto_sort_groups.then_some(1_i64);

    let stage_file = options.folder.join(format!("rust-import-{}.jsonl", options.batch_no));
    if !preprocessing {
        tokio::fs::create_dir_all(&options.folder)
            .await
            .map_err(|error| error.to_string())?;
    }
    let mut stage = (!preprocessing)
        .then(|| staging::Writer::create(&stage_file))
        .transpose()
        .map_err(|error| error.to_string())?;
    let mut chunks = 0;

    if !preprocessing {
        for (group_name, mut rows) in built.groups {
            let (group_id, name) = upsert_group(pool, options, &group_name, &mut group_order, &now()).await?;
            let existing = collision::existing_rows(pool, options.playlist_id, group_id, &group_name, &rows).await?;
            collision::assign(&mut rows, &existing);

            for rows in rows.chunks(50) {
                if let Some(stage) = stage.as_mut() {
                    stage
                        .write(&StagedChunk {
                            format: Format::M3u,
                            kind: Kind::Live,
                            group_id,
                            group_name: name.clone(),
                            rows: rows.to_vec(),
                        })
                        .map_err(|error| error.to_string())?;
                }
                chunks += 1;
            }
        }
    }
    if let Some(stage) = stage {
        stage.finish().map_err(|error| error.to_string())?;
    }

    // Source groups: every group name seen, deduplicated (`array_unique`)
    let mut seen: HashSet<Vec<u8>> = HashSet::new();
    let unique: Vec<String> = built
        .seen_groups
        .into_iter()
        .filter(|group| seen.insert(group.clone()))
        .map(|group| String::from_utf8(group).map_err(|_| MALFORMED_UTF8.to_string()))
        .collect::<Result<_, _>>()?;
    for chunk in unique.chunks(50) {
        let rows: Vec<Vec<Cell>> = chunk
            .iter()
            .map(|name| {
                let timestamp = now();
                vec![
                    sql::text(name.clone()),
                    sql::int(options.playlist_id),
                    sql::text("live"),
                    sql::text(timestamp.clone()),
                    sql::text(timestamp),
                ]
            })
            .collect();
        sql::upsert(
            pool,
            "source_groups",
            &[
                sql::column("name", "varchar"),
                sql::column("playlist_id", "bigint"),
                sql::column("type", "varchar"),
                sql::column("created_at", "timestamp"),
                sql::column("updated_at", "timestamp"),
            ],
            &rows,
            &["name", "playlist_id", "type"],
            &["updated_at"],
        )
        .await?;
    }

    if preprocessing {
        return Ok(Outcome::Preprocessed {
            mode: "m3u",
            parse_errors,
        });
    }

    clear_previous_new_flags(pool, options.playlist_id, &options.batch_no, &now()).await?;

    Ok(Outcome::Staged {
        mode: "m3u",
        stage_file,
        live_chunks: chunks,
        max_hit: built.max_hit,
        parse_errors,
    })
}

/// The group lookup, create and update of `processChannelCollection()`.
async fn upsert_group(
    pool: &PgPool,
    options: &Options,
    group_name: &str,
    group_order: &mut Option<i64>,
    now: &str,
) -> Result<(i64, String), M3uFailure> {
    let existing = sqlx::query(
        "select \"id\", \"name\", \"deleted_at\" is not null as \"trashed\" from \"groups\" \
         where (\"name_internal\" = $1 and \"playlist_id\" = $2 and \"user_id\" = $3 and \"custom\" = false and \"type\" = 'live') limit 1",
    )
    .bind(group_name)
    .bind(options.playlist_id)
    .bind(options.user_id)
    .fetch_optional(pool)
    .await?;

    let sort_order = group_order.as_mut().map(|order| {
        let current = *order;
        *order += 1;
        current.to_string()
    });

    match existing {
        None => {
            let id: i64 = sqlx::query_scalar(
                "insert into \"groups\" (\"name\", \"name_internal\", \"playlist_id\", \"user_id\", \"import_batch_no\", \"new\", \"type\", \"sort_order\", \"updated_at\", \"created_at\") \
                 values ($1, $1, $2, $3, $4, true, 'live', coalesce($5::numeric, 9999), $6::timestamp, $6::timestamp) returning \"id\"",
            )
            .bind(group_name)
            .bind(options.playlist_id)
            .bind(options.user_id)
            .bind(&options.batch_no)
            .bind(sort_order)
            .bind(now)
            .fetch_one(pool)
            .await?;
            Ok((id, group_name.to_string()))
        }
        Some(row) => {
            let id: i64 = row.try_get("id")?;
            let name: Option<String> = row.try_get("name")?;
            let trashed: bool = row.try_get("trashed")?;
            sqlx::query(
                "update \"groups\" set \"import_batch_no\" = $2, \"new\" = $3, \"sort_order\" = coalesce($4::numeric, \"sort_order\"), \
                 \"deleted_at\" = null, \"updated_at\" = $5::timestamp where \"id\" = $1",
            )
            .bind(id)
            .bind(&options.batch_no)
            .bind(trashed)
            .bind(sort_order)
            .bind(now)
            .execute(pool)
            .await?;
            Ok((id, name.unwrap_or_default()))
        }
    }
}

/// `clearPreviousNewFlags()`
async fn clear_previous_new_flags(
    pool: &PgPool,
    playlist_id: i64,
    batch_no: &str,
    now: &str,
) -> Result<(), sqlx::Error> {
    super::xtream::clear_previous_new_flags(pool, playlist_id, batch_no, now).await
}
