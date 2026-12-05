//! Locally cached copies of movies and episodes as playback finds them
//! (`CachedContentFile::findServableFor()`, `isPlayable()` and `markPlayed()`).

use std::path::PathBuf;

use laravel::db::sqlx::Row as _;
use laravel::time::tz::TimeZone;

use super::source::{StreamChannel, StreamEpisode};
use crate::playlist::output::channels::Sql;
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
            let mut sql = Sql::default();
            sql.push("select tmdb_id::text as tmdb_id, tvdb_id::text as tvdb_id from channels where id = ")
                .int(channel.id());
            let rows = sql.fetch_all().await?;
            let (tmdb, tvdb) = match rows.first() {
                Some(row) => (int_text(row.try_get("tmdb_id")?), int_text(row.try_get("tvdb_id")?)),
                None => (None, None),
            };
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
                Some(series_id) => {
                    let mut sql = Sql::default();
                    sql.push("select tmdb_id::text as tmdb_id, tvdb_id::text as tvdb_id from series where id = ")
                        .int(series_id);
                    match sql.fetch_all().await?.first() {
                        Some(found) => (int_text(found.try_get("tmdb_id")?), int_text(found.try_get("tvdb_id")?)),
                        None => (None, None),
                    }
                }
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

/// `findServableFor()` when its file is on disk (`isPlayable()`).
pub async fn find_playable(item: Item<'_>) -> laravel::Result<Option<Servable>> {
    let Some((morph, id, playlist_id, fingerprint)) = identity(&item).await? else {
        return Ok(None);
    };
    let mut sql = Sql::default();
    sql.push("select id, uuid::text as uuid, disk, file_path, status, last_played_at from cached_content_files where status = ")
        .text("completed")
        .push(" and ((cacheable_type = ")
        .text(morph)
        .push(" and cacheable_id = ")
        .int(id)
        .push(") or (content_fingerprint = ")
        .text(fingerprint)
        .push(" and playlist_id in (select id from playlists where share_cache_across_playlists = ")
        .bool(true)
        .push(" and id != ")
        .int(playlist_id)
        .push(" and user_id = (select user_id from playlists where id = ")
        .int(playlist_id)
        .push(")))) order by CASE WHEN cacheable_type = ")
        .text(morph)
        .push(" AND cacheable_id = ")
        .int(id)
        .push(" THEN 0 ELSE 1 END limit 1");
    let rows = sql.fetch_all().await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let file_path: Option<String> = row.try_get("file_path")?;
    let Some(file_path) = file_path.filter(|path| !path.is_empty() && path != "0") else {
        return Ok(None);
    };
    let disk: Option<String> = row.try_get("disk")?;
    let Some(root) = disk_root(disk.as_deref().filter(|disk| !disk.is_empty()).unwrap_or("cache")) else {
        return Ok(None);
    };
    if !root.join(&file_path).exists() {
        return Ok(None);
    }
    Ok(Some(Servable {
        id: row.try_get("id")?,
        uuid: row.try_get::<Option<String>, _>("uuid")?.unwrap_or_default(),
        last_played_at: crate::playlist::output::channels::wall_clock(row, "last_played_at")?,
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
        let stamp = now.strftime("%Y-%m-%d %H:%M:%S").to_string();
        let mut sql = Sql::default();
        sql.push("update cached_content_files set last_played_at = ")
            .text(stamp.clone())
            .push("::timestamp, updated_at = ")
            .text(stamp)
            .push("::timestamp where id = ")
            .int(self.id);
        sql.fetch_all().await?;
        Ok(())
    }
}
