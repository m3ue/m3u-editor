use laravel::queue::{Queueable, job};
use serde::Deserialize;
use serde_json::Value;

use crate::custom_playlist::items::{self, Counts, Notice, Operation, Options, Request};

/// The chunk batch of a custom playlist add or detach, and the batch's notification.
#[derive(Queueable)]
pub struct ProcessCustomPlaylistItems {
    pub options: Options,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "custom-playlist.items", tries = 1, timeout = 60.minutes())]
impl ProcessCustomPlaylistItems {
    async fn handle(self) -> laravel::Result<()> {
        let counts = items::run(&self.options).await;
        match Notice::deserialize(&self.context) {
            Ok(notice) => items::finish(&notice, &counts).await,
            Err(error) => {
                tracing::warn!("Custom playlist batch without its notification: {error}");
                Ok(())
            }
        }
    }
}

/// Queued by the editor's "Add to custom playlist" actions in place of `AddItemsToCustomPlaylist`.
#[derive(Queueable)]
pub struct AddItemsToCustomPlaylist {
    pub request: Request,
}

#[job(name = "custom-playlist.add-items", tries = 1, timeout = 15.minutes())]
impl AddItemsToCustomPlaylist {
    async fn handle(self) -> laravel::Result<()> {
        start(Operation::AddItems, &self.request).await
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        items::notify_failed(Operation::AddItems, self.request.user_id, &error.to_string()).await
    }
}

/// Queued by the editor's "Add groups to custom playlist" actions in place of
/// `AddGroupsToCustomPlaylist`.
#[derive(Queueable)]
pub struct AddGroupsToCustomPlaylist {
    pub request: Request,
}

#[job(name = "custom-playlist.add-groups", tries = 1, timeout = 15.minutes())]
impl AddGroupsToCustomPlaylist {
    async fn handle(self) -> laravel::Result<()> {
        start(Operation::AddGroups, &self.request).await
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        items::notify_failed(Operation::AddGroups, self.request.user_id, &error.to_string()).await
    }
}

/// Queued by the editor's "Detach from custom playlist" actions in place of
/// `DetachItemsFromCustomPlaylist`.
#[derive(Queueable)]
pub struct DetachItemsFromCustomPlaylist {
    pub request: Request,
}

#[job(name = "custom-playlist.detach-items", tries = 1, timeout = 15.minutes())]
impl DetachItemsFromCustomPlaylist {
    async fn handle(self) -> laravel::Result<()> {
        start(Operation::Detach, &self.request).await
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        items::notify_failed(Operation::Detach, self.request.user_id, &error.to_string()).await
    }
}

/// The job's chunks, then `PlaylistService::dispatchCustomPlaylistBatch()`: the batch queued,
/// or with no chunks the completed notification now.
async fn start(operation: Operation, request: &Request) -> laravel::Result<()> {
    let chunks = operation.chunks(request).await?;
    let notice = operation.notice(request.user_id);
    match items::batch_options(request, chunks).await? {
        Some(options) => {
            ProcessCustomPlaylistItems {
                options,
                context: items::notice_context(&notice),
            }
            .dispatch()
            .await?;
            Ok(())
        }
        None => items::finish(&notice, &Counts::default()).await,
    }
}
