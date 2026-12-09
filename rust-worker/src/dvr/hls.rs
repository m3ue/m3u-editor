//! `DvrHlsDownloaderService`: a finished recording's HLS manifest and segments, pulled from
//! m3u-proxy over HTTP. The proxy writes them inside its own container, so rather than share a
//! volume the editor mirrors them from `/broadcast/<id>/live.m3u8` and
//! `/broadcast/<id>/segment/<file>` into `live/<recording uuid>/` on the DVR disk.

use std::path::{Path, PathBuf};
use std::time::Duration;

use laravel::http::client::{self, PendingRequest};
use laravel::stream::StreamExt;
use laravel::time::ToSpan;
use tokio::io::AsyncWriteExt;

use super::recording::Recording;
use crate::proxy::client::{api_base_url, api_token};

/// How many times, and how far apart, the manifest is fetched while it settles.
#[derive(Clone, Copy, Debug)]
pub struct ManifestPolling {
    pub attempts: u32,
    pub delay: Duration,
}

impl ManifestPolling {
    /// The editor's: up to 30 fetches, 2 seconds apart.
    pub const PROXY: Self = Self {
        attempts: 30,
        delay: Duration::from_secs(2),
    };
}

/// `download()`: the manifest and every segment it lists, under `dir` (the recording's
/// `live/<uuid>` directory on its disk). Returns the local `live.m3u8`.
pub async fn download(recording: &Recording, dir: &Path, polling: ManifestPolling) -> Result<PathBuf, String> {
    let Some(network_id) = recording.proxy_network_id.as_deref().filter(|id| !id.is_empty()) else {
        return Err("Cannot download HLS: recording has no proxy_network_id".into());
    };
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|_| format!("Could not create local HLS directory: {}", dir.display()))?;

    let segments = download_manifest(network_id, dir, polling).await?;
    if segments.is_empty() {
        return Err(format!("HLS manifest for broadcast {network_id} contained no segments"));
    }

    tracing::info!(
        recording_id = recording.id,
        network_id,
        segment_count = segments.len(),
        local_dir = %dir.display(),
        "DVR HLS download: starting"
    );
    for segment in &segments {
        download_segment(network_id, segment, dir).await?;
    }
    tracing::info!(
        recording_id = recording.id,
        network_id,
        segment_count = segments.len(),
        "DVR HLS download: complete"
    );
    Ok(dir.join("live.m3u8"))
}

/// `rtrim($proxy->getApiBaseUrl(), '/')`
fn base_url() -> String {
    api_base_url().unwrap_or_default().trim_end_matches('/').to_owned()
}

/// A request with the proxy's token header when one is configured.
fn authorized(request: PendingRequest, seconds: i64) -> PendingRequest {
    let request = request.timeout(seconds.seconds());
    match api_token() {
        Some(token) => request.header("X-API-Token", token),
        None => request,
    }
}

/// `downloadManifest()`: `live.m3u8`, else the proxy's in-progress `live.m3u8.tmp`, saved
/// under the same name locally. Returns the segment names it lists.
async fn download_manifest(network_id: &str, dir: &Path, polling: ManifestPolling) -> Result<Vec<String>, String> {
    let base = base_url();
    let manifest_url = format!("{base}/broadcast/{network_id}/live.m3u8");
    let segments = fetch_until_stable(&manifest_url, &dir.join("live.m3u8"), polling).await;
    let segments = match segments {
        Some(segments) => Some(segments),
        None => {
            tracing::warn!(network_id, "DVR HLS download: live.m3u8 not ready, trying .tmp variant");
            let tmp_url = format!("{base}/broadcast/{network_id}/live.m3u8.tmp");
            fetch_until_stable(&tmp_url, &dir.join("live.m3u8.tmp"), polling).await
        }
    };
    segments.ok_or_else(|| format!("HLS manifest for broadcast {network_id} could not be fetched after retries"))
}

/// `fetchManifestUntilStable()`: the manifest fetched until two fetches in a row match (a
/// manually stopped recording may never get `#EXT-X-ENDLIST`), saving each to `save_path`.
/// The last one fetched when it never settles; `None` when none could be fetched.
async fn fetch_until_stable(url: &str, save_path: &Path, polling: ManifestPolling) -> Option<Vec<String>> {
    let mut last_content: Option<String> = None;
    let mut consecutive_empty = 0;
    let attempts = polling.attempts;

    for attempt in 0..attempts {
        let last_attempt = attempt + 1 >= attempts;
        let response = authorized(client::get(url), 15).await;
        let body = match response {
            Ok(response) if response.successful() => Some(response.text().into_owned()),
            // A connection error is a failed request too
            _ => None,
        };
        let Some(body) = body.filter(|body| body.contains('\n')) else {
            if last_attempt {
                return None;
            }
            laravel::task::sleep(polling.delay).await;
            continue;
        };

        if tokio::fs::write(save_path, &body).await.is_err() {
            return None;
        }
        let segments = segment_lines(&body);

        if last_content.as_deref() == Some(body.as_str()) {
            tracing::debug!(
                url,
                attempts = attempt + 1,
                segment_count = segments.len(),
                "DVR HLS download: manifest stabilized"
            );
            return Some(segments);
        }

        if segments.is_empty() {
            consecutive_empty += 1;
            if consecutive_empty >= 5 {
                tracing::debug!(
                    url,
                    attempts = attempt + 1,
                    "DVR HLS download: manifest consistently empty, continuing anyway"
                );
            }
        } else {
            consecutive_empty = 0;
        }
        tracing::debug!(
            url,
            attempt = attempt + 1,
            segment_count = segments.len(),
            "DVR HLS download: manifest not yet stable, retrying"
        );
        last_content = Some(body);
        if !last_attempt {
            laravel::task::sleep(polling.delay).await;
        }
    }

    last_content.map(|content| segment_lines(&content))
}

/// `downloadSegment()`: one segment, streamed to its file.
async fn download_segment(network_id: &str, segment: &str, dir: &Path) -> Result<(), String> {
    let url = format!("{}/broadcast/{network_id}/segment/{segment}", base_url());
    let response = authorized(client::get(url), 60)
        .stream()
        .await
        .map_err(|error| format!("Failed to download segment {segment} from proxy: {error}"))?;
    if !response.successful() {
        return Err(format!(
            "Failed to download segment {segment} from proxy: HTTP {}",
            response.status().as_u16()
        ));
    }

    let path = dir.join(segment);
    let write_error = || format!("Could not write segment to: {}", path.display());
    let mut file = tokio::fs::File::create(&path).await.map_err(|_| write_error())?;
    let mut chunks = response.chunks();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|error| format!("Failed to download segment {segment} from proxy: {error}"))?;
        file.write_all(&chunk).await.map_err(|_| write_error())?;
    }
    file.flush().await.map_err(|_| write_error())?;
    Ok(())
}

/// `parseSegmentLines()`: the manifest's lines that aren't blank or tags.
pub fn segment_lines(body: &str) -> Vec<String> {
    body.split('\n')
        .map(crate::support::strings::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect()
}
