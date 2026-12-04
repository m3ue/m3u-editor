use std::path::PathBuf;
use std::sync::atomic::AtomicI64;
use std::time::Instant;

use laravel::console::{Console, command};
use laravel::task;
use laravel::time::Timestamp;

use crate::epg::{self, cache::BuildOptions};
use crate::jobs::PopulateDvrProgrammes;
use crate::support::app_time;

/// Build an EPG cache from an XMLTV file into a directory, without the queue, locks or
/// database (for local testing and benchmarks against the PHP build).
#[command("epg:cache")]
pub async fn cache(
    /// The XMLTV file (plain or gzipped).
    file: PathBuf,
    /// The directory to write channels.json and programmes.sqlite into.
    cache_dir: PathBuf,
    /// The editor's app timezone, for the per-day buckets (defaults to APP_TIMEZONE / TZ, then UTC).
    #[arg(long)]
    timezone: Option<String>,
    console: &mut Console,
) -> laravel::Result<()> {
    let started = Instant::now();
    std::fs::create_dir_all(&cache_dir)?;
    let options = BuildOptions {
        file,
        cache_dir,
        timezone: app_time::timezone(timezone.as_deref()),
        progress_ceiling: 99,
        total_channels: 0,
        total_programmes: 0,
    };

    let stats = task::spawn_blocking(move || epg::cache::build(&options, &AtomicI64::new(-1)))
        .await?
        .map_err(laravel::Error::msg)?;

    console.success(format!(
        "Cached {} channels and {} programmes ({} duplicates removed, {} dates) in {:.2?}.",
        stats.channels,
        stats.programmes,
        stats.duplicates_removed,
        stats.date_count,
        started.elapsed(),
    ));

    Ok(())
}

/// Rebuild an EPG's DVR `epg_programmes` rows from a cache's `programmes.sqlite` now, without
/// the queue or the editor's callback (for local testing and parity runs).
#[command("epg:populate-dvr")]
pub async fn populate_dvr(
    /// The EPG whose rows are rebuilt.
    epg_id: i64,
    /// The cache's `programmes.sqlite`.
    store: PathBuf,
    /// The editor's app timezone (defaults to APP_TIMEZONE / TZ, then UTC).
    #[arg(long)]
    timezone: Option<String>,
    /// The time the DVR window is around (RFC 3339; defaults to now).
    #[arg(long)]
    now: Option<String>,
    console: &mut Console,
) -> laravel::Result<()> {
    let started = Instant::now();
    let timezone = app_time::timezone(timezone.as_deref());
    let now = match now {
        Some(now) => now
            .parse::<Timestamp>()
            .map_err(|error| laravel::Error::msg(error.to_string()))?,
        None => app_time::instant(),
    };
    let job = PopulateDvrProgrammes {
        epg_id,
        store,
        timezone: timezone.iana_name().unwrap_or("UTC").to_string(),
        estimated_total: 0,
        context: serde_json::Value::Null,
    };
    let (inserted, skipped) = job.populate(now, &timezone).await?;

    console.success(format!(
        "Populated {inserted} DVR programmes ({skipped} skipped) in {:.2?}.",
        started.elapsed()
    ));

    Ok(())
}
