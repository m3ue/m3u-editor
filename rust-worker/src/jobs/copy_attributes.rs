use laravel::db::{self, col};
use laravel::queue::{Queueable, job};
use serde::Deserialize;
use serde_json::Value;

use crate::custom_playlist::auto_sync::{attach_tag_to, find_or_create_tag};
use crate::models::Playlist;
use crate::notifications::{Notification, existing_user};
use crate::playlist::copy_attributes::{self, Options, Outcome, TagCandidate};
use crate::playlist::output::alias::tag_name;
use crate::playlist::output::channels::CHANNEL_MORPH;
use crate::playlist::output::epg::bulk_delete_cache_files;
use crate::support::app_time;

/// Queued by the editor's `CopyAttributesToPlaylist` in place of its writes. Once they're done,
/// finishes the job as `finishFromRust()` did: moves the custom playlist group tags (a
/// migration), clears the target's EPG cache file and notifies; or notifies the failure.
#[derive(Queueable)]
pub struct CopyAttributesToPlaylist {
    pub options: Options,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

/// The job's arguments the finish needs.
#[derive(Deserialize, Default)]
struct Context {
    #[serde(default)]
    source_id: i64,
    #[serde(default)]
    target_id: i64,
    #[serde(default)]
    migration_mode: bool,
}

#[job(name = "playlist.copy-attributes", tries = 1, timeout = 60.minutes())]
impl CopyAttributesToPlaylist {
    async fn handle(self) -> laravel::Result<()> {
        self.run().await.map(|_| ())
    }
}

impl CopyAttributesToPlaylist {
    /// The writes, then their finish: the run's outcome, or its error message.
    pub async fn run(self) -> laravel::Result<Result<Outcome, String>> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        let context: Context = serde_json::from_value(self.context).unwrap_or_default();
        let result = copy_attributes::run(&self.options, &timezone).await;
        if let (Some(source), Some(target)) = (
            Playlist::find(context.source_id).await?,
            Playlist::find(context.target_id).await?,
        ) {
            match &result {
                Ok(outcome) => finish(&source, &target, context.migration_mode, outcome).await?,
                Err(message) => notify_failed(&source, &target, message).await?,
            }
        }
        Ok(result)
    }
}

/// `finishFromRust()`.
async fn finish(source: &Playlist, target: &Playlist, migration: bool, outcome: &Outcome) -> laravel::Result<()> {
    let report = |key: &str| {
        outcome
            .report
            .as_ref()
            .and_then(|report| report.get(key).copied())
            .unwrap_or(0)
    };
    if migration {
        move_custom_playlist_group_tags(&outcome.tag_candidates).await?;
        tracing::info!(
            "CopyAttributesToPlaylist[migration]: {} channels migrated from playlist {} onto playlist {} (epg copied {}, disabled {}, custom playlist rows repointed {}).",
            report("updated"),
            source.id,
            target.id,
            report("epg_copied"),
            report("disabled"),
            report("custom_playlist_rows_repointed")
        );
    } else {
        if outcome.duplicate_match_keys > 0 {
            tracing::warn!(
                "CopyAttributesToPlaylist: {} duplicate match keys were collapsed (last row wins) while copying from playlist {} to playlist {}. Consider narrowing the match attributes.",
                outcome.duplicate_match_keys,
                source.id,
                target.id
            );
        }
        tracing::info!(
            "CopyAttributesToPlaylist: Updated {} and created {} channels from playlist {} to playlist {}",
            outcome.updated,
            outcome.created,
            source.id,
            target.id
        );
    }

    // Bulk channel writes skip model events, so drop the target's generated XMLTV/gzip guide;
    // otherwise copied EPG mappings stay invisible until it expires
    if outcome.results > 0 {
        bulk_delete_cache_files(&[("playlists", &[target.id])]).await?;
    }
    let (title, body) = if migration {
        let summary = summarize_report(report);
        (
            "Provider migration complete",
            format!(
                "\"{}\" configuration migrated onto \"{}\". {summary}",
                source.name, target.name
            ),
        )
    } else {
        (
            "Playlist settings copied",
            format!(
                "\"{}\" settings have been copied successfully. {} channels updated on target \"{}\".",
                source.name, outcome.results, target.name
            ),
        )
    };
    if let Some(user_id) = existing_user(source.user_id).await? {
        Notification::success().title(title).body(body).send_to(user_id).await?;
    }
    Ok(())
}

/// `notifyFailed()`.
async fn notify_failed(source: &Playlist, target: &Playlist, message: &str) -> laravel::Result<()> {
    tracing::error!("Error copying attributes to playlist: {message}");
    if let Some(user_id) = existing_user(source.user_id).await? {
        Notification::danger()
            .title("Error copying playlist settings")
            .body(format!(
                "There was an error copying the \"{}\" settings to \"{}\". Please try again.",
                source.name, target.name
            ))
            .send_to(user_id)
            .await?;
    }
    Ok(())
}

/// `summarizeReport()`.
fn summarize_report(report: impl Fn(&str) -> u64) -> String {
    let optional = |key: &str, text: &str| {
        let count = report(key);
        if count > 0 {
            format!(", {count} {text}")
        } else {
            String::new()
        }
    };
    format!(
        "{} channels updated, {} skipped, {} EPG mappings copied{}{}{}.",
        report("updated"),
        report("skipped"),
        report("epg_copied"),
        optional("epg_conflicts", "EPG conflicts left unchanged"),
        optional("disabled", "target-only channels disabled"),
        optional("custom_playlist_rows_repointed", "Custom Playlist entries repointed"),
    )
}

/// `moveCustomPlaylistGroupTags()`: each moved channel's group tag in a custom playlist (a
/// Spatie tag whose type is the custom playlist's uuid) onto its replacement channel, so the
/// group label survives the repoint.
async fn move_custom_playlist_group_tags(candidates: &[TagCandidate]) -> laravel::Result<()> {
    for candidate in candidates {
        let uuid: Option<String> = db::table("custom_playlists")
            .filter(col("id").eq(candidate.custom_playlist_id))
            .value("uuid")
            .await?;
        let target_exists = db::table("channels")
            .filter(col("id").eq(candidate.target_channel_id))
            .exists()
            .await?;
        let Some(uuid) = uuid.filter(|_| target_exists) else {
            continue;
        };
        // The source channel's first tag of that type (`tags` is ordered by `order_column`)
        let name: Option<Value> = db::table("tags")
            .join("taggables", col("taggables.tag_id").eq(col("tags.id")))
            .filter(col("taggables.taggable_type").eq(CHANNEL_MORPH))
            .filter(col("taggables.taggable_id").eq(candidate.source_channel_id))
            .filter(col("tags.type").eq(uuid.as_str()))
            .order_by(col("tags.order_column").asc())
            .value("tags.name")
            .await?;
        let Some(name) = name else {
            continue;
        };
        let tag_id = find_or_create_tag(&tag_name(&name), &uuid).await?;
        attach_tag_to(CHANNEL_MORPH, candidate.target_channel_id, tag_id).await?;
    }
    Ok(())
}
