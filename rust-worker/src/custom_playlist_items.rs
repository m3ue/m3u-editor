//! `AddItemsToCustomPlaylistChunk` and `DetachItemsFromCustomPlaylistChunk` for every chunk the
//! editor's add/detach jobs (`AddItemsToCustomPlaylist`, `AddGroupsToCustomPlaylist`,
//! `DetachItemsFromCustomPlaylist`) build, run in parallel as their batch is. The editor
//! resolves the Spatie tags first and sends the playlist's tag ids; it sends the batch's
//! `finally()` notification from the counts.

use futures_util::{StreamExt, stream};
use laravel::db::{self, col, values};
use serde::{Deserialize, Serialize};

/// One chunk job's properties.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Chunk {
    /// `add` or `detach`.
    pub kind: String,
    pub custom_playlist_id: i64,
    pub item_ids: Vec<i64>,
    /// The tag an added chunk's items get (none: added untagged).
    #[serde(default)]
    pub tag_id: Option<i64>,
    /// `channel` or `series`.
    #[serde(default = "default_type")]
    pub r#type: String,
}

fn default_type() -> String {
    "channel".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub chunks: Vec<Chunk>,
    /// The custom playlist's tag ids of the item type (`$playlist->{tagFunction}()->pluck('tags.id')`).
    #[serde(default)]
    pub playlist_tag_ids: Vec<i64>,
    #[serde(default = "default_concurrency")]
    pub batch_concurrency: usize,
}

fn default_concurrency() -> usize {
    12
}

/// The batch's counts, for its `finally()` notification.
#[derive(Debug, Default, Serialize)]
pub struct Counts {
    pub total: usize,
    pub failed: usize,
}

pub async fn run(options: &Options) -> Counts {
    let tag_ids = std::sync::Arc::new(options.playlist_tag_ids.clone());
    let mut results = stream::iter(
        options
            .chunks
            .clone()
            .into_iter()
            .map(move |chunk| run_chunk(tag_ids.clone(), chunk)),
    )
    .buffer_unordered(options.batch_concurrency.max(1));
    let mut counts = Counts {
        total: options.chunks.len(),
        failed: 0,
    };
    while let Some(result) = results.next().await {
        if let Err(error) = result {
            tracing::error!("Custom playlist batch chunk failed: {error}");
            counts.failed += 1;
        }
    }
    counts
}

/// The pivot table, its keys and the items' morph class for the item type.
fn meta(kind: &str) -> (&'static str, &'static str, &'static str) {
    if kind == "series" {
        ("series_custom_playlist", "series_id", "App\\Models\\Series")
    } else {
        ("channel_custom_playlist", "channel_id", "App\\Models\\Channel")
    }
}

async fn run_chunk(playlist_tag_ids: std::sync::Arc<Vec<i64>>, chunk: Chunk) -> laravel::Result<()> {
    // `CustomPlaylist::find()`: a deleted playlist ends the chunk
    let exists = db::table("custom_playlists")
        .filter(col("id").eq(chunk.custom_playlist_id))
        .exists()
        .await?;
    if !exists || chunk.item_ids.is_empty() {
        return Ok(());
    }
    let (pivot, related, item_model) = meta(&chunk.r#type);

    if chunk.kind == "detach" {
        if !playlist_tag_ids.is_empty() {
            db::table("taggables")
                .filter(col("taggable_type").eq(item_model))
                .filter(col("taggable_id").is_in(chunk.item_ids.iter().copied()))
                .filter(col("tag_id").is_in(playlist_tag_ids.iter().copied()))
                .delete()
                .await?;
        }
        db::table(pivot)
            .filter(col("custom_playlist_id").eq(chunk.custom_playlist_id))
            .filter(col(related).is_in(chunk.item_ids.iter().copied()))
            .delete()
            .await?;
        return Ok(());
    }

    let rows: Vec<_> = chunk
        .item_ids
        .iter()
        .map(|id| {
            db::Values::new()
                .set("custom_playlist_id", chunk.custom_playlist_id)
                .set(related, *id)
        })
        .collect();
    db::table(pivot).insert_or_ignore(rows).await?;

    // `Tag::find($tagId)` then `retagItems()`
    let Some(tag_id) = chunk.tag_id else {
        return Ok(());
    };
    if !db::table("tags").filter(col("id").eq(tag_id)).exists().await? {
        return Ok(());
    }
    if !playlist_tag_ids.is_empty() {
        db::table("taggables")
            .filter(col("taggable_type").eq(item_model))
            .filter(col("taggable_id").is_in(chunk.item_ids.iter().copied()))
            .filter(col("tag_id").is_in(playlist_tag_ids.iter().copied()))
            .delete()
            .await?;
    }
    let rows: Vec<_> = chunk
        .item_ids
        .iter()
        .map(|id| values! { tag_id: tag_id, taggable_id: *id, taggable_type: item_model })
        .collect();
    db::table("taggables").insert_or_ignore(rows).await?;
    Ok(())
}
