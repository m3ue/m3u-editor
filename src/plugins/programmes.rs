//! A guide's cached programmes, to read and change (`ctx.epgs.programmes` and
//! `updateProgrammes`, `EpgCacheEnrichmentService`): pages of the finished programme store, and
//! changes to a few of a programme's fields.
//!
//! Each programme comes with a hash of what was read. A change sends it back, and none of a call's
//! changes are made when one of its programmes is no longer what the plugin read. Rebuilding the
//! guide drops the changes, so a plugin makes them again on `epg.cache.generated`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use laravel::db::{self, col};
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::host::{Answer, Host};
use crate::epg::cache::episode::{self, EpisodeNumber};
use crate::epg::cache::programme::{Image, Programme, Url};
use crate::epg::store::{self, CachedEpg};
use crate::models::Epg;
use crate::support::{php_url, storage};

const MAX_PAGE: u64 = 500;
const MAX_PATCHES: usize = 500;
const MAX_TEXT: usize = 10_000;
const MAX_ITEMS: usize = 100;
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

const TEXT_FIELDS: &[&str] = &["title", "subtitle", "desc", "category", "episode_num", "rating", "icon"];
const BOOLEAN_FIELDS: &[&str] = &["new", "previously_shown", "premiere"];

struct Patch {
    id: i64,
    hash: String,
    changes: Map<String, Value>,
}

/// What a row held when it was read: its channel and times too, as a rebuild gives another
/// programme its id.
fn row_hash(channel_id: &str, start_ts: i64, stop_ts: Option<i64>, data: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(json!([channel_id, start_ts, stop_ts]).to_string().as_bytes());
    digest.update(data.as_bytes());
    hex::encode(digest.finalize())
}

fn bounded(text: &str) -> bool {
    text.chars().count() <= MAX_TEXT
}

fn http_url(text: &str) -> bool {
    let lower = text.get(..8).unwrap_or(text).to_ascii_lowercase();
    bounded(text) && (lower.starts_with("http://") || lower.starts_with("https://")) && php_url::is_valid(text)
}

/// A changed field as the guide's parser would have stored it, or nothing when it couldn't have.
fn checked_field(field: &str, value: &Value) -> Option<Value> {
    if TEXT_FIELDS.contains(&field) {
        let text = value.as_str()?;
        return (bounded(text) && (field != "icon" || text.is_empty() || http_url(text))).then(|| value.clone());
    }
    if BOOLEAN_FIELDS.contains(&field) {
        return value.is_boolean().then(|| value.clone());
    }
    match field {
        "production_year" => (value.is_null() || value.as_i64().is_some()).then(|| value.clone()),
        "episode_nums" => {
            let numbers: Vec<EpisodeNumber> = serde_json::from_value(value.clone()).ok()?;
            let numbers: Vec<EpisodeNumber> = numbers
                .iter()
                .map(|number| {
                    let system = number.system.as_deref();
                    (bounded(&number.value) && system.is_none_or(bounded))
                        .then(|| episode::normalize(system, &number.value))
                        .flatten()
                })
                .collect::<Option<_>>()?;
            (numbers.len() <= MAX_ITEMS).then(|| json!(numbers))
        }
        "urls" => {
            let urls: Vec<Url> = serde_json::from_value(value.clone()).ok()?;
            (urls.len() <= MAX_ITEMS && urls.iter().all(|url| bounded(&url.system) && http_url(&url.value)))
                .then(|| json!(urls))
        }
        "images" => {
            let images: Vec<Image> = serde_json::from_value(value.clone()).ok()?;
            (images.len() <= MAX_ITEMS
                && images
                    .iter()
                    .all(|image| http_url(&image.url) && bounded(&image.kind) && bounded(&image.orient)))
            .then(|| json!(images))
        }
        _ => None,
    }
}

fn patches(args: &Value) -> Result<Vec<Patch>, String> {
    let given = args
        .get("patches")
        .and_then(Value::as_array)
        .ok_or("epgs.updateProgrammes needs a list of changes.")?;
    if given.len() > MAX_PATCHES {
        return Err(format!("Up to {MAX_PATCHES} programmes can be changed at once."));
    }
    let mut seen = std::collections::HashSet::new();
    given
        .iter()
        .enumerate()
        .map(|(index, patch)| {
            let invalid = |field: &str| format!("Programme change {index} has an invalid [{field}].");
            let id = patch["id"]
                .as_i64()
                .filter(|id| *id > 0 && seen.insert(*id))
                .ok_or_else(|| invalid("id"))?;
            let hash = patch["hash"].as_str().ok_or_else(|| invalid("hash"))?.to_owned();
            let changes = patch["changes"]
                .as_object()
                .filter(|changes| !changes.is_empty())
                .ok_or_else(|| invalid("changes"))?
                .iter()
                .map(|(field, value)| {
                    checked_field(field, value)
                        .map(|value| (field.clone(), value))
                        .ok_or_else(|| invalid(field))
                })
                .collect::<Result<_, _>>()?;
            Ok(Patch { id, hash, changes })
        })
        .collect()
}

/// A store another connection has locked is `busy`, and one a rebuild took away `unavailable`.
fn status_or(error: rusqlite::Error) -> Answer {
    match error.sqlite_error_code() {
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => Ok(json!({"status": "busy"})),
        Some(ErrorCode::CannotOpen) => Ok(json!({"status": "unavailable"})),
        _ => Err(format!("The guide's programmes couldn't be used: {error}")),
    }
}

fn open(path: &Path, writes: bool) -> rusqlite::Result<Connection> {
    let access = if writes {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let connection = Connection::open_with_flags(path, access | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    connection.busy_timeout(BUSY_TIMEOUT)?;
    if writes {
        // A journal file would outlive a rebuild swapping the store under it, and be replayed
        // into the new one
        connection.pragma_update(None, "journal_mode", "MEMORY")?;
    }
    Ok(connection)
}

fn page(path: &Path, after: i64, limit: u64, channels: Option<String>) -> rusqlite::Result<Value> {
    let connection = open(path, false)?;
    let mut statement = connection.prepare(
        "SELECT rowid, channel_id, start_ts, stop_ts, data FROM programmes \
         WHERE rowid > ?1 AND (?2 IS NULL OR channel_id IN (SELECT value FROM json_each(?2))) \
         ORDER BY rowid LIMIT ?3",
    )?;
    let mut rows = statement
        .query_map(params![after, channels, limit as i64 + 1], |row| {
            let (id, channel): (i64, String) = (row.get(0)?, row.get(1)?);
            let (start, stop, data): (i64, Option<i64>, String) = (row.get(2)?, row.get(3)?, row.get(4)?);
            let stored = serde_json::from_str(&data).unwrap_or(Value::Null);
            Ok(json!({
                "id": id,
                "hash": row_hash(&channel, start, stop, &data),
                "programme": store::hydrate(&stored, &channel, Some(start), stop),
            }))
        })?
        .collect::<rusqlite::Result<Vec<Value>>>()?;
    let more = rows.len() as u64 > limit;
    rows.truncate(limit as usize);
    let next = rows.last().filter(|_| more).map(|row| row["id"].clone());
    Ok(json!({"status": "ok", "programmes": rows, "next": next}))
}

/// Makes the changes, all of them or none: how many programmes they changed, or `None` when one
/// isn't what was read any more.
fn apply(path: &Path, patches: &[Patch], dry_run: bool) -> rusqlite::Result<Option<usize>> {
    let mut connection = open(path, true)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut changed = 0;
    for patch in patches {
        let row = transaction
            .prepare_cached("SELECT channel_id, start_ts, stop_ts, data FROM programmes WHERE rowid = ?1")?
            .query_row([patch.id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .optional()?;
        let Some((channel, start, stop, data)) = row else {
            return Ok(None);
        };
        if row_hash(&channel, start, stop, &data) != patch.hash {
            return Ok(None);
        }
        let Ok(mut stored) = serde_json::from_str::<Map<String, Value>>(&data) else {
            return Ok(None);
        };
        stored.extend(patch.changes.clone());
        let Ok(programme) = serde_json::from_value::<Programme>(Value::Object(stored)) else {
            return Ok(None);
        };
        let updated = programme.to_json();
        if updated != data {
            changed += 1;
            transaction
                .prepare_cached("UPDATE programmes SET data = ?1 WHERE rowid = ?2")?
                .execute(params![updated, patch.id])?;
        }
    }
    if dry_run {
        transaction.rollback()?;
    } else {
        transaction.commit()?;
    }
    Ok(Some(changed))
}

impl Host {
    /// One of the user's guides, with its finished programme store when it has one.
    async fn guide_store(&self, args: &Value) -> Result<(Epg, Option<PathBuf>), String> {
        let user = self.user()?;
        let id = args["epg_id"]
            .as_i64()
            .ok_or("A guide's programmes need its [epg_id].")?;
        let guide = Epg::query()
            .filter(Epg::id.eq(id) & Epg::user_id.eq(user))
            .first()
            .await
            .map_err(|error| error.to_string())?
            .ok_or("Guide not found.")?;
        // The phase isn't on the model
        let processing_phase = db::table("epgs")
            .filter(col("id").eq(guide.id))
            .value::<Option<String>>("processing_phase")
            .await
            .map_err(|error| error.to_string())?
            .flatten();
        let cached = CachedEpg {
            uuid: Some(guide.uuid.to_string()),
            processing_phase,
            status: Some(guide.status.clone()),
        };
        let disk = storage::local_disk();
        let path = store::is_valid(&disk, &cached)
            .then(|| store::programmes_path(&disk, cached.uuid.as_deref().unwrap_or_default()))
            .flatten();
        Ok((guide, path))
    }

    pub(super) async fn guide_programmes(&self, args: &Value) -> Answer {
        let after = args["after_id"].as_i64().unwrap_or(0).max(0);
        let limit = args["limit"].as_u64().unwrap_or(MAX_PAGE).clamp(1, MAX_PAGE);
        let channels = match args.get("channel_ids").unwrap_or(&Value::Null) {
            Value::Null => None,
            Value::Array(ids) if ids.iter().all(Value::is_string) => Some(Value::from(ids.clone()).to_string()),
            _ => return Err("epgs.programmes takes [channel_ids] as a list of the guide's channel ids.".to_owned()),
        };
        let (_, Some(path)) = self.guide_store(args).await? else {
            return Ok(json!({"status": "unavailable", "programmes": [], "next": null}));
        };
        let mut answer = laravel::task::spawn_blocking(move || page(&path, after, limit, channels))
            .await
            .map_err(|error| error.to_string())?
            .or_else(status_or)?;
        if answer["status"] != "ok" {
            answer["programmes"] = json!([]);
            answer["next"] = Value::Null;
        }
        Ok(answer)
    }

    pub(super) async fn update_programmes(&self, args: &Value) -> Answer {
        let patches = patches(args)?;
        let dry_run = self.dry_run;
        let answer = |status: &str, updated: usize| json!({"status": status, "updated": updated, "dry_run": dry_run});
        let (guide, path) = self.guide_store(args).await?;
        let Some(path) = path else {
            return Ok(answer("unavailable", 0));
        };
        if patches.is_empty() {
            return Ok(answer("noop", 0));
        }
        let applied = laravel::task::spawn_blocking(move || apply(&path, &patches, dry_run))
            .await
            .map_err(|error| error.to_string())?;
        let changed = match applied {
            Ok(Some(changed)) => changed,
            Ok(None) => return Ok(answer("stale", 0)),
            Err(error) => {
                let status = status_or(error)?;
                return Ok(answer(status["status"].as_str().unwrap_or("busy"), 0));
            }
        };
        if changed == 0 {
            return Ok(answer("noop", 0));
        }
        if dry_run {
            return Ok(answer("applied", 0));
        }
        // The served XMLTV files hold the programmes' text, as after a rebuild
        crate::playlist::output::epg::clear_guide_cache(&guide)
            .await
            .map_err(|error| error.to_string())?;
        Ok(answer("applied", changed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_must_be_one_the_parser_could_store() {
        for (field, value) in [
            ("title", json!("Film")),
            ("icon", json!("")),
            ("icon", json!("https://image.test/a.jpg")),
            ("new", json!(true)),
            ("production_year", Value::Null),
            ("episode_nums", json!([{"system": "xmltv_ns", "value": "0.1."}])),
            ("urls", json!([{"system": "imdb", "value": "https://imdb.test/tt1"}])),
            ("images", json!([{"url": "https://image.test/a.jpg", "type": "poster"}])),
        ] {
            assert!(checked_field(field, &value).is_some(), "{field} {value}");
        }
        for (field, value) in [
            ("title", Value::Null),
            ("title", json!("x".repeat(MAX_TEXT + 1))),
            ("icon", json!("file:///etc/passwd")),
            ("new", json!(1)),
            ("production_year", json!("1999")),
            ("episode_nums", json!([{"system": "xmltv_ns", "value": ".."}])),
            ("urls", json!([{"system": "imdb", "value": "javascript:1"}])),
            ("images", json!([{"type": "poster"}])),
            ("images", json!([{"url": "https://image.test/a.jpg", "extra": 1}])),
            ("channel", json!("other")),
            ("start", json!(0)),
        ] {
            assert!(checked_field(field, &value).is_none(), "{field} {value}");
        }
    }
}
