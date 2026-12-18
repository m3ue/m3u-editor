//! `progress:prune-orphaned`: the Playlist Viewers' Relink Watch Progress from the command line.

use std::collections::HashMap;

use laravel::console::{Console, command};
use laravel::db::{self, col};

use crate::models::{PLAYLIST_KINDS, PlaylistViewer};
use crate::support::app_time;
use crate::support::settings::GeneralSettings;

/// Backfill the TMDB id of the movie and episode progress rows that still resolve, relink the
/// ones whose stream went stale, and delete the ones that can't be relinked (after a media
/// server library flush gave the content new ids, for example).
#[command("progress:prune-orphaned")]
pub async fn prune_orphaned(
    /// Preview what would be backfilled, relinked and deleted without changing anything.
    #[arg(long)]
    dry_run: bool,
    /// Scope to one playlist: playlist, custom_playlist, merged_playlist or alias (with
    /// --playlist-id; default: every playlist).
    #[arg(long)]
    playlist_type: Option<String>,
    /// The id of the playlist to scope to (with --playlist-type).
    #[arg(long)]
    playlist_id: Option<i64>,
    console: &mut Console,
) -> laravel::Result<()> {
    let kinds: Vec<_> = match (playlist_type.as_deref(), playlist_id) {
        (None, None) => PLAYLIST_KINDS.iter().collect(),
        (Some(kind), Some(_)) => {
            let found: Vec<_> = PLAYLIST_KINDS.iter().filter(|entry| entry.0 == kind).collect();
            if found.is_empty() {
                return Err(laravel::Error::msg(format!(
                    "Unknown --playlist-type \"{kind}\". Expected one of: playlist, custom_playlist, merged_playlist, alias."
                )));
            }
            found
        }
        _ => {
            return Err(laravel::Error::msg(
                "--playlist-type and --playlist-id must be used together.",
            ));
        }
    };
    // Each viewer with its playlist's owner, whose library a stale row is relinked from
    let mut viewers = HashMap::new();
    for (morph, class, table, _) in kinds {
        let mut playlists = db::table(*table).select(["id", "user_id"]);
        if let Some(id) = playlist_id {
            playlists = playlists.filter(col("id").eq(id));
        }
        let owners: HashMap<i64, i64> = playlists.get::<(i64, i64)>().await?.into_iter().collect();
        if playlist_id.is_some() && owners.is_empty() {
            return Err(laravel::Error::msg(format!(
                "No {morph} found with id {}.",
                playlist_id.unwrap_or_default()
            )));
        }
        let rows = PlaylistViewer::query()
            .filter(
                col("viewerable_type").is_in(vec![*morph, *class])
                    & col("viewerable_id").is_in(owners.keys().copied().collect::<Vec<_>>()),
            )
            .get()
            .await?;
        for viewer in rows {
            if let Some(owner) = owners.get(&viewer.viewerable_id) {
                viewers.insert(viewer.id, *owner);
            }
        }
    }
    let timezone = GeneralSettings::load().await?.timezone();
    let now = app_time::to_second(app_time::now(&timezone));
    let counts = crate::xtream::relink_watch_progress(&viewers, !dry_run, now, &timezone).await?;
    if dry_run {
        console.info(format!(
            "[DRY RUN] Checked {} vod/episode progress rows: would backfill {}, relink {}, delete {} unrecoverable.",
            counts.checked, counts.backfilled, counts.relinked, counts.deleted,
        ));
    } else {
        console.info(format!(
            "Checked {} vod/episode progress rows: backfilled {}, relinked {}, deleted {} unrecoverable.",
            counts.checked, counts.backfilled, counts.relinked, counts.deleted,
        ));
    }
    Ok(())
}
