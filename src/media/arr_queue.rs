//! The Download Queue (`App\Livewire\ArrQueueMonitor`): each enabled Sonarr and Radarr
//! integration's queue, merging the events its webhooks recorded with the live queue, plus the
//! media requests waiting for approval.

use std::collections::{BTreeMap, HashMap, HashSet};

use laravel::model::create;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel_rust_wayfinder::typescript;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::http::handlers::ui::resource::list::since;
use crate::media::arr::Arr;
use crate::models::{ArrIntegration, ArrQueueEvent, MediaRequest, PlaylistAuth};
use crate::support::{app_time, json as php, numbers};
use laravel::lang;

/// An integration's card.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct QueueGroup {
    pub id: i64,
    pub name: String,
    pub r#type: String,
    pub items: Vec<QueueItem>,
    /// The live queue didn't answer and nothing was recorded for it.
    pub error: bool,
}

/// A row of a card.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct QueueItem {
    pub title: String,
    pub status: String,
    pub progress: i64,
    pub quality: Option<String>,
    pub protocol: Option<String>,
    pub indexer: Option<String>,
    pub episode: Option<String>,
    pub size: i64,
    pub formatted_size: String,
    pub time_left: Option<String>,
    /// `webhook`, `snapshot`, `live` or `media_request`.
    pub source: String,
    /// How long ago the last event was.
    pub last_event: Option<String>,
    pub event_id: Option<i64>,
    pub media_request_id: Option<i64>,
    pub requested_by: Option<String>,
    pub can_dismiss: bool,
}

/// A live item without a recorded event, kept from one poll to the next so that once it
/// leaves the queue it's recorded as a completed snapshot (the component's `$queues` state).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LiveOrphan {
    pub download_id: String,
    pub title: String,
    pub quality: Option<String>,
    pub size: i64,
}

/// The orphans each integration's queue had on the last poll, by integration id.
pub type Orphans = BTreeMap<i64, Vec<LiveOrphan>>;

/// `resolveStatus()`: the tracked download state is more precise once a download completes.
pub fn resolve_status(status: &str, tracked_state: Option<&str>) -> String {
    match tracked_state {
        Some("importPending") => "import_pending",
        Some("importing") => "importing",
        Some("imported") => "imported",
        Some("failedPending") => "failed",
        _ => status,
    }
    .to_owned()
}

/// `formatBytes()`.
pub fn format_bytes(bytes: i64) -> String {
    let bytes_f = bytes as f64;
    if bytes <= 0 {
        "-".to_owned()
    } else if bytes >= 1_073_741_824 {
        format!("{} GB", numbers::number_format(bytes_f / 1_073_741_824.0, 2))
    } else if bytes >= 1_048_576 {
        format!("{} MB", numbers::number_format(bytes_f / 1_048_576.0, 2))
    } else {
        format!("{} KB", numbers::number_format(bytes_f / 1_024.0, 2))
    }
}

fn text(item: &Value, key: &str) -> Option<String> {
    item.get(key).filter(|value| !value.is_null()).map(php::to_string)
}

fn int(item: &Value, key: &str) -> i64 {
    item.get(key).map_or(0, php::int)
}

/// `$item['downloadId']`, when it's set (and truthy).
fn download_id(item: &Value) -> Option<String> {
    text(item, "downloadId").filter(|id| !id.is_empty() && id != "0")
}

/// The user's enabled integrations, by name.
pub async fn integrations(user_id: i64) -> laravel::Result<Vec<ArrIntegration>> {
    ArrIntegration::query()
        .filter(ArrIntegration::user_id.eq(user_id) & ArrIntegration::enabled.eq(true))
        .order_by(ArrIntegration::name)
        .get()
        .await
}

/// `loadQueues()`: every card, and the orphans to remember for the next poll.
pub async fn load(
    user_id: i64,
    previous: &Orphans,
    timezone: &TimeZone,
) -> laravel::Result<(Vec<QueueGroup>, Orphans)> {
    let integrations = integrations(user_id).await?;
    if integrations.is_empty() {
        return Ok((Vec::new(), Orphans::new()));
    }
    let ids: Vec<i64> = integrations.iter().map(|integration| integration.id).collect();
    let pending = MediaRequest::query()
        .filter(MediaRequest::arr_integration_id.is_in(ids) & MediaRequest::status.eq("pending"))
        .order_by(MediaRequest::requested_at)
        .get()
        .await?;
    let auth_ids: Vec<i64> = pending.iter().filter_map(|request| request.playlist_auth_id).collect();
    let auth_names: HashMap<i64, Option<String>> = if auth_ids.is_empty() {
        HashMap::new()
    } else {
        PlaylistAuth::query()
            .filter(PlaylistAuth::id.is_in(auth_ids))
            .get()
            .await?
            .into_iter()
            .map(|auth| (auth.id, auth.name))
            .collect()
    };

    // Every live queue at once, as the pooled requests were
    let lives = futures_util::future::join_all(integrations.iter().map(|integration| async move {
        match Arr::make(integration) {
            Ok(arr) => arr.live_queue().await.ok().flatten(),
            Err(_) => None,
        }
    }))
    .await;

    let now = app_time::instant();
    let wall_now = app_time::to_second(app_time::now(timezone));
    let mut groups = Vec::new();
    let mut orphans = Orphans::new();
    for (integration, live) in integrations.iter().zip(lives) {
        let live_error = live.is_none();
        let live_items = live.unwrap_or_default();
        let mut live_by_download_id: HashMap<String, &Value> = HashMap::new();
        for item in &live_items {
            if let Some(id) = download_id(item) {
                live_by_download_id.insert(id, item);
            }
        }

        let mut events = ArrQueueEvent::query()
            .filter(ArrQueueEvent::arr_integration_id.eq(integration.id))
            .order_by(ArrQueueEvent::last_event_at.desc())
            .get()
            .await?;
        let webhook_tracked: HashSet<String> = events
            .iter()
            .filter(|event| event.event_type != "CompletedSnapshot")
            .filter_map(|event| event.download_id.clone().filter(|id| !id.is_empty()))
            .collect();

        // Live orphans that vanished since the last poll, kept as completed snapshots. A queue
        // that couldn't be read says nothing about what left it
        for orphan in previous
            .get(&integration.id)
            .into_iter()
            .flatten()
            .filter(|_| !live_error)
        {
            if live_by_download_id.contains_key(&orphan.download_id) || webhook_tracked.contains(&orphan.download_id) {
                continue;
            }
            let snapshotted = events.iter().any(|event| {
                event.download_id.as_deref() == Some(orphan.download_id.as_str())
                    && event.event_type == "CompletedSnapshot"
            });
            if !snapshotted {
                let event = create!(ArrQueueEvent {
                    arr_integration_id: integration.id,
                    user_id,
                    download_id: Some(orphan.download_id.clone()),
                    external_id: None,
                    title: orphan.title.clone(),
                    event_type: "CompletedSnapshot",
                    status: "completed",
                    quality: orphan.quality.clone(),
                    size: orphan.size,
                    progress: 100,
                    last_event_at: wall_now,
                    created_at: Some(wall_now),
                    updated_at: Some(wall_now),
                })
                .await?;
                events.push(event);
            }
        }

        let last_event = |at: Timestamp| Some(since(at, now, timezone));
        let mut seen = HashSet::new();
        let mut items: Vec<QueueItem> = events
            .iter()
            .map(|event| {
                let live = event
                    .download_id
                    .as_ref()
                    .and_then(|id| live_by_download_id.get(id).copied());
                if let Some(id) = &event.download_id {
                    seen.insert(id.clone());
                }
                let status = match live {
                    Some(live) => resolve_status(
                        &text(live, "status").unwrap_or_default(),
                        text(live, "trackedDownloadState").as_deref(),
                    ),
                    None => resolve_status(&event.status, None),
                };
                let size = live.map_or(event.size, |live| int(live, "size"));
                let live_text = |key: &str| live.and_then(|live| text(live, key));
                QueueItem {
                    title: event.title.clone(),
                    can_dismiss: matches!(
                        status.as_str(),
                        "imported" | "completed" | "failed" | "monitored" | "manual_required"
                    ),
                    status,
                    progress: live.map_or(i64::from(event.progress), |live| int(live, "progress")),
                    quality: event.quality.clone().or_else(|| live_text("quality")),
                    protocol: live_text("protocol"),
                    indexer: live_text("indexer"),
                    episode: live_text("episode"),
                    size,
                    formatted_size: format_bytes(size),
                    time_left: live_text("timeLeft"),
                    source: if event.event_type == "CompletedSnapshot" {
                        "snapshot"
                    } else {
                        "webhook"
                    }
                    .to_owned(),
                    last_event: last_event(event.last_event_at),
                    event_id: Some(event.id),
                    media_request_id: None,
                    requested_by: None,
                }
            })
            .collect();

        // Live items no event covers (downloads started before the webhooks were set up)
        let mut remembered = Vec::new();
        for item in &live_items {
            let id = download_id(item);
            if id.as_ref().is_some_and(|id| seen.contains(id)) {
                continue;
            }
            let size = int(item, "size");
            if let Some(id) = &id {
                remembered.push(LiveOrphan {
                    download_id: id.clone(),
                    title: text(item, "title").unwrap_or_default(),
                    quality: text(item, "quality"),
                    size,
                });
            }
            items.push(QueueItem {
                title: text(item, "title").unwrap_or_default(),
                status: resolve_status(
                    &text(item, "status").unwrap_or_default(),
                    text(item, "trackedDownloadState").as_deref(),
                ),
                progress: int(item, "progress"),
                quality: text(item, "quality"),
                protocol: text(item, "protocol"),
                indexer: text(item, "indexer"),
                episode: text(item, "episode"),
                size,
                formatted_size: format_bytes(size),
                time_left: text(item, "timeLeft"),
                source: "live".to_owned(),
                last_event: None,
                event_id: None,
                media_request_id: None,
                requested_by: None,
                can_dismiss: false,
            });
        }
        // An unreadable queue keeps the last poll's orphans for the next one to compare
        if live_error {
            remembered = previous.get(&integration.id).cloned().unwrap_or_default();
        }
        orphans.insert(integration.id, remembered);

        for request in pending
            .iter()
            .filter(|request| request.arr_integration_id == integration.id)
        {
            let requested_by = request
                .playlist_auth_id
                .and_then(|id| auth_names.get(&id).cloned().flatten())
                .unwrap_or_else(|| lang::get!("Guest"));
            items.push(QueueItem {
                title: request.title.clone(),
                status: "pending_approval".to_owned(),
                progress: 0,
                quality: None,
                protocol: None,
                indexer: None,
                episode: (request.request_type == "episode").then(|| {
                    format!(
                        "S{:02}E{:02}",
                        request.season_number.unwrap_or(0),
                        request.episode_number.unwrap_or(0)
                    )
                }),
                size: 0,
                formatted_size: "-".to_owned(),
                time_left: None,
                source: "media_request".to_owned(),
                last_event: last_event(request.requested_at),
                event_id: None,
                media_request_id: Some(request.id),
                requested_by: Some(requested_by),
                can_dismiss: false,
            });
        }

        groups.push(QueueGroup {
            id: integration.id,
            name: integration.name.clone().unwrap_or_default(),
            r#type: integration.r#type.clone().unwrap_or_default(),
            items,
            error: live_error,
        });
    }
    Ok((groups, orphans))
}

/// `dismissItem()`: the user's recorded event removed.
pub async fn dismiss(user_id: i64, event_id: i64) -> laravel::Result<()> {
    ArrQueueEvent::query()
        .filter(ArrQueueEvent::id.eq(event_id) & ArrQueueEvent::user_id.eq(user_id))
        .delete()
        .await?;
    Ok(())
}

/// The user's pending request and its integration (`approveRequest()`'s lookups).
async fn pending_request(user_id: i64, request_id: i64) -> laravel::Result<Option<(MediaRequest, ArrIntegration)>> {
    let Some(request) = MediaRequest::query()
        .filter(MediaRequest::id.eq(request_id))
        .first()
        .await?
    else {
        return Ok(None);
    };
    if request.status != "pending" {
        return Ok(None);
    }
    let integration = ArrIntegration::query()
        .filter(ArrIntegration::id.eq(request.arr_integration_id) & ArrIntegration::user_id.eq(user_id))
        .first()
        .await?;
    Ok(integration.map(|integration| (request, integration)))
}

/// What reviewing a request did.
pub enum Reviewed {
    /// Not the user's, or no longer pending.
    Missing,
    /// Sent to the server (its name), or rejected.
    Done { title: String, server: String },
    /// The server refused it (why).
    Failed(String),
}

/// `approveRequest()`: the request sent to its server (an episode through Sonarr's
/// `requestEpisode()`), then approved.
pub async fn approve(user_id: i64, request_id: i64, timezone: &TimeZone) -> laravel::Result<Reviewed> {
    let Some((request, integration)) = pending_request(user_id, request_id).await? else {
        return Ok(Reviewed::Missing);
    };
    let arr = Arr::make(&integration)?;
    let payload = request.payload.as_object().cloned().unwrap_or_default();
    let sent = if request.request_type == "episode" {
        let number = |key: &str| payload.get(key).map_or(0, php::int);
        let quality_profile_id = payload
            .get("qualityProfileId")
            .filter(|value| !value.is_null())
            .map(php::int);
        let root_folder_path = payload
            .get("rootFolderPath")
            .filter(|value| !value.is_null())
            .map(php::to_string);
        match arr
            .request_episode(
                number("tvdbId"),
                number("seasonNumber"),
                number("episodeNumber"),
                quality_profile_id,
                root_folder_path,
            )
            .await
        {
            Ok(crate::media::arr::EpisodeRequested::SeriesAdded { series_id, title }) => {
                crate::jobs::RequestArrEpisode {
                    integration_id: integration.id,
                    sonarr_series_id: series_id,
                    season_number: number("seasonNumber"),
                    episode_number: number("episodeNumber"),
                    user_id: integration.user_id.unwrap_or(user_id),
                    show_title: title,
                }
                .dispatch()
                .await?;
                Ok(())
            }
            Ok(crate::media::arr::EpisodeRequested::Searched(_)) => Ok(()),
            Err(error) => Err(error),
        }
    } else {
        arr.add(&payload)
            .await
            .map(|_| ())
            .ok_or_else(|| lang::get!("Unknown error"))
    };
    if let Err(error) = sent {
        return Ok(Reviewed::Failed(error));
    }
    let server = integration.name.clone().unwrap_or_default();
    crate::xtream::requests::review(&request, true, user_id, Some(&server), timezone).await?;
    Ok(Reviewed::Done {
        title: request.title,
        server,
    })
}

/// `rejectRequest()`.
pub async fn reject(user_id: i64, request_id: i64, timezone: &TimeZone) -> laravel::Result<Reviewed> {
    let Some((request, integration)) = pending_request(user_id, request_id).await? else {
        return Ok(Reviewed::Missing);
    };
    let server = integration.name.clone().unwrap_or_default();
    crate::xtream::requests::review(&request, false, user_id, Some(&server), timezone).await?;
    Ok(Reviewed::Done {
        title: request.title,
        server,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bytes_as_the_monitor_did() {
        assert_eq!(format_bytes(0), "-");
        assert_eq!(format_bytes(2048), "2.00 KB");
        assert_eq!(format_bytes(5 * 1_048_576), "5.00 MB");
        assert_eq!(format_bytes(3 * 1_073_741_824 / 2), "1.50 GB");
    }

    #[test]
    fn tracked_state_wins_over_status() {
        assert_eq!(resolve_status("downloading", Some("importPending")), "import_pending");
        assert_eq!(resolve_status("downloading", Some("failedPending")), "failed");
        assert_eq!(resolve_status("queued", None), "queued");
    }
}
