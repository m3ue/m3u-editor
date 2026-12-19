use std::path::PathBuf;

use laravel::db::{self, col};
use laravel::model::row;
use laravel::queue::{Queueable, job};
use laravel::task;
use laravel::time::Timestamp;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use serde_json::Value;
use tokio::sync::mpsc;

use crate::dvr::programmes::{self, DvrRow};
use crate::models::{Epg, EpgProgramme};
use crate::support::app_time;

/// Rows per insert, as `bufferDvrProgramme()` flushes them: a failed insert skips its batch.
const BATCH_SIZE: usize = 500;

/// `EpgCacheService::DVR_PROGRESS_START`: the DVR phase reports 60-99%.
const PROGRESS_START: f64 = 60.0;

/// `writeDvrProgrammes()`, queued by `GenerateEpgCache` when the EPG feeds a DVR-enabled
/// playlist (it then finishes the cache) and by the `epg:populate-dvr` command (`standalone`).
#[derive(Queueable)]
pub struct PopulateDvrProgrammes {
    pub epg_id: i64,
    /// The EPG's `programmes.sqlite`.
    pub store: PathBuf,
    /// The editor's `date_default_timezone_get()`.
    pub timezone: String,
    /// The cached programme count, the progress denominator.
    pub estimated_total: i64,
    /// The build's `has_dvr`, `notify` and `started_at`, and `standalone` from the command.
    #[serde(default)]
    pub context: Value,
}

struct Batch {
    rows: Vec<DvrRow>,
    processed: i64,
    skipped: i64,
}

#[job(name = "epg.populate-dvr", timeout = 120.minutes(), tries = 1)]
impl PopulateDvrProgrammes {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(Some(&self.timezone));
        let (inserted, skipped) = self.populate(app_time::instant(), &timezone).await?;

        tracing::info!(
            epg_id = self.epg_id,
            inserted,
            skipped,
            "EPG programmes populated for DVR"
        );

        // The editor's `EpgDvrProgrammesPopulated`: the cache's progress completed and, unless
        // the rows were repopulated on their own (`epg:populate-dvr`), the build finished
        if !Epg::query().filter(Epg::id.eq(self.epg_id)).exists().await? {
            return Ok(());
        }
        super::generate_epg_cache::finish_dvr_population(self.epg_id, &timezone).await?;
        if !self.context.get("standalone").and_then(Value::as_bool).unwrap_or(false) {
            super::generate_epg_cache::cache_generated(self.epg_id, &self.context, &timezone).await?;
        }
        Ok(())
    }

    /// Fails the cache, as an exception from `writeDvrProgrammes()` fails `cacheEpgData()`.
    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        super::cache_failed(self.epg_id, error, &self.timezone).await
    }
}

impl PopulateDvrProgrammes {
    /// Rebuilds the EPG's rows in the DVR window around `now` from the store: (inserted, skipped).
    ///
    /// One transaction, so the rebuild commits (and syncs to disk) once rather than per batch,
    /// which on slow storage (a NAS) was most of a large guide's refresh; and the DVR sees the
    /// old rows until the new ones are all in, never a half-filled guide. Each batch is a
    /// savepoint of its own, so a failed insert still only skips its batch.
    pub async fn populate(&self, now: Timestamp, timezone: &TimeZone) -> laravel::Result<(i64, i64)> {
        db::transaction(async |_| self.rebuild(now, timezone).await).await
    }

    async fn rebuild(&self, now: Timestamp, timezone: &TimeZone) -> laravel::Result<(i64, i64)> {
        // A clean refresh: this EPG's rows are rebuilt from the store
        let started = std::time::Instant::now();
        let deleted = EpgProgramme::query()
            .filter(EpgProgramme::epg_id.eq(self.epg_id))
            .delete()
            .await?;
        tracing::debug!(
            epg_id = self.epg_id,
            deleted,
            "cleared DVR programmes in {:.2?}",
            started.elapsed()
        );

        let (from, to) = programmes::window(now, timezone);
        let (sender, mut receiver) = mpsc::channel::<Batch>(4);
        let reader = {
            let (store, timezone) = (self.store.clone(), timezone.clone());
            task::spawn_blocking(move || {
                let mut batch = Batch {
                    rows: Vec::with_capacity(BATCH_SIZE),
                    processed: 0,
                    skipped: 0,
                };
                programmes::read(&store, (&from, &to), &timezone, |row| {
                    batch.processed += 1;
                    match row {
                        Some(row) => batch.rows.push(row),
                        None => batch.skipped += 1,
                    }
                    if batch.rows.len() < BATCH_SIZE {
                        return true;
                    }
                    let full = std::mem::replace(
                        &mut batch,
                        Batch {
                            rows: Vec::with_capacity(BATCH_SIZE),
                            processed: 0,
                            skipped: 0,
                        },
                    );
                    sender.blocking_send(full).is_ok()
                })
                .map_err(|error| laravel::Error::msg(error.to_string()))?;
                let _ = sender.blocking_send(batch);
                Ok::<_, laravel::Error>(())
            })
        };

        let write = async {
            let (mut inserted, mut skipped, mut processed, mut last_progress) = (0i64, 0i64, 0i64, 0i64);
            while let Some(batch) = receiver.recv().await {
                processed += batch.processed;
                skipped += batch.skipped;
                if batch.rows.is_empty() {
                    continue;
                }

                let count = batch.rows.len() as i64;
                let rows = batch.rows;
                match db::transaction(async |_| self.insert(rows, timezone).await).await {
                    Ok(()) => inserted += count,
                    Err(error) => {
                        tracing::error!("DVR programme batch insert failed (EPG {}): {error}", self.epg_id);
                        skipped += count;
                    }
                }

                if self.estimated_total > 0 && processed - last_progress >= 5000 {
                    last_progress = processed;
                    let progress = (PROGRESS_START
                        + (processed as f64 / self.estimated_total as f64 * (99.0 - PROGRESS_START)).round())
                    .min(99.0);
                    // Outside the rebuild's transaction, so the cache's progress shows as it goes
                    db::default_connection()?
                        .outside_transaction()
                        .table("epgs")
                        .filter(col("id").eq(self.epg_id))
                        .update(db::values! {
                            cache_progress: progress,
                            updated_at: app_time::now(timezone),
                        })
                        .await?;
                }
            }
            Ok::<_, laravel::Error>((inserted, skipped))
        };

        let started = std::time::Instant::now();
        let (read, written) = task::join!(reader, write);
        read??;
        tracing::debug!(
            epg_id = self.epg_id,
            "wrote DVR programmes in {:.2?}",
            started.elapsed()
        );
        written
    }

    async fn insert(&self, rows: Vec<DvrRow>, timezone: &TimeZone) -> laravel::Result<()> {
        let now = Timestamp::from_second(app_time::now(timezone).as_second())?;
        let rows = rows.into_iter().map(|row| {
            row!(EpgProgramme {
                epg_id: self.epg_id,
                epg_channel_id: row.epg_channel_id,
                title: row.title,
                subtitle: row.subtitle,
                description: row.description,
                category: row.category,
                start_time: stored_time(&row.start_time),
                end_time: Some(stored_time(&row.end_time)),
                episode_num: row.episode_num,
                season: row.season.map(|season| season as i16),
                episode: row.episode.map(|episode| episode as i16),
                is_new: row.is_new,
                previously_shown: row.previously_shown,
                premiere: row.premiere,
                icon: row.icon,
                rating: row.rating,
                created_at: Some(now),
                updated_at: Some(now),
            })
        });

        EpgProgramme::insert(rows).await?;
        Ok(())
    }
}

/// A `Y-m-d H:i:s` wall-clock time as the instant whose UTC reading it is, so it lands in the
/// `timestamp without time zone` column unchanged.
fn stored_time(wall_clock: &str) -> Timestamp {
    wall_clock
        .replacen(' ', "T", 1)
        .parse::<DateTime>()
        .ok()
        .and_then(|local| local.to_zoned_datetime(TimeZone::UTC).ok())
        .map(|utc| utc.timestamp())
        .unwrap_or_default()
}
