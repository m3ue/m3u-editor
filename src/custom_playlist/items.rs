//! The custom playlist add/detach jobs (`AddItemsToCustomPlaylist`, `AddGroupsToCustomPlaylist`,
//! `DetachItemsFromCustomPlaylist`): their Spatie tags resolved and attached first, then
//! `AddItemsToCustomPlaylistChunk` and `DetachItemsFromCustomPlaylistChunk` for every chunk they
//! build, run in parallel as their batch is, and the batch's `finally()` notification from the
//! counts.

use futures_util::{StreamExt, stream};
use laravel::db::{self, col, values};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::custom_playlist::auto_sync::{attach_tag, find_or_create_tag};
use crate::custom_playlist::group_sync::CUSTOM_PLAYLIST_MORPH;
use crate::notifications::Notification;
use crate::support::json as php_json;
use laravel::lang;

/// `PlaylistService::CUSTOM_PLAYLIST_CHUNK_SIZE`.
pub const CHUNK_SIZE: usize = 1000;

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

/// Takes the items out of the custom playlist and off its tags of their type (`detachTags()`
/// then the pivot's `detach()`). Returns how many pivot rows went.
pub async fn detach(
    custom_playlist_id: i64,
    kind: &str,
    item_ids: &[i64],
    playlist_tag_ids: &[i64],
) -> laravel::Result<u64> {
    let (pivot, related, item_model) = meta(kind);
    if !playlist_tag_ids.is_empty() {
        db::table("taggables")
            .filter(col("taggable_type").eq(item_model))
            .filter(col("taggable_id").is_in(item_ids.iter().copied()))
            .filter(col("tag_id").is_in(playlist_tag_ids.iter().copied()))
            .delete()
            .await?;
    }
    db::table(pivot)
        .filter(col("custom_playlist_id").eq(custom_playlist_id))
        .filter(col(related).is_in(item_ids.iter().copied()))
        .delete()
        .await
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
        detach(
            chunk.custom_playlist_id,
            &chunk.r#type,
            &chunk.item_ids,
            &playlist_tag_ids,
        )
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

/// The notification texts the editor's job sends along (`PlaylistService::processCustomPlaylistBatch()`).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Notice {
    pub user_id: i64,
    pub completed_title: String,
    pub completed_body: String,
    pub failed_title: String,
}

/// `PlaylistService::finishCustomPlaylistBatch()` with `notifyCustomPlaylistOperation()`.
pub async fn finish(notice: &Notice, counts: &Counts) -> laravel::Result<()> {
    let Some(user_id) = crate::notifications::existing_user(Some(notice.user_id)).await? else {
        return Ok(());
    };
    if counts.failed > 0 {
        Notification::danger()
            .title(&notice.failed_title)
            .body(lang::get!("Please view your notifications for details."))
            .broadcast(user_id)
            .await;
        Notification::danger()
            .title(&notice.failed_title)
            .body(lang::get!(
                ":failed of :total chunks failed to process. Check the logs for details.",
                failed = counts.failed,
                total = counts.total
            ))
            .send_to_database(user_id)
            .await?;
        return Ok(());
    }
    Notification::success()
        .title(&notice.completed_title)
        .body(&notice.completed_body)
        .send_to(user_id)
        .await
}

/// What an add/detach job was queued with: the items (or, for `AddGroupsToCustomPlaylist`, the
/// groups or categories), the custom playlist and the form's `mode`, `category` and
/// `new_category`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub user_id: i64,
    pub custom_playlist_id: i64,
    pub ids: Vec<i64>,
    #[serde(default)]
    pub data: Value,
    /// `channel` or `series`.
    #[serde(default = "default_type")]
    pub r#type: String,
}

/// Which of the editor's jobs a [`Request`] stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    AddItems,
    AddGroups,
    Detach,
}

impl Operation {
    /// The completed title and body and the failed title the job hands its batch.
    fn texts(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Operation::AddItems | Operation::AddGroups => (
                "Items added to custom playlist",
                "The selected items have been added to the chosen custom playlist.",
                "Failed to add items to custom playlist",
            ),
            Operation::Detach => (
                "Items detached from custom playlist",
                "The selected items have been detached from the custom playlist.",
                "Failed to detach items from custom playlist",
            ),
        }
    }

    /// The job's chunks, its tags resolved and attached first.
    pub async fn chunks(self, request: &Request) -> laravel::Result<Vec<Chunk>> {
        match self {
            Operation::AddItems => add_items_chunks(request).await,
            Operation::AddGroups => add_groups_chunks(request).await,
            Operation::Detach => detach_chunks(request).await,
        }
    }

    pub fn notice(self, user_id: i64) -> Notice {
        let (completed_title, completed_body, failed_title) = self.texts();
        Notice {
            user_id,
            completed_title: lang::get!(completed_title),
            completed_body: lang::get!(completed_body),
            failed_title: lang::get!(failed_title),
        }
    }
}

/// The custom playlist's `uuid` and the tag type of the request's items
/// (`resolveCustomPlaylistRelationMeta()`'s `tagType`).
fn tag_type(uuid: &str, kind: &str) -> String {
    if kind == "series" {
        format!("{uuid}-category")
    } else {
        uuid.to_owned()
    }
}

/// `User::findOrFail()` then `CustomPlaylist::findOrFail()`: the playlist's uuid.
async fn find_playlist(request: &Request) -> laravel::Result<String> {
    let user = db::table("users")
        .filter(col("id").eq(request.user_id))
        .exists()
        .await?;
    if !user {
        return Err(laravel::Error::msg(format!(
            "No query results for model [App\\Models\\User] {}",
            request.user_id
        )));
    }
    db::table("custom_playlists")
        .filter(col("id").eq(request.custom_playlist_id))
        .value::<String>("uuid")
        .await?
        .ok_or_else(|| {
            laravel::Error::msg(format!(
                "No query results for model [App\\Models\\CustomPlaylist] {}",
                request.custom_playlist_id
            ))
        })
}

/// `PlaylistService::resolveSharedTagForMode()`: the tag a `select` or `create` request names,
/// found or created and attached to the playlist. None for `original` (each item's own group
/// names its tag) or when no name was given.
async fn shared_tag(request: &Request, tag_type: &str) -> laravel::Result<Option<i64>> {
    let mode = mode(request);
    let name = match mode.as_str() {
        "select" => request.data.get("category"),
        "create" => request.data.get("new_category"),
        _ => None,
    };
    let Some(name) = name.filter(|name| !name.is_null()) else {
        return Ok(None);
    };
    let name = php_json::to_string(name);
    if mode == "original" || name.trim().is_empty() {
        return Ok(None);
    }
    let tag = find_or_create_tag(&name, tag_type).await?;
    attach_tag(request.custom_playlist_id, tag).await?;
    Ok(Some(tag))
}

/// `$data['mode'] ?? 'select'`.
fn mode(request: &Request) -> String {
    match request.data.get("mode") {
        None | Some(Value::Null) => "select".into(),
        Some(mode) => php_json::to_string(mode),
    }
}

fn chunks_of(request: &Request, kind: &str, ids: &[i64], tag_id: Option<i64>) -> Vec<Chunk> {
    ids.chunks(CHUNK_SIZE)
        .map(|ids| Chunk {
            kind: kind.into(),
            custom_playlist_id: request.custom_playlist_id,
            item_ids: ids.to_vec(),
            tag_id: if kind == "add" { tag_id } else { None },
            r#type: request.r#type.clone(),
        })
        .collect()
}

/// `AddItemsToCustomPlaylist::handle()`'s chunks: every item under the shared tag, or (in
/// `original` mode) under its own group or category name, bucketed across the whole selection
/// in the order the names first appear, then the items without one untagged.
pub async fn add_items_chunks(request: &Request) -> laravel::Result<Vec<Chunk>> {
    let uuid = find_playlist(request).await?;
    let tag_type = tag_type(&uuid, &request.r#type);
    let shared = shared_tag(request, &tag_type).await?;
    if mode(request) != "original" {
        return Ok(chunks_of(request, "add", &request.ids, shared));
    }

    let mut by_name: Vec<(String, Vec<i64>)> = Vec::new();
    let mut untagged = Vec::new();
    for slice in request.ids.chunks(CHUNK_SIZE) {
        let names: std::collections::HashMap<i64, Option<String>> = if request.r#type == "series" {
            db::table("series")
                .join("categories", col("series.category_id").eq(col("categories.id")))
                .filter(col("series.id").is_in(slice.iter().copied()))
                .select(["series.id", "categories.name"])
                .get::<(i64, Option<String>)>()
                .await?
        } else {
            db::table("channels")
                .filter(col("id").is_in(slice.iter().copied()))
                .select(["id", "group"])
                .get::<(i64, Option<String>)>()
                .await?
        }
        .into_iter()
        .collect();
        for id in slice {
            match names.get(id).cloned().flatten() {
                Some(name) if !name.trim().is_empty() => {
                    match by_name.iter_mut().find(|(existing, _)| *existing == name) {
                        Some((_, ids)) => ids.push(*id),
                        None => by_name.push((name, vec![*id])),
                    }
                }
                _ => untagged.push(*id),
            }
        }
    }

    let mut chunks = Vec::new();
    for (name, ids) in by_name {
        let tag = find_or_create_tag(&name, &tag_type).await?;
        attach_tag(request.custom_playlist_id, tag).await?;
        chunks.extend(chunks_of(request, "add", &ids, Some(tag)));
    }
    chunks.extend(chunks_of(request, "add", &untagged, None));
    Ok(chunks)
}

/// `AddGroupsToCustomPlaylist::handle()`'s chunks: each group's (or category's) items by id,
/// under the shared tag or (in `original` mode) the group's own name. Missing groups, and
/// unnamed ones in `original` mode, are skipped.
pub async fn add_groups_chunks(request: &Request) -> laravel::Result<Vec<Chunk>> {
    let uuid = find_playlist(request).await?;
    let tag_type = tag_type(&uuid, &request.r#type);
    let shared = shared_tag(request, &tag_type).await?;
    let original = mode(request) == "original";
    let (groups, items, key) = if request.r#type == "series" {
        ("categories", "series", "category_id")
    } else {
        ("groups", "channels", "group_id")
    };

    let mut chunks = Vec::new();
    for group_id in &request.ids {
        let Some((name, name_internal)) = db::table(groups)
            .filter(col("id").eq(*group_id))
            .select(["name", "name_internal"])
            .first::<(Option<String>, Option<String>)>()
            .await?
        else {
            continue;
        };
        let mut tag = shared;
        if original {
            // `$group->name ?? $group->name_internal ?? null`
            let Some(name) = name.or(name_internal).filter(|name| !name.trim().is_empty()) else {
                continue;
            };
            let found = find_or_create_tag(&name, &tag_type).await?;
            attach_tag(request.custom_playlist_id, found).await?;
            tag = Some(found);
        }
        // `chunkById()` over the group's item ids
        let mut after = 0_i64;
        loop {
            let ids: Vec<i64> = db::table(items)
                .filter(col(key).eq(*group_id))
                .filter(col("id").gt(after))
                .order_by(col("id"))
                .limit(CHUNK_SIZE as u64)
                .pluck::<i64>("id")
                .await?;
            let Some(&last) = ids.last() else {
                break;
            };
            after = last;
            let full = ids.len() == CHUNK_SIZE;
            chunks.extend(chunks_of(request, "add", &ids, tag));
            if !full {
                break;
            }
        }
    }
    Ok(chunks)
}

/// `DetachItemsFromCustomPlaylist::handle()`'s chunks.
pub async fn detach_chunks(request: &Request) -> laravel::Result<Vec<Chunk>> {
    find_playlist(request).await?;
    Ok(chunks_of(request, "detach", &request.ids, None))
}

/// `PlaylistService::dispatchCustomPlaylistBatch()`'s options: the chunks with the playlist's
/// tag ids of the item type (read after the job attached its tags), or None for no chunks.
pub async fn batch_options(request: &Request, chunks: Vec<Chunk>) -> laravel::Result<Option<Options>> {
    if chunks.is_empty() {
        return Ok(None);
    }
    let uuid = db::table("custom_playlists")
        .filter(col("id").eq(request.custom_playlist_id))
        .value::<String>("uuid")
        .await?;
    let playlist_tag_ids = match uuid {
        Some(uuid) => {
            db::table("tags")
                .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
                .filter(col("taggables.taggable_id").eq(request.custom_playlist_id))
                .filter(col("taggables.taggable_type").eq(CUSTOM_PLAYLIST_MORPH))
                .filter(col("tags.type").eq(tag_type(&uuid, &request.r#type)))
                .pluck::<i64>("tags.id")
                .await?
        }
        None => Vec::new(),
    };
    Ok(Some(Options {
        chunks,
        playlist_tag_ids,
        batch_concurrency: crate::config::editor().queue_max_processes(),
    }))
}

/// The job's `failed()`: `notifyCustomPlaylistOperation()` with the error in the bell.
pub async fn notify_failed(operation: Operation, user_id: i64, error: &str) -> laravel::Result<()> {
    let Some(user_id) = crate::notifications::existing_user(Some(user_id)).await? else {
        return Ok(());
    };
    let title = operation.notice(user_id).failed_title;
    Notification::danger()
        .title(&title)
        .body(lang::get!("Please view your notifications for details."))
        .broadcast(user_id)
        .await;
    Notification::danger()
        .title(&title)
        .body(error)
        .send_to_database(user_id)
        .await?;
    Ok(())
}

/// A [`Notice`] as the job's batch context carries it.
pub fn notice_context(notice: &Notice) -> Value {
    json!({
        "userId": notice.user_id,
        "completedTitle": notice.completed_title,
        "completedBody": notice.completed_body,
        "failedTitle": notice.failed_title,
    })
}
