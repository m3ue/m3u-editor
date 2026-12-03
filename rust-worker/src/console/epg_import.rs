use std::path::PathBuf;

use laravel::console::{Console, command};

use crate::epg::import as epg_import;
use crate::support::app_time;

/// Import an EPG's channels now, without queueing (for local testing and benchmarks).
#[command("epg:import")]
pub async fn import(
    /// The EPG to import.
    epg_id: i64,
    /// Read this file instead of the EPG's `url` (which must be a local path).
    #[arg(long)]
    file: Option<PathBuf>,
    /// The editor's app timezone (defaults to APP_TIMEZONE / TZ, then UTC).
    #[arg(long)]
    timezone: Option<String>,
    console: &mut Console,
) -> laravel::Result<()> {
    let imported = epg_import::import(epg_id, file, &app_time::timezone(timezone.as_deref())).await?;

    console.success(format!(
        "Imported {} channels ({} programmes counted, {} stale removed) in {:.2?} (parse {:.2?}).",
        imported.channels, imported.programmes, imported.removed, imported.total, imported.parsed_in,
    ));

    Ok(())
}
