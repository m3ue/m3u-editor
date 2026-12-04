//! The channel import shared by the `epg:import` command and the `ImportEpgChannels` job.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use laravel::db::Json;
use laravel::model::{Columns, row, update};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel::{str, task};

use crate::epg::xmltv::{self, ParsedChannel};
use crate::models::{Epg, EpgChannel};
use crate::support::app_time;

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

pub async fn import(epg_id: i64, file: Option<PathBuf>, timezone: &TimeZone) -> laravel::Result<ImportedEpg> {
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

    if !feed.read_to_end && has_existing_channels {
        let detail = feed.error.as_deref().unwrap_or("unknown error");
        return Err(laravel::Error::msg(format!(
            "The EPG file ended early or is malformed ({detail}). The existing EPG data was kept."
        )));
    }

    if let Some(channel) = feed.channels.iter().find(|channel| channel.name.is_none()) {
        return Err(laravel::Error::msg(format!(
            "Channel `{}` has no display-name, and `epg_channels.name` is required.",
            channel.channel_id
        )));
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

    Ok(ImportedEpg {
        epg_id,
        user_id,
        batch_no,
        channels: feed.channels.len(),
        programmes: feed.programme_count,
        removed,
        parsed_in,
        total: started.elapsed(),
    })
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
