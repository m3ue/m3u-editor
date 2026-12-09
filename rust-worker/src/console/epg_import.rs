use std::path::PathBuf;

use laravel::console::{Console, command};
use laravel::{broadcast, queue};

use crate::epg;
use crate::support::{app_time, callbacks, plugin_hooks};

/// Import an EPG's channels now, without queueing (for local testing and benchmarks). A failed
/// import is finished as the queued job's `failed()` finishes it, with the queue, editor
/// callbacks, broadcasts and plugin hooks faked so nothing reaches the editor.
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
    let timezone = app_time::timezone(timezone.as_deref());
    let imported = match epg::import::import(epg_id, file, &timezone).await {
        Ok(imported) => imported,
        Err(error) => {
            let (_queue, _callbacks, _broadcasts, _hooks) = (
                queue::fake(),
                callbacks::fake(),
                broadcast::fake(),
                plugin_hooks::fake(),
            );
            epg::import::fail_import(epg_id, &error.to_string(), &timezone).await?;
            return Err(error);
        }
    };

    console.success(format!(
        "Imported {} channels ({} programmes counted, {} stale removed) in {:.2?} (parse {:.2?}).",
        imported.channels, imported.programmes, imported.removed, imported.total, imported.parsed_in,
    ));

    Ok(())
}
