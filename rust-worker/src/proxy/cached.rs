//! Locally cached copies of movies and episodes as playback finds them
//! (`CachedContentFile::findServableFor()`, `isPlayable()` and `markPlayed()`).

use std::path::PathBuf;

use laravel::db::{self, Values, col};
use laravel::time::tz::TimeZone;

use super::source::{StreamChannel, StreamEpisode};
use crate::support::{app_time, numbers};

/// `CachedContentDispatchService::isEnabled()`.
pub fn is_enabled(settings: &crate::support::settings::GeneralSettings) -> bool {
    let configured = std::env::var("CACHED_CONTENT_ENABLED")
        .ok()
        .is_none_or(|value| !matches!(value.trim().to_lowercase().as_str(), "false" | "(false)"));
    configured && settings.bool("enable_cache", false)
}

/// What a cached copy is found for.
pub enum Item<'a> {
    Channel(&'a StreamChannel),
    Episode(&'a StreamEpisode),
}

/// A playable cached copy.
pub struct Servable {
    pub id: i64,
    pub uuid: String,
    last_played_at: Option<laravel::time::Timestamp>,
}

/// `(string) (int) $value` of a text id column, `None` when null.
fn int_text(value: Option<String>) -> Option<String> {
    value.map(|value| numbers::int(&value).to_string())
}

/// `fingerprintFor()`.
fn fingerprint(
    content_type: &str,
    tmdb: Option<String>,
    tvdb: Option<String>,
    season: Option<i32>,
    episode: Option<i32>,
    local: Option<String>,
) -> String {
    let tmdb = tmdb.unwrap_or_default();
    let tvdb = tvdb.unwrap_or_default();
    let season = season.map(|season| season.to_string()).unwrap_or_default();
    let episode = episode.map(|episode| episode.to_string()).unwrap_or_default();
    let base = format!("{content_type}:{tmdb}:{tvdb}:{season}:{episode}:");
    match local.filter(|local| !local.is_empty()) {
        Some(local) if tmdb.is_empty() && tvdb.is_empty() => format!("{base}:{local}"),
        _ => base,
    }
}

/// The item's morph type, id, playlist and `cacheFingerprint()`.
async fn identity(item: &Item<'_>) -> laravel::Result<Option<(&'static str, i64, i64, String)>> {
    match item {
        Item::Channel(channel) => {
            let Some(playlist_id) = channel.row.playlist_id.filter(|id| *id != 0) else {
                return Ok(None);
            };
            let (tmdb, tvdb) = external_ids("channels", channel.id()).await?;
            let local = (tmdb.as_deref().unwrap_or("").is_empty() && tvdb.as_deref().unwrap_or("").is_empty())
                .then(|| format!("ch{}", channel.id()));
            Ok(Some((
                "channel",
                channel.id(),
                playlist_id,
                fingerprint("movie", tmdb, tvdb, None, None, local),
            )))
        }
        Item::Episode(episode) => {
            let row = &episode.row;
            if row.playlist_id == 0 {
                return Ok(None);
            }
            let (series_tmdb, series_tvdb) = match row.series_id {
                Some(series_id) => external_ids("series", series_id).await?,
                None => (None, None),
            };
            let tmdb = series_tmdb.or(row.tmdb_id.map(|id| id.to_string()));
            let has_external = tmdb.as_deref().is_some_and(|id| !id.is_empty())
                || series_tvdb.as_deref().is_some_and(|id| !id.is_empty());
            let local = (!has_external).then(|| format!("ep{}", row.id));
            Ok(Some((
                "episode",
                row.id,
                row.playlist_id,
                fingerprint("episode", tmdb, series_tvdb, row.season, row.episode_num, local),
            )))
        }
    }
}

/// A channel's or series' TMDB and TVDB ids, as `(string) (int)` of the text columns.
async fn external_ids(table: &str, id: i64) -> laravel::Result<(Option<String>, Option<String>)> {
    let ids = db::table(table)
        .select(["tmdb_id", "tvdb_id"])
        .filter(col("id").eq(id))
        .first::<(Option<String>, Option<String>)>()
        .await?;
    Ok(ids.map_or((None, None), |(tmdb, tvdb)| (int_text(tmdb), int_text(tvdb))))
}

/// A cached file as `findServableFor()` reads it. `last_played_at` is the editor's wall clock.
#[derive(db::FromRow)]
struct CachedFile {
    id: i64,
    uuid: Option<laravel::str::Uuid>,
    disk: Option<String>,
    file_path: Option<String>,
    last_played_at: Option<laravel::time::Timestamp>,
}

/// `findServableFor()` when its file is on disk (`isPlayable()`).
pub async fn find_playable(item: Item<'_>) -> laravel::Result<Option<Servable>> {
    let Some((morph, id, playlist_id, fingerprint)) = identity(&item).await? else {
        return Ok(None);
    };
    let owner = db::table("playlists")
        .select(["user_id"])
        .filter(col("id").eq(playlist_id));
    let sharing = db::table("playlists")
        .select(["id"])
        .filter(col("share_cache_across_playlists").eq(true) & col("id").ne(playlist_id) & col("user_id").eq(owner));
    let found = db::table("cached_content_files")
        .select(["id", "uuid", "disk", "file_path", "status", "last_played_at"])
        .filter(col("status").eq("completed"))
        .filter(
            (col("cacheable_type").eq(morph) & col("cacheable_id").eq(id))
                | (col("content_fingerprint").eq(fingerprint) & col("playlist_id").is_in(sharing)),
        )
        // The editor's `orderByRaw()`: the item's own file first
        .order_by(db::raw!(
            "CASE WHEN cacheable_type = {morph} AND cacheable_id = {id} THEN 0 ELSE 1 END"
        ))
        .first::<CachedFile>()
        .await?;
    let Some(row) = found else {
        return Ok(None);
    };
    let Some(file_path) = row.file_path.filter(|path| !path.is_empty() && path != "0") else {
        return Ok(None);
    };
    let Some(root) = disk_root(row.disk.as_deref().filter(|disk| !disk.is_empty()).unwrap_or("cache")) else {
        return Ok(None);
    };
    if !root.join(&file_path).exists() {
        return Ok(None);
    }
    Ok(Some(Servable {
        id: row.id,
        uuid: row.uuid.map(|uuid| uuid.to_string()).unwrap_or_default(),
        last_played_at: row.last_played_at,
    }))
}

/// A Laravel disk's root.
pub(crate) fn disk_root(disk: &str) -> Option<PathBuf> {
    match disk {
        "cache" => Some(
            std::env::var("CACHE_STORAGE_PATH")
                .ok()
                .filter(|path| !path.is_empty())
                .map_or_else(|| crate::support::storage::local_disk().join("cache"), PathBuf::from),
        ),
        "local" => Some(crate::support::storage::local_disk()),
        _ => None,
    }
}

impl Servable {
    /// `markPlayed()`: at most once an hour.
    pub async fn mark_played(&self, timezone: &TimeZone) -> laravel::Result<()> {
        let now = app_time::now(timezone);
        if let Some(last) = self.last_played_at
            && last.as_second() > now.as_second() - 3600
        {
            return Ok(());
        }
        // `forceFill()->saveQuietly()` also touches `updated_at`
        let stamp = app_time::to_second(now).to_zoned_datetime(TimeZone::UTC).datetime();
        db::table("cached_content_files")
            .filter(col("id").eq(self.id))
            .update(Values::new().set("last_played_at", stamp).set("updated_at", stamp))
            .await?;
        Ok(())
    }
}
