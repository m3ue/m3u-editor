use std::path::PathBuf;

use laravel::console::{Console, command};

use crate::epg_import;

/// Import an EPG's channels now, without queueing (for local testing and benchmarks).
#[command("epg:import")]
pub async fn import(
    /// The EPG to import.
    epg_id: i64,
    /// Read this file instead of the EPG's `url` (which must be a local path).
    #[arg(long)]
    file: Option<PathBuf>,
    console: &mut Console,
) -> laravel::Result<()> {
    let imported = epg_import::import(epg_id, file).await?;

    console.success(format!(
        "Imported {} channels ({} programmes counted, {} stale removed) in {:.2?} (parse {:.2?}).",
        imported.channels, imported.programmes, imported.removed, imported.total, imported.parsed_in,
    ));

    Ok(())
}
