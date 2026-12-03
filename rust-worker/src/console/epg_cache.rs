use std::path::PathBuf;
use std::sync::atomic::AtomicI64;
use std::time::Instant;

use laravel::console::{Console, command};
use laravel::task;

use crate::epg::cache::{self as epg_cache, BuildOptions};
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

    let stats = task::spawn_blocking(move || epg_cache::build(&options, &AtomicI64::new(-1)))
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
