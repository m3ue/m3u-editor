//! `MediaSourcePreferenceService`: a provider movie or episode matched to a media server item
//! streams that item instead, while the server can deliver it.

use serde_json::Value;

use super::media_server::Integration;
use super::playlist::Pool;
use super::source::{StreamChannel, StreamEpisode};
use crate::models::MediaSourceMatch;
use crate::support::{json as php, php_cache};

/// `MediaSourceMatchService::SUPPORTED_INTEGRATION_TYPES`.
const SUPPORTED: [&str; 4] = ["emby", "jellyfin", "plex", "local"];
/// `REACHABILITY_CACHE_TTL` and `REACHABILITY_FAILURE_CACHE_TTL`.
const REACHABLE_TTL: i64 = 60;
const UNREACHABLE_TTL: i64 = 30;

async fn prefers_media(playlist_id: Option<i64>) -> laravel::Result<bool> {
    Ok(Pool::find_some(playlist_id)
        .await?
        .is_some_and(|pool| pool.prefer_media_server_sources))
}

/// `resolveChannel()`: the media channel to stream for a provider movie, if any.
pub async fn resolve_channel(channel: &StreamChannel) -> laravel::Result<Option<StreamChannel>> {
    if !prefers_media(channel.row.playlist_id).await? || !channel.is_vod() {
        return Ok(None);
    }
    let Some(found) = MediaSourceMatch::query()
        .filter(MediaSourceMatch::channel_id.eq(channel.id()))
        .first()
        .await?
    else {
        return Ok(None);
    };
    let media = match found.media_channel_id {
        Some(id) => StreamChannel::find(id, false).await?,
        None => None,
    };
    let Some(media) = media.filter(|media| media.enabled) else {
        return Ok(None);
    };
    Ok(eligible(found.media_server_integration_id, media.row.info.as_ref())
        .await?
        .then_some(media))
}

/// `resolveEpisode()`.
pub async fn resolve_episode(episode: &StreamEpisode) -> laravel::Result<Option<StreamEpisode>> {
    if !prefers_media(Some(episode.row.playlist_id)).await? {
        return Ok(None);
    }
    let Some(found) = MediaSourceMatch::query()
        .filter(MediaSourceMatch::episode_id.eq(episode.id()))
        .first()
        .await?
    else {
        return Ok(None);
    };
    let media = match found.media_episode_id {
        Some(id) => StreamEpisode::find(id).await?,
        None => None,
    };
    let Some(media) = media.filter(|media| media.row.enabled) else {
        return Ok(None);
    };
    Ok(eligible(found.media_server_integration_id, media.row.info.as_ref())
        .await?
        .then_some(media))
}

/// `resolve()`'s integration checks and `isAvailable()`.
async fn eligible(integration_id: i64, info: Option<&Value>) -> laravel::Result<bool> {
    let Some(integration) = Integration::query().find(integration_id).await? else {
        return Ok(false);
    };
    if !integration.enabled || !SUPPORTED.contains(&integration.kind.as_str()) {
        return Ok(false);
    }
    let available = if integration.kind == "local" {
        local_file_readable(info)
    } else {
        reachable(&integration).await
    };
    if !available {
        tracing::info!(
            integration_id,
            "MediaSourcePreferenceService: media source unavailable, keeping provider stream"
        );
    }
    Ok(available)
}

/// `isLocalFileReadable()`: `info['media_server_id']` is the base64 file path.
fn local_file_readable(info: Option<&Value>) -> bool {
    let Some(encoded) = info
        .and_then(|info| info.get("media_server_id"))
        .and_then(Value::as_str)
        .filter(|encoded| !encoded.is_empty())
    else {
        return false;
    };
    // `base64_decode($encodedPath, true)`: strict, so anything outside the alphabet fails
    let strict = encoded
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'='));
    match super::upstream::php_base64_decode(encoded).filter(|path| strict && !path.is_empty()) {
        Some(path) => std::fs::File::open(path).is_ok(),
        None => false,
    }
}

/// `isMediaServerReachable()`: cached for a minute (half that after a failure).
async fn reachable(integration: &Integration) -> bool {
    let key = format!("media-server-reachable:{}", integration.id);
    if let Some(cached) = php_cache::get(&key).await {
        return php::truthy(&cached);
    }
    let reachable =
        matches!(integration.kind.as_str(), "emby" | "jellyfin" | "plex") && integration.is_reachable().await;
    php_cache::put(
        &key,
        &Value::Bool(reachable),
        if reachable { REACHABLE_TTL } else { UNREACHABLE_TTL },
    )
    .await;
    reachable
}
