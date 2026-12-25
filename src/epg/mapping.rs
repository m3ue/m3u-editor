//! EPG mapping: `MapPlaylistChannelsToEpgChunk` for every chunk of 50 channels
//! `MapPlaylistChannelsToEpg` would chain (exact channel id, name and callsign lookups, then
//! `SimilaritySearchService`'s similarity search), with `MapEpgToChannels`' writes. The editor
//! claims the map and counts the channels before, and runs `MapEpgToChannelsComplete` after.
//!
//! The candidate queries are raw SQL, as the PHP matcher's are (`whereRaw`/`selectRaw` with
//! `LIKE ANY` and pg_trgm's `%`), and keep its SQL so Postgres returns rows in the same order:
//! the exact lookups take the first row a query returns.

use std::collections::{HashMap, HashSet};

use laravel::db::{self, Values, col};
use laravel::db::{AssertSqlSafe, Connection, Row};
use laravel::model::update;
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

use crate::models::{Channel, Epg, EpgMap, EpgMapCandidate};
use crate::notifications::Notification;
use crate::playlist::import::sql;
use crate::playlist::import::xtream::wall_clock;
use crate::playlist::sync_reset;
use crate::support::{app_time, json, numbers, pcre::Pattern, plugin_hooks, strings};
use laravel::lang;

/// Channels per chunk job (`MapPlaylistChannelsToEpg::CHUNK_SIZE`).
const CHUNK_SIZE: usize = 50;

const MAX_DATABASE_CANDIDATES: usize = 250;
const MAX_PREFETCH_TERMS: usize = 200;
const MIN_REVIEW_CONFIDENCE: i64 = 40;
const MAX_REVIEW_CANDIDATES: usize = 3;
const PREFERRED_REGION_DISTANCE_BONUS: i64 = 15;
const EMBED_SIM_THRESHOLD: f64 = 0.80;
const MIN_CHANNEL_LENGTH: usize = 3;

const DEFAULT_QUALITY_INDICATORS: &[&str] = &[
    "hd", "fhd", "uhd", "4k", "8k", "sd", "720p", "1080p", "1080i", "2160p", "hdraw", "sdraw", "hevc", "h264", "h265",
];

const BITRATE_VARIANTS: &[&str] = &["hb", "lb"];

const STOP_WORDS: &[&str] = &[
    "tv",
    "channel",
    "network",
    "television",
    "east",
    "west",
    "us",
    "usa",
    "ca",
    "uk",
    "au",
    "de",
    "fr",
    "es",
    "it",
    "nl",
    "pt",
    "be",
    "ch",
    "at",
    "nz",
    "ie",
    "mx",
    "br",
    "in",
    "pk",
    "tr",
    "pl",
    "se",
    "no",
    "dk",
    "fi",
    "ro",
    "hu",
    "gr",
    "il",
    "ae",
    "sa",
    "eg",
    "ng",
    "za",
    "jp",
    "kr",
    "cn",
    "hk",
    "not",
    "24/7",
    "arabic",
    "latino",
    "film",
    "movie",
    "movies",
];

/// The mapping run `MapPlaylistChannelsToEpg` set up.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub epg_id: i64,
    pub map_id: i64,
    pub batch_no: String,
    /// The channels to map, in the order the orchestrator's query returned them.
    pub channel_ids: Vec<i64>,
    /// The map's `settings`.
    #[serde(default)]
    pub settings: Value,
    pub total_channels: i64,
    /// When the mapping was queued (`microtime(true)`), for the map's reset guard.
    #[serde(default)]
    pub queued_at: Option<f64>,
}

/// What the run did, for the editor's completion job.
#[derive(Debug, Default, Serialize)]
pub struct Counts {
    pub mapped: u64,
    /// The map was restarted mid-run: the rest of its chunks were skipped, as the guarded chain's.
    pub reset: bool,
}

/// Every chunk, in order, as the mapping chain runs them.
pub async fn map(options: &Options, timezone: &TimeZone) -> laravel::Result<Counts> {
    let pool = sql::connection()?;
    let mut counts = Counts::default();
    let mut matcher = Matcher::new(&options.settings)?;
    for chunk in options.channel_ids.chunks(CHUNK_SIZE) {
        if let Some(queued_at) = options.queued_at
            && sync_reset::was_reset("EpgMap", options.map_id, queued_at).await?
        {
            counts.reset = true;
            return Ok(counts);
        }
        match chunk_mapping(&pool, options, &mut matcher, chunk, timezone).await? {
            Some(linked) => counts.mapped += linked,
            None => {
                counts.reset = true;
                return Ok(counts);
            }
        }
    }
    Ok(counts)
}

/// What `BuildEpgMapCandidatesJob` reads from its map.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CandidateOptions {
    pub map_id: i64,
    pub epg_id: i64,
    pub user_id: i64,
    pub playlist_id: i64,
    /// The map's `channels`, when set.
    #[serde(default)]
    pub channels: Option<Vec<i64>>,
    /// The map's `group_ids`, when set (and no channels are).
    #[serde(default)]
    pub group_ids: Option<Vec<i64>>,
    #[serde(default)]
    pub settings: Value,
    #[serde(default)]
    pub reasons: Option<Reasons>,
}

impl CandidateOptions {
    /// `RustWorker::buildEpgMapCandidates()`: what the build reads from its map, with the
    /// reasons in the app's locale.
    pub fn for_map(map: &EpgMap) -> Self {
        Self {
            map_id: map.id,
            epg_id: map.epg_id,
            user_id: map.user_id,
            playlist_id: map.playlist_id.unwrap_or_default(),
            channels: map_ids(&map.channels),
            group_ids: map_ids(&map.group_ids),
            settings: map_settings(map),
            reasons: Some(Reasons::translated()),
        }
    }
}

/// A map's hand-picked channels or groups: `$map->channels ?: null`, so an empty list (or the
/// `0` a failed run leaves) is none.
pub fn map_ids(value: &Option<Value>) -> Option<Vec<i64>> {
    match value {
        Some(Value::Array(items)) if !items.is_empty() => Some(items.iter().map(json::int).collect()),
        _ => None,
    }
}

/// `(object) ($map->settings ?? [])`.
pub fn map_settings(map: &EpgMap) -> Value {
    match &map.settings {
        Some(Value::Object(settings)) => Value::Object(settings.clone()),
        _ => Value::Object(serde_json::Map::new()),
    }
}

/// Each channel's automatic match and review candidates against `epg`, with a map's settings:
/// the names cleaned, the EPG's candidates for all their search terms loaded once, then each
/// channel reviewed against them.
async fn reviews(
    pool: &Connection,
    epg: &EpgSource,
    settings: &Value,
    channels: &[Channel],
    reasons: &Reasons,
) -> laravel::Result<Vec<Review>> {
    let mut matcher = Matcher::new(settings)?;
    let mut cleaned = Vec::with_capacity(channels.len());
    for channel in channels {
        let title = matcher.clean_name(channel.title_custom.as_deref().or(channel.title.as_deref()))?;
        let name = matcher.clean_name(channel.name_custom.as_deref().or(channel.name.as_deref()))?;
        cleaned.push((title, name));
    }
    let union_terms = unique(
        cleaned
            .iter()
            .flat_map(|(title, name)| matcher.search_terms(title, name))
            .collect::<Vec<_>>(),
    );
    let candidates = matcher.load_candidates(pool, epg, &union_terms).await?;
    Ok(cleaned
        .iter()
        .map(|(title, name)| matcher.review(epg, &candidates, title, name, reasons))
        .collect())
}

/// `EpgChannelMatcherTool`'s preview: each channel's review against the EPG `epg_id`, with the
/// settings of the user's latest map of that playlist and EPG, as a map run would match them.
/// `None` when the EPG isn't there.
pub(crate) async fn preview(
    epg_id: i64,
    settings: &Value,
    channels: &[Channel],
) -> laravel::Result<Option<Vec<Review>>> {
    let pool = sql::connection()?;
    let Some(epg) = EpgSource::find(&pool, epg_id).await? else {
        return Ok(None);
    };
    Ok(Some(
        reviews(&pool, &epg, settings, channels, &Reasons::translated()).await?,
    ))
}

/// Rows inserted per statement, as `BuildEpgMapCandidatesJob` flushes them.
const CANDIDATE_FLUSH: usize = 200;

/// What the editor sends along with a map run, for its completion.
#[derive(Debug, Clone, Deserialize)]
pub struct MapContext {
    pub epg_id: i64,
    pub map_id: i64,
    pub batch_no: String,
    pub channel_count: i64,
    /// `$start->format('Y-m-d\TH:i:s.uP')`.
    pub start: String,
    pub queued_at: f64,
}

/// `EpgChannelsMapped` then `MapEpgToChannelsComplete`: unless the map was reset since it was
/// queued, the map completes, every playlist showing the EPG's channels drops its cached EPG
/// files, and the EPG's owner is notified.
pub async fn complete(context: &MapContext, mapped: u64, timezone: &TimeZone) -> laravel::Result<()> {
    if sync_reset::was_reset("EpgMap", context.map_id, context.queued_at).await? {
        return Ok(());
    }
    let Some(epg) = Epg::find(context.epg_id).await? else {
        return Ok(());
    };
    let now = app_time::instant();
    let completed_in = crate::support::carbon::parse_iso(&context.start).map_or(0.0, |start| {
        crate::support::carbon::diff_in_seconds(start.timestamp(), now)
    });

    // The map that started this run, by its uuid (`batch_no`)
    let map = match laravel::str::Uuid::parse_str(&context.batch_no) {
        Ok(uuid) => EpgMap::query().filter(col("uuid").eq(uuid)).first().await?,
        Err(_) => None,
    };
    if let Some(map) = &map {
        EpgMap::query()
            .filter(EpgMap::id.eq(map.id))
            .update_values(
                Values::new()
                    .set("status", "completed")
                    .set("errors", None::<String>)
                    .set("sync_time", completed_in)
                    .set("channel_count", context.channel_count)
                    .set("mapped_count", mapped as i64)
                    .set("progress", 100)
                    .set("processing", false)
                    .set("updated_at", app_time::to_second(app_time::wall_clock(now, timezone))),
            )
            .await?;
    }

    clear_epg_playlist_caches(epg.id).await?;

    if let Some(map) = &map {
        plugin_hooks::dispatch(
            "after.epg.map",
            map.user_id,
            serde_json::json!({
                "map_id": map.id,
                "epg_id": epg.id,
                "playlist_id": map.playlist_id,
                "user_id": map.user_id,
                "mapped": mapped,
                "channel_count": context.channel_count,
            }),
            serde_json::json!({"dry_run": false}),
        )
        .await?;
    }

    let map_name = map.map_or_else(|| format!("EPG \"{}\"", epg.name), |map| map.name);
    let Some(user_id) = crate::notifications::existing_user(Some(epg.user_id)).await? else {
        return Ok(());
    };
    Notification::success()
        .title("Completed processing EPG channel mapping")
        .body(format!(
            "\"{map_name}\" completed. Mapped {mapped} of {} channels. Mapping took {} seconds.",
            context.channel_count,
            numbers::float_to_string(numbers::round(completed_in, 2))
        ))
        .send_to(user_id)
        .await
}

/// `MapPlaylistChannelsToEpg::mappingFailed()`: the owner notified and the map failed.
pub async fn fail(context: &MapContext, message: &str, timezone: &TimeZone) -> laravel::Result<()> {
    let Some(epg) = Epg::find(context.epg_id).await? else {
        return Ok(());
    };
    let Some(EpgMap { name, .. }) = EpgMap::find(context.map_id).await? else {
        return Ok(());
    };
    let error = format!("Error processing \"{name}\": {message}");
    if let Some(user_id) = crate::notifications::existing_user(Some(epg.user_id)).await? {
        Notification::danger()
            .title(format!("Error processing \"{name}\""))
            .body("Please view your notifications for details.")
            .broadcast(user_id)
            .await;
        Notification::danger()
            .title(format!("Error processing \"{name}\""))
            .body(error.clone())
            .send_to_database(user_id)
            .await?;
    }
    EpgMap::query()
        .filter(EpgMap::id.eq(context.map_id))
        .update_values(
            Values::new()
                .set("status", "failed")
                // The array cast's `json_encode(0)`
                .set("channels", serde_json::json!(0))
                .set("errors", error)
                .set("progress", 100)
                .set("processing", false)
                .set("updated_at", app_time::to_second(app_time::now(timezone))),
        )
        .await?;
    Ok(())
}

/// `Epg::getAllPlaylists()` with `EpgCacheService::clearPlaylistEpgCacheFile()` for each: the
/// playlists, custom playlists, merged playlists and aliases showing a channel mapped to one
/// of the EPG's channels.
async fn clear_epg_playlist_caches(epg_id: i64) -> laravel::Result<()> {
    let mapped = || {
        db::table("channels")
            .join(
                "epg_channels",
                col("epg_channels.id").eq(col("channels.epg_channel_id")),
            )
            .filter(col("epg_channels.epg_id").eq(epg_id))
    };
    let playlists: Vec<i64> = mapped()
        .filter(col("channels.playlist_id").is_not_null())
        .distinct()
        .pluck("channels.playlist_id")
        .await?;
    let mut customs: Vec<i64> = mapped()
        .filter(col("channels.custom_playlist_id").is_not_null())
        .distinct()
        .pluck("channels.custom_playlist_id")
        .await?;
    // Aliases follow custom playlists through the pivot only (`getPlaylistAliases()`)
    let curated: Vec<i64> = mapped()
        .join(
            "channel_custom_playlist",
            col("channel_custom_playlist.channel_id").eq(col("channels.id")),
        )
        .distinct()
        .pluck("channel_custom_playlist.custom_playlist_id")
        .await?;
    customs.extend(curated.iter().copied());
    customs.sort_unstable();
    customs.dedup();
    let merged: Vec<i64> = mapped()
        .join(
            "merged_playlist_playlist",
            col("merged_playlist_playlist.playlist_id").eq(col("channels.playlist_id")),
        )
        .distinct()
        .pluck("merged_playlist_playlist.merged_playlist_id")
        .await?;
    let mut aliases: Vec<i64> = Vec::new();
    for (column, ids) in [
        ("playlist_id", &playlists),
        ("custom_playlist_id", &curated),
        ("merged_playlist_id", &merged),
    ] {
        if !ids.is_empty() {
            aliases.extend(
                db::table("playlist_aliases")
                    .filter(col(column).is_in(ids.iter().copied()))
                    .pluck::<i64>("id")
                    .await?,
            );
        }
    }
    aliases.sort_unstable();
    aliases.dedup();
    crate::playlist::output::epg::bulk_delete_cache_files(&[
        ("playlists", &playlists),
        ("custom_playlists", &customs),
        ("merged_playlists", &merged),
        ("playlist_aliases", &aliases),
    ])
    .await
}

/// `BuildEpgMapCandidatesJob::completed()`: the review marked ready, and its owner notified
/// of the candidates it holds.
pub async fn candidates_built(map_id: i64, timezone: &TimeZone) -> laravel::Result<()> {
    let Some(map) = EpgMap::find(map_id).await? else {
        return Ok(());
    };
    let now = app_time::to_second(app_time::now(timezone));
    EpgMap::query()
        .filter(EpgMap::id.eq(map_id))
        .update_values(
            Values::new()
                .set("candidates_building", false)
                .set("candidates_built_at", now)
                .set("candidates_progress", 100)
                .set("updated_at", now),
        )
        .await?;
    let count = EpgMapCandidate::query()
        .filter(EpgMapCandidate::epg_map_id.eq(map_id))
        .count()
        .await?;
    let Some(user_id) = crate::notifications::existing_user(Some(map.user_id)).await? else {
        return Ok(());
    };
    Notification::success()
        .title(lang::get!("Candidate review ready"))
        .body(lang::choice!(
            count as i64,
            ":count candidate built.",
            ":count candidates built."
        ))
        .send_to(user_id)
        .await
}

/// `BuildEpgMapCandidatesJob::build()`: the map's review candidates for its unmapped channels,
/// replacing the previous ones. The number of channels reviewed.
pub async fn build_candidates(options: &CandidateOptions, timezone: &TimeZone) -> laravel::Result<u64> {
    let pool = sql::connection()?;
    let Some(epg) = EpgSource::find(&pool, options.epg_id).await? else {
        return Ok(0);
    };
    let mut query = Channel::query().filter(
        Channel::user_id.eq(options.user_id)
            & Channel::playlist_id.eq(options.playlist_id)
            & Channel::is_vod.eq(false)
            & laravel::db::col("epg_map_enabled").eq(true)
            & Channel::epg_channel_id.is_null()
            & Channel::is_aio_failover_clone.eq(false),
    );
    let channel_filter = options.channels.as_ref().filter(|ids| !ids.is_empty());
    if let Some(ids) = channel_filter {
        // One bound array, not a parameter per id: a Select all can name a whole provider's
        // channels, past PostgreSQL's 65,535 parameters (raw, as the builder binds lists per item).
        // Cast once, in an InitPlan: as `= ANY(...)` the text array can be cast again for every
        // row scanned, and as `IN (SELECT unnest(...))` a table a vacuum counted as empty is
        // planned as a nested loop over every pair
        let ids = crate::playlist::import::sql::int_array(ids);
        query = query.filter(db::raw!("channels.id = ANY(ARRAY(SELECT unnest({ids}::bigint[])))"));
    } else if let Some(groups) = options.group_ids.as_ref().filter(|ids| !ids.is_empty()) {
        query = query.filter(Channel::group_id.is_in(groups.iter().copied()));
    }
    let channels = query.order_by(Channel::name.asc()).get().await?;

    // Clear any prior run, so the review never shows stale rows during the build
    EpgMapCandidate::query()
        .filter(EpgMapCandidate::epg_map_id.eq(options.map_id))
        .delete()
        .await?;
    if channels.is_empty() {
        return Ok(0);
    }

    let reasons = options.reasons.clone().unwrap_or_default();
    let reviews = reviews(&pool, &epg, &options.settings, &channels, &reasons).await?;

    let total = channels.len();
    let mut rows = Vec::new();
    for (processed, (channel, review)) in channels.iter().zip(reviews).enumerate() {
        let top = review.candidates.first();
        let alternatives = if top.is_some() && review.candidates.len() > 1 {
            Some(json::json_encode_ascii(&review.candidates[1..].to_vec()))
        } else {
            None
        };
        // The query builder's insert, as `$map->candidates()->insert()`: `alternatives` is a
        // plain `json` column, bound as PHP's `json_encode()` text and cast
        let stamp = wall_clock(app_time::instant(), timezone);
        rows.push(
            Values::new()
                .set("epg_map_id", options.map_id)
                .set("channel_id", channel.id)
                .set("epg_channel_id", top.map(|top| top.epg_channel_id))
                .set("original_name", review.original_name)
                .set("normalized_name", review.normalized_name)
                .set("top_confidence", top.map_or(0, |top| top.confidence))
                .set("top_reason", top.map(|top| top.reason.clone()).unwrap_or_default())
                .set(
                    "top_matched_value",
                    top.map(|top| top.matched_value.clone()).unwrap_or_default(),
                )
                .set(
                    "top_normalized_value",
                    top.map(|top| top.normalized_value.clone()).unwrap_or_default(),
                )
                .set("is_exact", top.is_some_and(|top| top.confidence == 100))
                .set("automatic_match", review.automatic_match.is_some())
                .set(
                    "alternatives",
                    match alternatives {
                        Some(encoded) => laravel::db::raw!("{encoded}::json"),
                        None => laravel::db::raw!("null"),
                    },
                )
                .set("status", "pending")
                .set("applied_at", laravel::db::raw!("null"))
                .set("created_at", laravel::db::raw!("{stamp}::timestamp"))
                .set("updated_at", laravel::db::raw!("{stamp}::timestamp")),
        );

        // Flush every 200 rows with the progress, for the review page's poll
        if rows.len() >= CANDIDATE_FLUSH {
            laravel::db::table("epg_map_candidates")
                .insert(std::mem::take(&mut rows))
                .await?;
            let progress = numbers::round((processed + 1) as f64 / total as f64 * 100.0, 1);
            pool.query("update \"epg_maps\" set \"candidates_progress\" = $1, \"updated_at\" = $2::timestamp where \"id\" = $3")
                .bind(progress)
                .bind(wall_clock(app_time::instant(), timezone))
                .bind(options.map_id)
                .statement()
                .await?;
        }
    }
    if !rows.is_empty() {
        laravel::db::table("epg_map_candidates").insert(rows).await?;
    }
    Ok(total as u64)
}

/// The EPG the map matches against: the EPGs it searches (a merged EPG's sources by
/// priority) and its preferred region.
struct EpgSource {
    matchable_ids: Vec<i64>,
    preferred_local: Option<String>,
}

impl EpgSource {
    async fn find(pool: &Connection, id: i64) -> laravel::Result<Option<Self>> {
        let row = pool
            .query("select \"is_merged\", \"preferred_local\" from \"epgs\" where \"id\" = $1")
            .bind(id)
            .select_one()
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let is_merged: Option<bool> = row.try_get("is_merged")?;
        // `matchableEpgIds()`: a merged EPG's sources in `sort_order`
        let matchable_ids = if is_merged.unwrap_or(false) {
            pool.query(
                "select \"epgs\".\"id\" from \"epgs\" inner join \"merged_epg_epg\" on \"epgs\".\"id\" = \"merged_epg_epg\".\"epg_id\" \
                 where \"merged_epg_epg\".\"merged_epg_id\" = $1 order by \"merged_epg_epg\".\"sort_order\" asc",
            )
            .bind(id)
            .select()
            .await?
            .iter()
            .map(|row| row.try_get::<i64>(0))
            .collect::<laravel::Result<_>>()?
        } else {
            vec![id]
        };
        Ok(Some(Self {
            matchable_ids,
            preferred_local: row.try_get("preferred_local")?,
        }))
    }

    /// `matchableChannels()`: the `where epg_id in (...)` (from `$1` on) and, for several
    /// sources, its `order by` the sources' priority.
    fn matchable(&self, query: &mut Query, select: &str, conditions: &str) -> String {
        let placeholders: Vec<String> = self.matchable_ids.iter().map(|id| query.bind(Bind::Int(*id))).collect();
        let mut text = format!(
            "select {select} from \"epg_channels\" where \"epg_id\" in ({}) {conditions}",
            placeholders.join(", ")
        );
        if self.matchable_ids.len() > 1 {
            let cases: Vec<String> = self
                .matchable_ids
                .iter()
                .enumerate()
                .map(|(index, id)| {
                    let id = query.bind(Bind::Int(*id));
                    let index = query.bind(Bind::Int(index as i64));
                    format!("WHEN {id} THEN {index}")
                })
                .collect();
            text.push_str(&format!(" order by CASE epg_id {} END", cases.join(" ")));
        }
        text
    }

    fn priority(&self, epg_id: i64) -> i64 {
        self.matchable_ids
            .iter()
            .position(|id| *id == epg_id)
            .map_or(i64::MAX, |position| position as i64)
    }
}

/// A query's text and its bindings, numbered as they are added.
struct Query {
    binds: Vec<Bind>,
}

enum Bind {
    Int(i64),
    Text(String),
}

impl Query {
    fn new() -> Self {
        Self { binds: Vec::new() }
    }

    /// The placeholder for a new binding.
    fn bind(&mut self, value: Bind) -> String {
        self.binds.push(value);
        format!("${}", self.binds.len())
    }

    async fn fetch(self, pool: &Connection, text: String) -> laravel::Result<Vec<Row>> {
        let mut query = pool.query(AssertSqlSafe(text));
        for bind in self.binds {
            query = match bind {
                Bind::Int(value) => query.bind(value),
                Bind::Text(value) => query.bind(value),
            };
        }
        query.select().await
    }
}

/// An `epg_channels` row as the matcher reads it.
#[derive(Debug, Clone)]
struct Candidate {
    id: i64,
    channel_id: Option<String>,
    name: Option<String>,
    display_name: Option<String>,
    additional_display_names: Vec<Value>,
    epg_id: i64,
    channel_id_lower: Option<String>,
    name_lower: Option<String>,
    display_name_lower: Option<String>,
}

impl Candidate {
    fn from_row(row: &Row, lowered: bool, full: bool) -> laravel::Result<Self> {
        let additional: Option<String> = if full {
            row.try_get("additional_display_names")?
        } else {
            None
        };
        let additional_display_names = additional
            .and_then(|json| serde_json::from_str::<Value>(&json).ok())
            .and_then(|value| match value {
                Value::Array(items) => Some(items),
                _ => None,
            })
            .unwrap_or_default();
        Ok(Self {
            id: row.try_get("id")?,
            channel_id: row.try_get("channel_id")?,
            name: row.try_get("name")?,
            display_name: row.try_get("display_name")?,
            additional_display_names,
            epg_id: if full { row.try_get("epg_id")? } else { 0 },
            channel_id_lower: if lowered {
                row.try_get("channel_id_lower")?
            } else {
                None
            },
            name_lower: if lowered { row.try_get("name_lower")? } else { None },
            display_name_lower: if lowered {
                row.try_get("display_name_lower")?
            } else {
                None
            },
        })
    }

    /// `searchableText()`: the lowercased fields the LIKE conditions search.
    fn searchable_text(&self) -> String {
        let mut parts = vec![
            self.channel_id.clone().unwrap_or_default(),
            self.name.clone().unwrap_or_default(),
            self.display_name.clone().unwrap_or_default(),
        ];
        parts.extend(self.additional_display_names.iter().map(json::to_string));
        parts.join("\n").to_lowercase()
    }
}

/// A channel of the chunk, prepared for the lookups.
struct Prepared {
    channel: Channel,
    name: String,
    title: String,
    terms: Vec<String>,
    callsign: Option<String>,
}

/// A channel linked to an EPG channel: `mappedChannelRow()`.
struct Mapped {
    id: i64,
    title: Option<String>,
    name: Option<String>,
    group_internal: Option<String>,
    user_id: Option<i64>,
    playlist_id: Option<i64>,
    source_id: Option<String>,
    is_vod: bool,
    epg_channel_id: i64,
    logo_type: Option<String>,
}

/// `MapPlaylistChannelsToEpgChunk::handle()` and the chunk's `MapEpgToChannels` writes. The
/// number of channels it linked, or none when the map was restarted before it could write.
async fn chunk_mapping(
    pool: &Connection,
    options: &Options,
    matcher: &mut Matcher,
    ids: &[i64],
    timezone: &TimeZone,
) -> laravel::Result<Option<u64>> {
    let Some(epg) = EpgSource::find(pool, options.epg_id).await? else {
        tracing::error!("EPG not found: {}", options.epg_id);
        return Ok(Some(0));
    };
    let map_progress: Option<f64> = pool
        .query("select \"progress\" from \"epg_maps\" where \"id\" = $1")
        .bind(options.map_id)
        .select_one()
        .await?
        .map(|row| row.try_get::<f64>(0))
        .transpose()?;
    let Some(map_progress) = map_progress else {
        tracing::error!("EPG Map not found for ID: {}", options.map_id);
        return Ok(Some(0));
    };

    let settings = &options.settings;
    let setting = |name: &str| settings.get(name).is_some_and(json::truthy);
    let skip_missing = setting("skip_missing");
    let set_epg_icon = setting("set_epg_icon");
    let prioritize_name_match = setting("prioritize_name_match");

    // `Channel::whereIn('id', ...)->cursor()`: no order, failover clones left out
    let channels = Channel::query()
        .filter(Channel::id.is_in(ids.iter().copied()) & Channel::is_aio_failover_clone.eq(false))
        .get()
        .await?;

    let callsign_pattern =
        Pattern::compile(r"/\(([KWCkwc][A-Z]{2,3}(?:-(?:DT|LD|CD|HD|TV)\d?)?)\)/i").map_err(laravel::Error::msg)?;
    let mut prepared = Vec::new();
    for channel in channels {
        let stream_id = matcher.clean_name(channel.stream_id_custom.as_deref().or(channel.stream_id.as_deref()))?;
        if skip_missing && strings::falsy(&stream_id) {
            continue;
        }
        let name = matcher.clean_name(channel.name_custom.as_deref().or(channel.name.as_deref()))?;
        let title = matcher.clean_name(channel.title_custom.as_deref().or(channel.title.as_deref()))?;

        // The callsign from the original name: "US: CBS 13 (KOVR) STOCKTON HD" -> "KOVR"
        let original_title = sanitize(strings::trim(
            channel
                .title_custom
                .as_deref()
                .or(channel.title.as_deref())
                .unwrap_or(""),
        ));
        let original_name = sanitize(strings::trim(
            channel.name_custom.as_deref().or(channel.name.as_deref()).unwrap_or(""),
        ));
        let callsign = callsign_pattern
            .first_group(if strings::falsy(&original_title) {
                &original_name
            } else {
                &original_title
            })
            .map(|callsign| callsign.to_ascii_uppercase().to_lowercase());

        let terms = [&stream_id, &name, &title]
            .into_iter()
            .map(|value| strings::trim(value).to_lowercase())
            .filter(|term| !strings::falsy(term))
            .collect();
        prepared.push(Prepared {
            channel,
            name,
            title,
            terms,
            callsign,
        });
    }

    let all_terms = unique(prepared.iter().flat_map(|entry| entry.terms.iter().cloned()));
    let callsigns = unique(prepared.iter().filter_map(|entry| entry.callsign.clone()));
    let exact = exact_candidates(pool, &epg, &all_terms, &callsigns).await?;

    let mut mapped = Vec::new();
    let mut pending = Vec::new();
    for entry in prepared {
        let terms = &entry.terms;
        let in_terms = |value: &Option<String>| value.as_ref().is_some_and(|value| terms.contains(value));
        let by_channel_id = || exact.channel_id.iter().find(|row| in_terms(&row.channel_id_lower));
        let by_name = || {
            exact
                .name
                .iter()
                .find(|row| in_terms(&row.name_lower) || in_terms(&row.display_name_lower))
        };
        let mut found = if prioritize_name_match {
            by_name().or_else(by_channel_id)
        } else {
            by_channel_id().or_else(by_name)
        };

        // The callsign, alone or with a digital suffix ("KOVR-DT")
        if found.is_none()
            && let Some(callsign) = &entry.callsign
        {
            let prefix = format!("{callsign}-");
            found = exact.callsign.iter().find(|row| {
                [&row.channel_id_lower, &row.name_lower, &row.display_name_lower]
                    .into_iter()
                    .any(|value| {
                        value.as_deref() == Some(callsign.as_str())
                            || value.as_deref().unwrap_or("").starts_with(&prefix)
                    })
            });
        }

        match found {
            Some(row) => mapped.push(mapped_row(&entry.channel, row.id, set_epg_icon)),
            None => {
                let fallback = if strings::falsy(&entry.title) {
                    &entry.name
                } else {
                    &entry.title
                };
                if strings::trim(fallback).len() >= 3 {
                    pending.push(entry);
                }
            }
        }
    }

    // The similarity search, against one candidate pool for the whole chunk
    if !pending.is_empty() {
        let union_terms = unique(
            pending
                .iter()
                .flat_map(|entry| matcher.search_terms(&entry.title, &entry.name)),
        );
        let pool_index = matcher.load_candidates(pool, &epg, &union_terms).await?;
        for entry in &pending {
            if let Some(id) = matcher.find_match(&epg, &pool_index, &entry.title, &entry.name) {
                mapped.push(mapped_row(&entry.channel, id, set_epg_icon));
            }
        }
    }

    let linked = mapped.len() as u64;
    // The map's row locked while the chunk writes, and the reset checked again under it: Restart
    // Now records its reset before it claims the row, so a restart either waits for a write
    // already under way or the write sees it and stops, never landing after the new run (#1924)
    db::transaction(async |_| {
        EpgMap::query()
            .filter(EpgMap::id.eq(options.map_id))
            .lock_for_update()
            .first()
            .await?;
        if let Some(queued_at) = options.queued_at
            && sync_reset::was_reset("EpgMap", options.map_id, queued_at).await?
        {
            return Ok(None);
        }
        write_links(pool, mapped, timezone).await?;

        // Progress: 95 points across the run's channels, capped at 99
        if options.total_channels > 0 {
            let increment = (ids.len() as f64 / options.total_channels as f64) * 95.0;
            let progress = (map_progress + increment).min(99.0);
            if progress != map_progress {
                pool.query(
                    "update \"epg_maps\" set \"progress\" = $1, \"updated_at\" = $2::timestamp where \"id\" = $3",
                )
                .bind(progress)
                .bind(wall_clock(app_time::instant(), timezone))
                .bind(options.map_id)
                .statement()
                .await?;
            }
        }
        Ok(Some(linked))
    })
    .await
}

/// `mappedChannelRow()`.
fn mapped_row(channel: &Channel, epg_channel_id: i64, set_epg_icon: bool) -> Mapped {
    Mapped {
        id: channel.id,
        title: channel.title.as_deref().map(sanitize),
        name: channel.name.as_deref().map(sanitize),
        group_internal: channel.group_internal.as_deref().map(sanitize),
        user_id: channel.user_id,
        playlist_id: channel.playlist_id,
        source_id: channel.source_id.clone(),
        is_vod: channel.is_vod.unwrap_or(false),
        epg_channel_id,
        logo_type: if set_epg_icon {
            Some("epg".to_string())
        } else {
            channel.logo_type.clone()
        },
    }
}

/// The rows each kind of exact lookup could match (`exactMatchCandidates()`), in the order the
/// database returns them.
struct ExactCandidates {
    channel_id: Vec<Candidate>,
    name: Vec<Candidate>,
    callsign: Vec<Candidate>,
}

async fn exact_candidates(
    pool: &Connection,
    epg: &EpgSource,
    terms: &[String],
    callsigns: &[String],
) -> laravel::Result<ExactCandidates> {
    const SELECT: &str = "\"id\", \"channel_id\", \"name\", \"display_name\", LOWER(channel_id) AS channel_id_lower, \
                          LOWER(name) AS name_lower, LOWER(display_name) AS display_name_lower";
    let rows = |rows: Vec<Row>| -> laravel::Result<Vec<Candidate>> {
        rows.iter().map(|row| Candidate::from_row(row, true, false)).collect()
    };
    let in_list = |query: &mut Query| -> String {
        terms
            .iter()
            .map(|term| query.bind(Bind::Text(term.clone())))
            .collect::<Vec<_>>()
            .join(", ")
    };

    let channel_id = if terms.is_empty() {
        Vec::new()
    } else {
        let mut query = Query::new();
        let head = epg.matchable(&mut query, SELECT, "");
        let empty = query.bind(Bind::Text(String::new()));
        let list = in_list(&mut query);
        let text = insert_conditions(
            head,
            &format!("and \"channel_id\" != {empty} and LOWER(channel_id) in ({list})"),
        );
        rows(query.fetch(pool, text).await?)?
    };

    let name = if terms.is_empty() {
        Vec::new()
    } else {
        let mut query = Query::new();
        let head = epg.matchable(&mut query, SELECT, "");
        let names = in_list(&mut query);
        let display_names = in_list(&mut query);
        let conditions = format!("and (LOWER(name) in ({names}) or LOWER(display_name) in ({display_names}))");
        rows(query.fetch(pool, insert_conditions(head, &conditions)).await?)?
    };

    let callsign = if callsigns.is_empty() {
        Vec::new()
    } else {
        let mut query = Query::new();
        let head = epg.matchable(&mut query, SELECT, "");
        let mut parts = Vec::new();
        for callsign in callsigns {
            for column in ["channel_id", "name", "display_name"] {
                let exact = query.bind(Bind::Text(callsign.clone()));
                let prefix = query.bind(Bind::Text(format!("{callsign}-%")));
                parts.push(format!("LOWER({column}) = {exact} or LOWER({column}) LIKE {prefix}"));
            }
        }
        let conditions = format!("and ({})", parts.join(" or "));
        rows(query.fetch(pool, insert_conditions(head, &conditions)).await?)?
    };

    Ok(ExactCandidates {
        channel_id,
        name,
        callsign,
    })
}

/// Put extra `and ...` conditions after `matchable()`'s `where`, before its `order by`.
fn insert_conditions(head: String, conditions: &str) -> String {
    match head.find(" order by CASE") {
        Some(at) => format!("{} {conditions}{}", head[..at].trim_end(), &head[at..]),
        None => format!("{} {conditions}", head.trim_end()),
    }
}

/// Links each matched channel as `MapEpgToChannels` does: custom channels (no source id or
/// playlist) by id, grouped by the values they get; the others with one upsert on
/// `(source_id, playlist_id, is_vod)`.
async fn write_links(pool: &Connection, mapped: Vec<Mapped>, timezone: &TimeZone) -> laravel::Result<()> {
    if mapped.is_empty() {
        return Ok(());
    }
    let now = app_time::now(timezone);
    let stamp = wall_clock(app_time::instant(), timezone);
    let blank = |value: &Option<String>| value.as_deref().is_none_or(|value| value.trim().is_empty());
    let (custom, imported): (Vec<Mapped>, Vec<Mapped>) = mapped
        .into_iter()
        .partition(|row| blank(&row.source_id) || row.playlist_id.is_none());

    // `updateById()`: one UPDATE per (epg_channel_id, logo_type), through the model's scope
    type Group = ((i64, Option<String>), Vec<i64>);
    let mut groups: Vec<Group> = Vec::new();
    for row in custom {
        let key = (row.epg_channel_id, row.logo_type.clone());
        match groups.iter_mut().find(|(group, _)| *group == key) {
            Some((_, ids)) => {
                if !ids.contains(&row.id) {
                    ids.push(row.id);
                }
            }
            None => groups.push((key, vec![row.id])),
        }
    }
    for ((epg_channel_id, logo_type), ids) in groups {
        update!(Channel::query().filter(Channel::id.is_in(ids) & Channel::is_aio_failover_clone.eq(false)) {
            epg_channel_id: Some(epg_channel_id),
            logo_type: logo_type,
            updated_at: Some(now),
        })
        .await?;
    }

    // `Channel::upsert()` of the rows, deduplicated by source id, playlist and VOD flag. Raw SQL
    // to insert the columns Eloquent's upsert does (the payload's, sorted, plus timestamps).
    let mut seen = HashSet::new();
    let rows: Vec<Mapped> = imported
        .into_iter()
        .filter(|row| {
            seen.insert(format!(
                "{}|{}|{}",
                row.source_id.as_deref().unwrap_or(""),
                row.playlist_id.map(|id| id.to_string()).unwrap_or_default(),
                i32::from(row.is_vod)
            ))
        })
        .collect();
    if rows.is_empty() {
        return Ok(());
    }
    let mut query = String::from(
        "insert into \"channels\" (\"created_at\", \"epg_channel_id\", \"group_internal\", \"is_vod\", \"logo_type\", \"name\", \
         \"playlist_id\", \"source_id\", \"title\", \"updated_at\", \"user_id\") values ",
    );
    let mut values = Vec::new();
    let mut index = 0;
    let mut next = || {
        index += 1;
        format!("${index}")
    };
    for _ in &rows {
        let row: Vec<String> = (0..11)
            .map(|column| match column {
                // created_at, updated_at
                0 | 9 => format!("{}::timestamp", next()),
                _ => next(),
            })
            .collect();
        values.push(format!("({})", row.join(", ")));
    }
    query.push_str(&values.join(", "));
    query.push_str(
        " on conflict (\"source_id\", \"playlist_id\", \"is_vod\") do update set \"epg_channel_id\" = \"excluded\".\"epg_channel_id\", \
         \"logo_type\" = \"excluded\".\"logo_type\", \"updated_at\" = \"excluded\".\"updated_at\"",
    );
    let mut statement = pool.query(AssertSqlSafe(query));
    for row in rows {
        statement = statement
            .bind(stamp.clone())
            .bind(row.epg_channel_id)
            .bind(row.group_internal)
            .bind(row.is_vod)
            .bind(row.logo_type)
            .bind(row.name)
            .bind(row.playlist_id)
            .bind(row.source_id)
            .bind(row.title)
            .bind(stamp.clone())
            .bind(row.user_id);
    }
    statement.statement().await?;
    Ok(())
}

/// The prefetched candidates of a chunk and what narrowing them needs
/// (`loadEpgCandidates()` and `prefetchIndex()`).
struct CandidatePool {
    candidates: Vec<Candidate>,
    texts: Vec<String>,
    /// Per candidate position, the search terms Postgres' trigram match found it by.
    trigram_terms: HashMap<usize, HashSet<String>>,
}

/// `SimilaritySearchService` with a map's settings.
struct Matcher {
    remove_quality_indicators: bool,
    quality_indicators: Vec<String>,
    similarity_threshold: i64,
    fuzzy_max_distance: i64,
    exact_match_distance: i64,
    trigram_matching_enabled: bool,
    trigram_available: Option<bool>,
    exclude_prefixes: Vec<String>,
    exclude_patterns: Option<Vec<Pattern>>,
    normalized: HashMap<String, String>,
    brackets: Pattern,
    non_word: Pattern,
    whitespace: Pattern,
    control: Pattern,
}

/// An int setting (`int` parameters coerce numeric strings).
fn int_setting(settings: &Value, name: &str, default: i64) -> i64 {
    match settings.get(name) {
        None | Some(Value::Null) => default,
        Some(Value::Number(number)) => number.as_i64().unwrap_or_else(|| number.as_f64().unwrap_or(0.0) as i64),
        Some(Value::String(value)) => numbers::int(value),
        Some(Value::Bool(value)) => i64::from(*value),
        Some(_) => default,
    }
}

impl Matcher {
    /// `matcherOptionsFromSettings()` and the map's `exclude_prefixes`.
    fn new(settings: &Value) -> laravel::Result<Self> {
        let quality = settings
            .get("quality_indicators")
            .filter(|value| json::truthy(value))
            .and_then(Value::as_array)
            .map(|items| items.iter().map(|item| json::to_string(item).to_lowercase()).collect())
            .unwrap_or_else(|| {
                DEFAULT_QUALITY_INDICATORS
                    .iter()
                    .map(|item| (*item).to_string())
                    .collect()
            });
        let exclude_prefixes: Vec<String> = settings
            .get("exclude_prefixes")
            .and_then(Value::as_array)
            .map(|items| items.iter().map(json::to_string).collect())
            .unwrap_or_default();
        // An invalid pattern fails the chunk, as preg_replace()'s warning does
        let exclude_patterns = if settings.get("use_regex").is_some_and(json::truthy) {
            Some(
                exclude_prefixes
                    .iter()
                    .map(|pattern| Pattern::from_user_input(pattern, "u"))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|error| laravel::Error::msg(format!("preg_replace(): {error}")))?,
            )
        } else {
            None
        };
        let compile = |pattern: &str| Pattern::compile(pattern).map_err(laravel::Error::msg);
        Ok(Self {
            remove_quality_indicators: settings.get("remove_quality_indicators").is_some_and(json::truthy),
            quality_indicators: quality,
            similarity_threshold: int_setting(settings, "similarity_threshold", 70),
            fuzzy_max_distance: int_setting(settings, "fuzzy_max_distance", 25),
            exact_match_distance: int_setting(settings, "exact_match_distance", 8),
            trigram_matching_enabled: settings.get("trigram_matching_enabled").is_some_and(json::truthy),
            trigram_available: None,
            exclude_prefixes,
            exclude_patterns,
            normalized: HashMap::new(),
            brackets: compile(r"/\[.*?\]|\(.*?\)/u")?,
            non_word: compile(r"/[^\p{L}\p{N}\s]/u")?,
            whitespace: compile(r"/\s+/u")?,
            control: compile(r"/[\x00-\x08\x0B\x0C\x0E-\x1F\x7F]/u")?,
        })
    }

    /// `cleanNameForMatching()`: the map's prefixes (or patterns) removed.
    fn clean_name(&self, value: Option<&str>) -> laravel::Result<String> {
        let mut value = strings::trim(&self.sanitize(value.unwrap_or(""))).to_string();
        match &self.exclude_patterns {
            Some(patterns) => {
                for pattern in patterns {
                    if let Some(replaced) = pattern.replace_all(&value, "") {
                        value = replaced;
                    }
                }
            }
            None => {
                for prefix in &self.exclude_prefixes {
                    if let Some(rest) = value.strip_prefix(prefix.as_str()) {
                        value = rest.to_string();
                    }
                }
            }
        }
        Ok(strings::trim(&value).to_string())
    }

    fn sanitize(&self, value: &str) -> String {
        self.control.replace_all(value, "").unwrap_or_default()
    }

    /// `searchTermsFor()` with the cleaned title and name.
    fn search_terms(&mut self, title: &str, name: &str) -> Vec<String> {
        let title = self.sanitize(title);
        let name = self.sanitize(name);
        let fallback = strings::trim(if strings::falsy(&title) { &name } else { &title }).to_string();
        let normalized = self.normalize(Some(&fallback));
        search_terms_for_normalized(&normalized)
    }

    /// `normalizeChannelName()`.
    fn normalize(&mut self, name: Option<&str>) -> String {
        let Some(name) = name.filter(|name| !strings::falsy(name)) else {
            return String::new();
        };
        if let Some(normalized) = self.normalized.get(name) {
            return normalized.clone();
        }
        let mut value: String = name.nfkc().collect::<String>().to_lowercase();
        value = self.brackets.replace_all(&value, "").unwrap_or_default();
        value = self.non_word.replace_all(&value, "").unwrap_or_default();
        value = self.whitespace.replace_all(&value, " ").unwrap_or_default();
        let tokens: Vec<&str> = value
            .split(' ')
            .filter(|token| !token.is_empty())
            .filter(|token| !STOP_WORDS.contains(token))
            .filter(|token| {
                !self.remove_quality_indicators || !self.quality_indicators.iter().any(|quality| quality == token)
            })
            .collect();
        let normalized = strings::trim(&tokens.join(" ")).to_string();
        if self.normalized.len() >= 50_000 {
            self.normalized.clear();
        }
        self.normalized.insert(name.to_string(), normalized.clone());
        normalized
    }

    async fn trigram_active(&mut self, pool: &Connection) -> laravel::Result<bool> {
        if !self.trigram_matching_enabled {
            return Ok(false);
        }
        if self.trigram_available.is_none() {
            let installed = pool
                .query("select exists(select * from \"pg_extension\" where \"extname\" = 'pg_trgm')")
                .scalar::<bool>()
                .await?
                .unwrap_or(false);
            self.trigram_available = Some(installed);
        }
        Ok(self.trigram_available == Some(true))
    }

    /// `loadEpgCandidates()`: every matchable row a term finds, 200 terms per query.
    async fn load_candidates(
        &mut self,
        pool: &Connection,
        epg: &EpgSource,
        terms: &[String],
    ) -> laravel::Result<CandidatePool> {
        const SELECT: &str = "\"id\", \"channel_id\", \"name\", \"display_name\", \"additional_display_names\"::text as \"additional_display_names\", \"epg_id\"";
        let terms: Vec<String> = unique(
            terms
                .iter()
                .filter(|term| term.chars().count() >= MIN_CHANNEL_LENGTH)
                .cloned(),
        );

        let mut candidates: Vec<Candidate> = Vec::new();
        let mut positions: HashMap<i64, usize> = HashMap::new();
        let mut trigram_by_id: HashMap<i64, HashSet<String>> = HashMap::new();
        if terms.is_empty() {
            let mut query = Query::new();
            let text = epg.matchable(&mut query, SELECT, "");
            for row in query.fetch(pool, text).await? {
                candidates.push(Candidate::from_row(&row, false, true)?);
            }
        } else {
            let trigram = self.trigram_active(pool).await?;
            for batch in terms.chunks(MAX_PREFETCH_TERMS) {
                let mut query = Query::new();
                let select = if trigram {
                    let array = query.bind(Bind::Text(postgres_text_array(batch.iter().map(String::as_str))));
                    format!(
                        "{SELECT}, ARRAY(SELECT term.ordinal FROM unnest(CAST({array} AS text[])) WITH ORDINALITY AS term(word, ordinal) \
                         WHERE LOWER(channel_id) % term.word OR LOWER(name) % term.word OR LOWER(display_name) % term.word)::text AS trigram_positions"
                    )
                } else {
                    SELECT.to_string()
                };
                let head = epg.matchable(&mut query, &select, "");
                let patterns = query.bind(Bind::Text(postgres_text_array(
                    batch
                        .iter()
                        .map(|term| format!("%{}%", addcslashes(term, &['\\', '%', '_'])))
                        .collect::<Vec<_>>()
                        .iter()
                        .map(String::as_str),
                )));
                let mut conditions = format!(
                    "and (LOWER(channel_id) LIKE ANY (CAST({patterns} AS text[])) or LOWER(name) LIKE ANY (CAST({patterns} AS text[])) \
                     or LOWER(display_name) LIKE ANY (CAST({patterns} AS text[])) or (additional_display_names IS NOT NULL AND EXISTS \
                     (SELECT 1 FROM jsonb_array_elements_text(additional_display_names) AS elem WHERE LOWER(elem) LIKE ANY (CAST({patterns} AS text[]))))"
                );
                if trigram {
                    let words = query.bind(Bind::Text(postgres_text_array(
                        batch
                            .iter()
                            .map(|term| term.to_lowercase())
                            .collect::<Vec<_>>()
                            .iter()
                            .map(String::as_str),
                    )));
                    conditions.push_str(&format!(
                        " or LOWER(channel_id) % ANY (CAST({words} AS text[])) or LOWER(name) % ANY (CAST({words} AS text[])) \
                         or LOWER(display_name) % ANY (CAST({words} AS text[]))"
                    ));
                }
                conditions.push(')');
                for row in query.fetch(pool, insert_conditions(head, &conditions)).await? {
                    let candidate = Candidate::from_row(&row, false, true)?;
                    let id = candidate.id;
                    if let std::collections::hash_map::Entry::Vacant(entry) = positions.entry(id) {
                        entry.insert(candidates.len());
                        candidates.push(candidate);
                    }
                    if trigram {
                        let found: Option<String> = row.try_get("trigram_positions")?;
                        for position in found.unwrap_or_default().trim_matches(['{', '}']).split(',') {
                            if let Ok(position) = position.parse::<usize>()
                                && position >= 1
                                && let Some(term) = batch.get(position - 1)
                            {
                                trigram_by_id.entry(id).or_default().insert(term.clone());
                            }
                        }
                    }
                }
            }
        }

        let candidates = dedupe_by_priority(epg, candidates);
        let texts = candidates.iter().map(Candidate::searchable_text).collect();
        let trigram_terms = candidates
            .iter()
            .enumerate()
            .filter_map(|(position, candidate)| trigram_by_id.remove(&candidate.id).map(|terms| (position, terms)))
            .collect();
        Ok(CandidatePool {
            candidates,
            texts,
            trigram_terms,
        })
    }

    /// `findEpgChannelCandidates()`'s automatic match against a prefetched pool: its id.
    fn find_match(&mut self, epg: &EpgSource, pool: &CandidatePool, title: &str, name: &str) -> Option<i64> {
        self.review(epg, pool, title, name, &Reasons::default()).automatic_match
    }

    /// `findEpgChannelCandidates()` against a prefetched pool: the automatic match and the top
    /// review candidates.
    pub(crate) fn review(
        &mut self,
        epg: &EpgSource,
        pool: &CandidatePool,
        title: &str,
        name: &str,
        reasons: &Reasons,
    ) -> Review {
        let title = self.sanitize(title);
        let name = self.sanitize(name);
        let fallback = strings::trim(if strings::falsy(&title) { &name } else { &title }).to_string();
        let normalized_channel = self.normalize(Some(&fallback));
        let mut review = Review {
            original_name: fallback,
            normalized_name: normalized_channel.clone(),
            automatic_match: None,
            candidates: Vec::new(),
        };
        let terms = search_terms_for_normalized(&normalized_channel);
        if terms.is_empty() {
            return review;
        }

        // `candidatesMatchingTerms()`: the rows the channel's own terms find, capped by rank
        let mut counts: HashMap<usize, i64> = HashMap::new();
        for term in &terms {
            for (position, text) in pool.texts.iter().enumerate() {
                let hit = (!term.is_empty() && text.contains(term.as_str()))
                    || pool
                        .trigram_terms
                        .get(&position)
                        .is_some_and(|found| found.contains(term));
                if hit {
                    *counts.entry(position).or_default() += 1;
                }
            }
        }
        // Scoring orders its own results, so the order here only decides which survive the cap
        let mut matched: Vec<(usize, i64)> = counts.into_iter().collect();
        if matched.len() > MAX_DATABASE_CANDIDATES {
            matched.sort_by(|(first, first_count), (second, second_count)| {
                let rank = |position: usize, count: i64| {
                    let candidate = &pool.candidates[position];
                    (epg.priority(candidate.epg_id), -count, candidate.id)
                };
                rank(*first, *first_count).cmp(&rank(*second, *second_count))
            });
            matched.truncate(MAX_DATABASE_CANDIDATES);
        }

        let region = epg
            .preferred_local
            .as_deref()
            .filter(|region| !strings::falsy(region))
            .map(str::to_lowercase);
        let mut scored: Vec<(Comparison, &Candidate)> = Vec::new();
        for (position, _) in matched {
            let candidate = &pool.candidates[position];
            let mut values: Vec<(&'static str, Option<String>)> = vec![
                ("channel ID", candidate.channel_id.clone()),
                ("name", candidate.name.clone()),
                ("display name", candidate.display_name.clone()),
            ];
            values.extend(
                candidate
                    .additional_display_names
                    .iter()
                    .map(|value| ("alternate display name", value.as_str().map(str::to_string))),
            );

            let mut best: Option<Comparison> = None;
            for (field, value) in values {
                if let Some(comparison) = self.compare(&normalized_channel, value.as_deref(), field)
                    && best.as_ref().is_none_or(|best| comparison.confidence > best.confidence)
                {
                    best = Some(comparison);
                }
            }
            let Some(mut best) = best.filter(|best| best.confidence >= MIN_REVIEW_CONFIDENCE) else {
                continue;
            };
            let in_region = region.as_ref().is_some_and(|region| {
                format!(
                    "{} {}",
                    candidate.channel_id.as_deref().unwrap_or(""),
                    candidate.name.as_deref().unwrap_or("")
                )
                .to_lowercase()
                .contains(region.as_str())
            });
            if in_region {
                best.distance = (best.distance - PREFERRED_REGION_DISTANCE_BONUS).max(0);
                best.confidence = (best.confidence + 5).min(100);
                best.preferred_region = true;
            }
            scored.push((best, candidate));
        }
        scored.sort_by(|(first, first_candidate), (second, second_candidate)| {
            second
                .confidence
                .cmp(&first.confidence)
                .then(first_candidate.id.cmp(&second_candidate.id))
        });

        if let Some((top, candidate)) = scored.first() {
            let meets_distance = top.distance < self.exact_match_distance
                && top.levenshtein_confidence >= self.similarity_threshold.max(60);
            let meets_words = top.distance >= self.exact_match_distance
                && top.distance < self.fuzzy_max_distance
                && top.word_similarity >= EMBED_SIM_THRESHOLD;
            let guards = top.is_exact || self.agrees_with_any_name(&normalized_channel, candidate);
            if (top.is_exact || meets_distance || meets_words) && guards {
                review.automatic_match = Some(candidate.id);
            }
        }
        review.candidates = scored
            .iter()
            .take(MAX_REVIEW_CANDIDATES)
            .map(|(comparison, candidate)| ReviewCandidate {
                epg_channel_id: candidate.id,
                display_name: [&candidate.display_name, &candidate.name, &candidate.channel_id]
                    .into_iter()
                    .find(|value| value.as_deref().is_some_and(|value| !strings::falsy(value)))
                    .cloned()
                    .unwrap_or_else(|| candidate.channel_id.clone()),
                matched_value: comparison.matched_value.clone(),
                normalized_value: comparison.normalized_value.clone(),
                confidence: comparison.confidence,
                reason: reasons.text(comparison.reason, comparison.field, comparison.preferred_region),
            })
            .collect();
        review
    }

    /// `compareNormalizedValues()`.
    fn compare(&mut self, normalized_channel: &str, value: Option<&str>, field: &'static str) -> Option<Comparison> {
        let value = value.filter(|value| !strings::trim(value).is_empty())?;
        let normalized_candidate = self.normalize(Some(value));
        if normalized_candidate.is_empty() {
            return None;
        }
        let compact_channel = normalized_channel.replace(' ', "");
        let compact_candidate = normalized_candidate.replace(' ', "");
        let distance = levenshtein(normalized_channel.as_bytes(), normalized_candidate.as_bytes()) as i64;
        let max_length = normalized_channel
            .chars()
            .count()
            .max(normalized_candidate.chars().count());
        let levenshtein_confidence = if max_length > 0 {
            (((1.0 - (distance as f64 / max_length as f64)) * 100.0).round() as i64).max(0)
        } else {
            0
        };
        let word_similarity = cosine_similarity(normalized_channel, &normalized_candidate);
        let is_exact = compact_channel == compact_candidate;
        let mut confidence = levenshtein_confidence;
        let mut reason = "similar";
        if is_exact {
            confidence = 100;
            reason = "exact";
        } else if word_similarity >= EMBED_SIM_THRESHOLD {
            confidence = confidence.max((word_similarity * 100.0).round() as i64);
            reason = "words";
        } else if compact_channel.len().min(compact_candidate.len()) >= 4
            && (compact_channel.contains(&compact_candidate) || compact_candidate.contains(&compact_channel))
        {
            confidence = confidence.max(80);
            reason = "containment";
        }
        Some(Comparison {
            matched_value: value.to_string(),
            normalized_value: normalized_candidate,
            reason,
            field,
            preferred_region: false,
            confidence,
            distance,
            levenshtein_confidence,
            word_similarity,
            is_exact,
        })
    }

    /// `agreesWithAnyName()`.
    fn agrees_with_any_name(&mut self, normalized_channel: &str, candidate: &Candidate) -> bool {
        let mut names: Vec<Option<String>> = [candidate.name.clone(), candidate.display_name.clone()]
            .into_iter()
            .filter(|name| name.as_deref().is_some_and(|name| !strings::falsy(name)))
            .collect();
        names.extend(
            candidate
                .additional_display_names
                .iter()
                .filter(|value| json::truthy(value))
                .map(|value| Some(json::to_string(value))),
        );
        if names.is_empty() {
            names.push(candidate.channel_id.clone());
        }
        for name in names {
            let normalized = self.normalize(name.as_deref());
            if !self.names_conflict(normalized_channel, &normalized) {
                return true;
            }
        }
        false
    }

    /// `namesConflict()`.
    fn names_conflict(&self, normalized_channel: &str, normalized_candidate: &str) -> bool {
        let ignored = |token: &&str| {
            DEFAULT_QUALITY_INDICATORS.contains(token)
                || BITRATE_VARIANTS.contains(token)
                || self.quality_indicators.iter().any(|quality| quality == token)
        };
        let channel_tokens: Vec<&str> = normalized_channel.split(' ').filter(|token| !ignored(token)).collect();
        let candidate_tokens: Vec<&str> = normalized_candidate
            .split(' ')
            .filter(|token| !ignored(token))
            .collect();
        if numbers_in(&channel_tokens) != numbers_in(&candidate_tokens) {
            return true;
        }

        let channel_words: Vec<String> = channel_tokens.iter().map(|token| singular(token)).collect();
        let candidate_words: Vec<String> = candidate_tokens.iter().map(|token| singular(token)).collect();
        let channel_only: Vec<&String> = channel_words
            .iter()
            .filter(|word| !candidate_words.contains(word))
            .collect();
        let candidate_only: Vec<&String> = candidate_words
            .iter()
            .filter(|word| !channel_words.contains(word))
            .collect();
        if channel_only.is_empty() || candidate_only.is_empty() {
            return false;
        }
        for channel_token in &channel_only {
            for candidate_token in &candidate_only {
                let longest = channel_token.chars().count().max(candidate_token.chars().count());
                if levenshtein(channel_token.as_bytes(), candidate_token.as_bytes()) <= longest / 4 {
                    return false;
                }
            }
        }
        true
    }
}

/// One candidate field's comparison with the channel.
#[derive(Debug, Clone)]
struct Comparison {
    matched_value: String,
    normalized_value: String,
    /// `exact`, `words`, `containment` or `similar`.
    reason: &'static str,
    field: &'static str,
    preferred_region: bool,
    confidence: i64,
    distance: i64,
    levenshtein_confidence: i64,
    word_similarity: f64,
    is_exact: bool,
}

/// A channel's automatic match and its top review candidates (`findEpgChannelCandidates()`).
pub(crate) struct Review {
    pub original_name: String,
    pub normalized_name: String,
    pub automatic_match: Option<i64>,
    pub candidates: Vec<ReviewCandidate>,
}

/// A review candidate, as the editor stores it (in this key order).
#[derive(Debug, Clone, Serialize)]
pub(crate) struct ReviewCandidate {
    pub epg_channel_id: i64,
    pub display_name: Option<String>,
    pub matched_value: String,
    pub normalized_value: String,
    pub confidence: i64,
    pub reason: String,
}

/// The review reasons' texts (`comparisonReason()`), translated by the editor with `:field`
/// left in.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reasons {
    pub exact: String,
    pub words: String,
    pub containment: String,
    pub similar: String,
    pub preferred_region: String,
}

impl Default for Reasons {
    fn default() -> Self {
        Self {
            exact: "Exact normalized :field".into(),
            words: "Same normalized words via :field".into(),
            containment: "Strong normalized containment via :field".into(),
            similar: "Similar normalized :field".into(),
            preferred_region: "; preferred region".into(),
        }
    }
}

impl Reasons {
    /// The reasons in the app's locale.
    pub fn translated() -> Self {
        Self {
            exact: lang::get!("Exact normalized :field"),
            words: lang::get!("Same normalized words via :field"),
            containment: lang::get!("Strong normalized containment via :field"),
            similar: lang::get!("Similar normalized :field"),
            preferred_region: lang::get!("; preferred region"),
        }
    }

    fn text(&self, reason: &str, field: &str, preferred_region: bool) -> String {
        let template = match reason {
            "exact" => &self.exact,
            "words" => &self.words,
            "containment" => &self.containment,
            _ => &self.similar,
        };
        // The translator's replacements: `:field`, `:Field` and `:FIELD`
        let mut capitalized = field.to_string();
        if let Some(first) = capitalized.get(..1) {
            capitalized = format!("{}{}", first.to_uppercase(), &field[1..]);
        }
        let text = template
            .replace(":FIELD", &field.to_uppercase())
            .replace(":Field", &capitalized)
            .replace(":field", field);
        if preferred_region {
            format!("{text}{}", self.preferred_region)
        } else {
            text
        }
    }
}

/// `searchTermsForNormalizedName()`: up to 4 of the longest words (3+ characters).
fn search_terms_for_normalized(normalized: &str) -> Vec<String> {
    if strings::falsy(normalized) || normalized.chars().count() < MIN_CHANNEL_LENGTH {
        return Vec::new();
    }
    let mut terms: Vec<&str> = normalized
        .split(' ')
        .filter(|term| term.chars().count() >= MIN_CHANNEL_LENGTH)
        .collect();
    // A stable sort, as PHP 8's
    terms.sort_by_key(|term| std::cmp::Reverse(term.chars().count()));
    terms.into_iter().take(4).map(str::to_string).collect()
}

/// `dedupeByPriority()`: for several sources, each channel id (or name) kept from the
/// highest-priority source only.
fn dedupe_by_priority(epg: &EpgSource, mut candidates: Vec<Candidate>) -> Vec<Candidate> {
    if epg.matchable_ids.len() <= 1 {
        return candidates;
    }
    candidates.sort_by_key(|candidate| epg.priority(candidate.epg_id));
    let mut seen = HashSet::new();
    candidates
        .into_iter()
        .filter(|candidate| {
            let key = match candidate.channel_id.as_deref() {
                Some(id) if !strings::falsy(id) => id.to_string(),
                _ => candidate.name.clone().unwrap_or_default(),
            };
            seen.insert(key)
        })
        .collect()
}

/// `postgresTextArray()`: a text[] literal, each value quoted and escaped.
fn postgres_text_array<'a>(values: impl IntoIterator<Item = &'a str>) -> String {
    let quoted: Vec<String> = values
        .into_iter()
        .map(|value| format!("\"{}\"", addcslashes(value, &['"', '\\'])))
        .collect();
    format!("{{{}}}", quoted.join(","))
}

/// `addcslashes()` for a set of characters.
fn addcslashes(value: &str, characters: &[char]) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        if characters.contains(&character) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// `mb_convert_encoding($value, 'UTF-8', 'UTF-8')` then the control characters removed (the
/// strings are valid UTF-8 already).
fn sanitize(value: &str) -> String {
    value
        .chars()
        .filter(|character| !matches!(*character as u32, 0x00..=0x08 | 0x0B | 0x0C | 0x0E..=0x1F | 0x7F))
        .collect()
}

/// Values in first-seen order without repeats (`->unique()->values()`).
fn unique(values: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    values.into_iter().filter(|value| seen.insert(value.clone())).collect()
}

/// PHP's `levenshtein()`: over bytes, each edit costing 1.
fn levenshtein(first: &[u8], second: &[u8]) -> usize {
    if first.is_empty() {
        return second.len();
    }
    if second.is_empty() {
        return first.len();
    }
    let mut previous: Vec<usize> = (0..=second.len()).collect();
    let mut current = vec![0; second.len() + 1];
    for (i, a) in first.iter().enumerate() {
        current[0] = i + 1;
        for (j, b) in second.iter().enumerate() {
            let substitution = previous[j] + usize::from(a != b);
            current[j + 1] = substitution.min(previous[j + 1] + 1).min(current[j] + 1);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[second.len()]
}

/// `cosineSimilarity(textToVector(a), textToVector(b))`: word counts of the space-split texts.
fn cosine_similarity(first: &str, second: &str) -> f64 {
    let vector = |text: &str| {
        let mut counts: Vec<(String, i64)> = Vec::new();
        for word in text.split(' ') {
            match counts.iter_mut().find(|(seen, _)| seen == word) {
                Some((_, count)) => *count += 1,
                None => counts.push((word.to_string(), 1)),
            }
        }
        counts
    };
    let (first, second) = (vector(first), vector(second));
    let mut dot = 0i64;
    let mut magnitude_first = 0i64;
    for (word, count) in &first {
        let other = second
            .iter()
            .find(|(seen, _)| seen == word)
            .map_or(0, |(_, count)| *count);
        dot += count * other;
        magnitude_first += count * count;
    }
    let magnitude_second: i64 = second.iter().map(|(_, count)| count * count).sum();
    if magnitude_first == 0 || magnitude_second == 0 {
        return 0.0;
    }
    dot as f64 / ((magnitude_first as f64).sqrt() * (magnitude_second as f64).sqrt())
}

/// `singular()`: a rough English singular for words longer than 3 characters.
fn singular(word: &str) -> String {
    if word.chars().count() <= 3 {
        return word.to_string();
    }
    if let Some(stem) = word.strip_suffix("ies") {
        return format!("{stem}y");
    }
    if word.ends_with('s') && !word.ends_with("ss") {
        let mut chars = word.chars();
        chars.next_back();
        return chars.as_str().to_string();
    }
    word.to_string()
}

/// `numbersIn()`: every run of ASCII digits, without leading zeros, sorted.
fn numbers_in(tokens: &[&str]) -> Vec<String> {
    let joined = tokens.join(" ");
    let mut numbers = Vec::new();
    let mut current = String::new();
    for character in joined.chars().chain(std::iter::once(' ')) {
        if character.is_ascii_digit() {
            current.push(character);
        } else if !current.is_empty() {
            let trimmed = current.trim_start_matches('0');
            numbers.push(if trimmed.is_empty() {
                "0".to_string()
            } else {
                trimmed.to_string()
            });
            current.clear();
        }
    }
    numbers.sort();
    numbers
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matcher() -> Matcher {
        Matcher::new(&serde_json::json!({})).unwrap()
    }

    #[test]
    fn normalizes_like_the_php_matcher() {
        let mut matcher = matcher();
        assert_eq!(matcher.normalize(Some("US: CNN HD (East) [backup]")), "cnn hd");
        // NFKC folds fullwidth letters but not small capitals; PHP's results for these inputs
        assert_eq!(matcher.normalize(Some("ＨＤ Sports ʀᴀᴡ")), "hd sports ʀᴀᴡ");
        assert_eq!(matcher.normalize(Some("Ⅻ Ｃhannel ½ ﬁve")), "xii 12 five");
        assert_eq!(matcher.normalize(Some("Ελληνικά ΣΟΣ")), "ελληνικά σος");
        assert_eq!(matcher.normalize(Some("0")), "");
        let mut without_quality = Matcher::new(&serde_json::json!({"remove_quality_indicators": true})).unwrap();
        assert_eq!(without_quality.normalize(Some("UK: Sky Sports 1 FHD")), "sky sports 1");
        // An empty custom list (what an emptied tags input saves) means the defaults
        let mut empty_list =
            Matcher::new(&serde_json::json!({"remove_quality_indicators": true, "quality_indicators": []})).unwrap();
        assert_eq!(empty_list.normalize(Some("Sports Central HD")), "sports central");
    }

    #[test]
    fn levenshtein_counts_bytes_like_php() {
        assert_eq!(levenshtein(b"kitten", b"sitting"), 3);
        assert_eq!(levenshtein("é".as_bytes(), b"e"), 2);
    }

    #[test]
    fn names_conflict_on_numbers_and_unpaired_words() {
        let matcher = matcher();
        assert!(matcher.names_conflict("tsn 42", "tsn 12"));
        assert!(matcher.names_conflict("mls 18", "tsn 18"));
        assert!(!matcher.names_conflict("radio dallas cowboys", "dallas cowboys"));
        assert!(!matcher.names_conflict("sports mysteries", "sport mystery"));
        assert_eq!(numbers_in(&["a007", "10", "9"]), vec!["10", "7", "9"]);
    }

    #[test]
    fn search_terms_take_the_longest_words() {
        assert_eq!(
            search_terms_for_normalized("the discovery science hd news extra"),
            vec!["discovery", "science", "extra", "news"]
        );
        // As PHP computes it: 2 / (sqrt(2) * sqrt(2))
        assert_eq!(cosine_similarity("a b", "a b"), 2.0 / (2f64.sqrt() * 2f64.sqrt()));
    }
}
