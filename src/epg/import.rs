//! The channel import shared by the `epg:import` command and the `ImportEpgChannels` job.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use laravel::db::{Json, Values};
use laravel::model::{Columns, row, update};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel::{str, task};

use crate::epg::xmltv::{self, ParsedChannel};
use crate::jobs::{ProcessEpgImport, StartEpgMap};
use crate::models::{Epg, EpgChannel, EpgMap};
use crate::notifications::Notification;
use crate::playlist::sync_listener::{self, Synced};
use crate::playlist::sync_reset;
use crate::support::{app_time, numbers};

/// Rows per upsert statement (11 bound columns each, well under PostgreSQL's 65,535 limit).
const UPSERT_BATCH: usize = 1_000;

#[derive(Debug)]
pub struct ImportedEpg {
    pub epg_id: i64,
    pub user_id: i64,
    pub batch_no: String,
    pub channels: usize,
    pub programmes: usize,
    pub removed: u64,
    pub parsed_in: Duration,
    pub total: Duration,
}

/// The EPG's channels replaced with its file's, or none of it when the sync was reset after
/// `queued_at` (`microtime(true)`, none for the console's): dropping channels clears the
/// mappings to them.
pub async fn import(
    epg_id: i64,
    file: Option<PathBuf>,
    queued_at: Option<f64>,
    timezone: &TimeZone,
) -> laravel::Result<Option<ImportedEpg>> {
    let started = Instant::now();
    let mut epg = Epg::find_or_fail(epg_id).await?;
    let path = file
        .or_else(|| epg.url.clone().map(PathBuf::from))
        .filter(|path| path.is_file())
        .ok_or_else(|| laravel::Error::msg(format!("EPG `{epg_id}` has no local XMLTV file to read.")))?;

    let user_id = epg.user_id;
    let feed =
        task::spawn_blocking(move || xmltv::open(&path).map(|input| xmltv::parse(input, epg_id, user_id))).await??;
    let parsed_in = started.elapsed();

    let has_existing_channels = EpgChannel::query()
        .filter(EpgChannel::epg_id.eq(epg_id))
        .exists()
        .await?;

    if feed.channels.is_empty() && has_existing_channels {
        return Err(laravel::Error::msg(
            "No channels found in the EPG file. The source may have returned an error page instead of XMLTV guide data. The existing EPG data was kept.",
        ));
    }

    // Not XMLTV at all (an error page, a truncated file) fails even a first import, rather than
    // completing with nothing and publishing the body as the guide (#1908); a well-formed
    // `<tv>` without channels still completes
    if !feed.read_to_end {
        let detail = feed.error.as_deref().unwrap_or("no closing </tv> element");
        let kept = if has_existing_channels {
            " The existing EPG data was kept."
        } else {
            ""
        };
        return Err(laravel::Error::msg(format!(
            "The EPG file ended early or isn't valid XMLTV ({detail}).{kept}"
        )));
    }

    if let Some(channel) = feed.channels.iter().find(|channel| channel.name.is_none()) {
        return Err(laravel::Error::msg(format!(
            "Channel `{}` has no display-name, and `epg_channels.name` is required.",
            channel.channel_id
        )));
    }

    if let Some(queued_at) = queued_at
        && sync_reset::was_reset("Epg", epg_id, queued_at).await?
    {
        return Ok(None);
    }

    let now = app_time::now(timezone);
    update!(epg {
        channel_count: feed.channels.len() as i32,
        programme_count: feed.programme_count as i32,
        updated_at: Some(now),
    })
    .await?;

    let batch_no = str::uuid7().to_string();
    for batch in feed.channels.chunks(UPSERT_BATCH) {
        upsert(batch, epg_id, user_id, &batch_no, now).await?;
    }

    let removed = EpgChannel::query()
        .filter(EpgChannel::epg_id.eq(epg_id) & EpgChannel::import_batch_no.ne(&batch_no))
        .delete()
        .await?;

    Ok(Some(ImportedEpg {
        epg_id,
        user_id,
        batch_no,
        channels: feed.channels.len(),
        programmes: feed.programme_count,
        removed,
        parsed_in,
        total: started.elapsed(),
    }))
}

async fn upsert(
    channels: &[ParsedChannel],
    epg_id: i64,
    user_id: i64,
    batch_no: &str,
    now: Timestamp,
) -> laravel::Result<u64> {
    let rows = channels.iter().cloned().map(|channel| {
        row!(EpgChannel {
            name: channel.name.unwrap_or_default(),
            display_name: channel.display_name,
            lang: channel.lang,
            channel_id: Some(channel.channel_id),
            epg_id: epg_id,
            user_id: user_id,
            icon: channel.icon,
            additional_display_names: channel.additional_display_names.map(Json),
            import_batch_no: Some(batch_no.to_string()),
            source_id: Some(channel.source_id),
            created_at: Some(now),
            updated_at: Some(now),
        })
    });

    EpgChannel::upsert(rows, [EpgChannel::source_id], ImportedColumns).await
}

/// The columns an import refreshes on existing channels (never the `*_custom` overrides).
/// Model upserts take mixed-type tuples of at most six columns, and this needs seven.
struct ImportedColumns;

impl Columns<EpgChannel> for ImportedColumns {
    fn names(self) -> Vec<&'static str> {
        vec![
            EpgChannel::lang.name(),
            EpgChannel::name.name(),
            EpgChannel::display_name.name(),
            EpgChannel::icon.name(),
            EpgChannel::channel_id.name(),
            EpgChannel::import_batch_no.name(),
            EpgChannel::additional_display_names.name(),
        ]
    }
}

/// `ProcessEpgImport::failImport()` for a failed import of the EPG (when it still exists): the owner told (the details in the bell), the EPG marked
/// failed, the sync listener run and a resync scheduled when the EPG asks for one.
pub async fn fail_import(epg_id: i64, error: &str, timezone: &TimeZone) -> laravel::Result<()> {
    let Some(epg) = Epg::query().filter(Epg::id.eq(epg_id)).first().await? else {
        return Ok(());
    };
    tracing::error!("Error processing \"{}\": {error}", epg.name);
    let title = format!("Error processing \"{}\"", epg.name);
    Notification::danger()
        .title(&title)
        .body("Please view your notifications for details.")
        .broadcast(epg.user_id)
        .await;
    Notification::danger()
        .title(&title)
        .body(error)
        .send_to_database(epg.user_id)
        .await?;

    // The status leaves processing, so the update always writes (with `updated_at`)
    let now = app_time::to_second(app_time::now(timezone));
    Epg::query()
        .filter(Epg::id.eq(epg.id))
        .update_values(
            Values::new()
                .set("status", "failed")
                .set("synced", now)
                .set("errors", error)
                .set("progress", 100)
                .set("processing", false)
                .set("processing_started_at", None::<Timestamp>)
                .set("processing_phase", None::<String>)
                .set("updated_at", now),
        )
        .await?;

    sync_listener::completed(Synced::Epg, epg.id, None).await?;
    schedule_resync_if_needed(epg.id, None, timezone).await
}

/// `ProcessEpgImport::scheduleResyncIfNeeded()`: the next attempt after a linear backoff, or
/// at `at` (an instant), while the EPG has retries left.
pub async fn schedule_resync_if_needed(epg_id: i64, at: Option<Timestamp>, timezone: &TimeZone) -> laravel::Result<()> {
    let Some(epg) = Epg::query().filter(Epg::id.eq(epg_id)).first().await? else {
        return Ok(());
    };
    if !epg.auto_resync_on_failure || epg.resync_attempt >= epg.auto_resync_retries {
        return Ok(());
    }
    let attempt = epg.resync_attempt + 1;
    let delay = match at {
        // `max(1, (int) ceil(now()->diffInSeconds($at, false)))`
        Some(at) => {
            let microseconds = at.as_microsecond() - app_time::instant().as_microsecond();
            (microseconds as f64 / 1_000_000.0).ceil().max(1.0) as i64
        }
        None => i64::from(attempt) * 60,
    };
    Epg::query()
        .filter(Epg::id.eq(epg.id))
        .update_values(
            Values::new()
                .set("resync_attempt", attempt)
                .set("updated_at", app_time::to_second(app_time::now(timezone))),
        )
        .await?;
    tracing::info!(
        "ProcessEpgImport: scheduling resync attempt {attempt}/{} for EPG {} in {delay}s",
        epg.auto_resync_retries,
        epg.id
    );
    Notification::warning()
        .title("EPG resync queued")
        .body(format!(
            "Retry {attempt} of {} scheduled for \"{}\" (delay: {delay}s).",
            epg.auto_resync_retries, epg.name
        ))
        .send_to_database(epg.user_id)
        .await?;

    queue_resync(epg.id, delay).await
}

/// `ProcessEpgImport::queueResync()`: the forced re-import in `delay` seconds, timed when it
/// was queued so a reset in the meantime still drops it.
pub async fn queue_resync(epg_id: i64, delay: i64) -> laravel::Result<()> {
    ProcessEpgImport::queue_resync(epg_id, delay).await
}

/// The EPG's recurring maps rerun, now its guide is fresh.
pub async fn rerun_recurring_maps(epg_id: i64) -> laravel::Result<()> {
    let maps = EpgMap::query()
        .filter(EpgMap::epg_id.eq(epg_id) & EpgMap::recurring.eq(true))
        .get()
        .await?;
    for map in maps {
        StartEpgMap {
            epg_id: map.epg_id,
            playlist_id: map.playlist_id,
            epg_map_id: map.id,
            queued_at: Timestamp::now().as_microsecond() as f64 / 1_000_000.0,
        }
        .dispatch()
        .await?;
    }
    Ok(())
}

/// `ProcessEpgImportComplete::handle()`: the owner told, the channels of older batches
/// dropped, then either a resync while the guide came back empty and retries are left, or the
/// EPG marked completed (timed from `started_at`, `microtime(true)`), its recurring maps rerun
/// and the sync listener run.
pub async fn complete(epg_id: i64, batch_no: &str, started_at: f64, timezone: &TimeZone) -> laravel::Result<()> {
    let completed_in = Timestamp::now().as_microsecond() as f64 / 1_000_000.0 - started_at;
    let rounded = numbers::float_to_string(numbers::round(completed_in, 2));
    let epg = Epg::find_or_fail(epg_id).await?;

    Notification::success()
        .title("EPG Synced")
        .body(format!("\"{}\" has been synced successfully.", epg.name))
        .broadcast(epg.user_id)
        .await;
    Notification::success()
        .title("EPG Synced")
        .body(format!(
            "\"{}\" has been synced successfully. Import completed in {rounded} seconds.",
            epg.name
        ))
        .send_to_database(epg.user_id)
        .await?;

    EpgChannel::query()
        .filter(EpgChannel::epg_id.eq(epg.id) & EpgChannel::import_batch_no.ne(batch_no))
        .delete()
        .await?;

    let now = app_time::to_second(app_time::now(timezone));
    // Before the maps run: an empty guide is retried while the EPG has retries left
    if epg.channel_count == 0 && epg.auto_resync_on_failure && epg.resync_attempt < epg.auto_resync_retries {
        let attempt = epg.resync_attempt + 1;
        let delay = i64::from(attempt) * 60;
        tracing::info!(
            "ProcessEpgImportComplete: channel count is 0, scheduling resync attempt {attempt}/{} for EPG {} in {delay}s",
            epg.auto_resync_retries,
            epg.id
        );
        Notification::warning()
            .title("EPG resync queued")
            .body(format!(
                "Channel count is 0. Retry {attempt} of {} scheduled for \"{}\" (delay: {delay}s).",
                epg.auto_resync_retries, epg.name
            ))
            .send_to_database(epg.user_id)
            .await?;
        Epg::query()
            .filter(Epg::id.eq(epg.id))
            .update_values(
                Values::new()
                    .set("status", "pending")
                    .set("progress", 0)
                    .set("processing", false)
                    .set("errors", "Channel count is 0 after sync, retrying...")
                    .set("resync_attempt", attempt)
                    .set("updated_at", now),
            )
            .await?;
        return queue_resync(epg.id, delay).await;
    }

    Epg::query()
        .filter(Epg::id.eq(epg.id))
        .update_values(
            Values::new()
                .set("status", "completed")
                .set("synced", now)
                .set("errors", None::<String>)
                .set("sync_time", completed_in)
                .set("progress", 100)
                .set("processing", false)
                .set("resync_attempt", 0)
                .set("updated_at", now),
        )
        .await?;

    rerun_recurring_maps(epg.id).await?;
    sync_listener::completed(Synced::Epg, epg.id, None).await
}
