//! `M3uProxyService::resolveFailoverUrl()` and `resolveEpisodeFailoverUrl()`: the proxy asks
//! which failover to try next when a stream fails, and gets the first one that isn't already
//! tried, marked failing, the current URL, or on a playlist at capacity, with the metadata
//! that charges the stream to that failover's playlist (#1896).

use laravel::redis;
use serde_json::{Value, json};

use super::client;
use super::playlist::{Loaded, Streaming};
use super::source::{self, StreamChannel, StreamEpisode};
use crate::playlist::output::Kind;
use crate::support::app_time;
use crate::support::json as php;
use crate::support::network_guard;
use crate::support::settings::GeneralSettings;

/// A failover lookup's inputs.
pub struct Lookup<'a> {
    pub playlist_uuid: &'a str,
    /// The playlist the stream was opened through (`context_playlist_uuid`), which its
    /// failover URLs are built for. `playlist_uuid` moves to each failover's own playlist
    /// as the proxy switches (#1896), so an alias's URLs would lose its rewrite.
    pub context_uuid: &'a str,
    /// The provider playlist the stream plays from (`source_playlist_uuid`), when known.
    pub source_uuid: Option<&'a str>,
    pub current_url: &'a str,
    pub index: i64,
    pub status_code: Option<i64>,
}

/// The fail condition settings.
struct FailConditions {
    enabled: bool,
    codes: Vec<String>,
    timeout_minutes: i64,
}

impl FailConditions {
    fn load(settings: &GeneralSettings) -> Self {
        Self {
            enabled: settings.bool("failover_fail_conditions_enabled", false),
            codes: match settings.value("failover_fail_conditions") {
                Some(Value::Array(codes)) => codes
                    .iter()
                    .filter_map(|code| code.as_str().map(str::to_owned))
                    .collect(),
                _ => Vec::new(),
            },
            timeout_minutes: settings.value("failover_fail_conditions_timeout").map_or(5, php::int),
        }
    }

    /// The status code is one the user marked as a failure.
    fn matches(&self, status_code: Option<i64>) -> bool {
        self.enabled && status_code.is_some_and(|code| code != 0 && self.codes.contains(&code.to_string()))
    }
}

/// The editor's `playlist_invalid` hash on its default Redis connection.
fn invalid_key() -> String {
    let prefix = crate::config::editor()
        .redis_prefix
        .unwrap_or_else(|| "m3u_editor_database_".into());
    format!("{prefix}playlist_invalid")
}

async fn invalid_until(uuid: &str) -> Option<i64> {
    let connection = redis::default_connection().ok()?;
    let value: Option<String> = connection
        .eval("return redis.call('hget', KEYS[1], ARGV[1])")
        .key(invalid_key())
        .arg(uuid)
        .await
        .ok()?;
    value
        .filter(|value| !value.is_empty() && value != "0")
        .map(|value| crate::support::numbers::int(&value))
}

async fn mark_invalid(uuid: &str, expires_at: i64) {
    if let Ok(connection) = redis::default_connection() {
        let _: laravel::Result<()> = connection
            .eval("redis.call('hset', KEYS[1], ARGV[1], ARGV[2])")
            .key(invalid_key())
            .arg(uuid)
            .arg(expires_at)
            .await;
    }
}

/// `markPlaylistInvalidForFailover()`: index 0 is the original playlist failing, a higher
/// one the failover before it. A custom or merged playlist has no account of its own to
/// cool down, so its source playlist is the one failing (#1974).
async fn mark_failing(
    failover_playlists: &[Option<String>],
    lookup: &Lookup<'_>,
    context: Option<&Streaming>,
    conditions: &FailConditions,
) {
    let expires_at = app_time::instant().as_second() + conditions.timeout_minutes * 60;
    if lookup.index <= 0 {
        let wrapped = context.is_some_and(|context| matches!(context.playlist.kind, Kind::Custom | Kind::Merged));
        let failing = lookup.source_uuid.filter(|_| wrapped).unwrap_or(lookup.playlist_uuid);
        mark_invalid(failing, expires_at).await;
        tracing::info!(
            playlist_uuid = failing,
            status_code = lookup.status_code,
            timeout_minutes = conditions.timeout_minutes,
            "Marked original playlist as invalid due to fail condition"
        );
        return;
    }
    let failed = usize::try_from(lookup.index - 1).ok();
    if let Some(Some(uuid)) = failed.and_then(|index| failover_playlists.get(index)) {
        mark_invalid(uuid, expires_at).await;
        tracing::info!(
            playlist_uuid = uuid.as_str(),
            failover_index = lookup.index - 1,
            status_code = lookup.status_code,
            "Marked failover playlist as invalid due to fail condition"
        );
    }
}

/// Whether a failover's playlist can take it: no limit, or room under it.
async fn has_room(playlist: &Streaming) -> bool {
    playlist.available_streams == 0
        || client::count_by_metadata("playlist_uuid", playlist.uuid()).await < playlist.available_streams
}

/// The failover picked: its URL and the playlists it streams from.
struct Next {
    url: String,
    playlist_uuid: String,
    source_playlist_uuid: Option<String>,
}

/// `{"next_url": ..., "metadata"?: ...}`. The metadata is what the proxy merges into the
/// stream's once it switches: the playlist the stream counts against (`playlist_uuid`, which
/// the capacity checks count by), its source playlist, and no provider profile, since a
/// failover's URL isn't a profile's. The `original_*` keys and `id` stay, so viewers keep
/// sharing the stream and the next lookup walks the same failover list.
fn answer(next: Option<Next>) -> Value {
    match next {
        Some(next) => json!({
            "next_url": next.url,
            "metadata": {
                "playlist_uuid": next.playlist_uuid,
                "source_playlist_uuid": next.source_playlist_uuid,
                "provider_profile_id": null,
            },
        }),
        None => json!({ "next_url": null }),
    }
}

fn failed(message: String) -> Value {
    json!({ "next_url": null, "error": message })
}

/// `resolveFailoverUrl()`.
pub async fn resolve_channel(channel_id: i64, lookup: Lookup<'_>) -> Value {
    match resolve_channel_inner(channel_id, &lookup).await {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(
                channel_id,
                playlist_uuid = lookup.playlist_uuid,
                failover_index = lookup.index,
                status_code = lookup.status_code,
                "Error resolving failover URL"
            );
            failed(error.to_string())
        }
    }
}

async fn resolve_channel_inner(channel_id: i64, lookup: &Lookup<'_>) -> laravel::Result<Value> {
    let Some(channel) = StreamChannel::find(channel_id, false).await? else {
        return Ok(failed(format!(
            "No query results for model [App\\Models\\Channel] {channel_id}"
        )));
    };
    let context = context_playlist(lookup.context_uuid).await?;
    let settings = GeneralSettings::load().await?;
    let conditions = FailConditions::load(&settings);

    let mut loaded = Loaded::default();
    let mut failovers = Vec::new();
    for failover in StreamChannel::failovers(channel.id()).await? {
        let failover = failover.as_selected_failover();
        let playlist = failover.effective_playlist_in(&mut loaded).await?;
        failovers.push((failover, playlist));
    }

    // The proxy's index counts switches, not positions in the list, so it falls behind
    // whenever a candidate is skipped. Advance past the candidate that is actually playing.
    let mut index = lookup.index;
    if !channel.is_vod.unwrap_or(false)
        && !lookup.current_url.is_empty()
        && let Some(current) = current_failover(&failovers, lookup, context.as_ref()).await?
    {
        index = current as i64 + 1;
    }
    let lookup = &Lookup { index, ..*lookup };

    if conditions.matches(lookup.status_code) {
        let uuids: Vec<Option<String>> = failovers
            .iter()
            .map(|(_, playlist)| playlist.as_ref().map(|playlist| playlist.uuid().to_owned()))
            .collect();
        mark_failing(&uuids, lookup, context.as_ref(), &conditions).await;
    }

    let mut next = None;
    for (index, (failover, playlist)) in failovers.iter().enumerate() {
        let Some(playlist) = playlist else {
            continue;
        };
        if (index as i64) < lookup.index || skipped_as_failing(playlist, &conditions).await {
            continue;
        }
        let url = source::channel_url(failover, &context.as_ref().unwrap_or(playlist).playlist).await?;
        if url == lookup.current_url {
            continue;
        }
        let origins = network_guard::stream_origins(Some(failover.row.user_id)).await;
        if network_guard::check_stream_source(&url, origins.as_deref())
            .await
            .is_err()
        {
            continue;
        }
        if has_room(playlist).await {
            let source_playlist_uuid = match failover.row.playlist_id {
                Some(id) => Streaming::find_in(&mut loaded, Kind::Standard, id)
                    .await?
                    .map(|source| source.uuid().to_owned()),
                None => None,
            };
            next = Some(Next {
                url,
                playlist_uuid: playlist.uuid().to_owned(),
                source_playlist_uuid,
            });
            break;
        }
        tracing::debug!(
            playlist_uuid = playlist.uuid(),
            channel_id = failover.id(),
            "Failover URL playlist at capacity, skipping"
        );
    }

    if next.is_none() && channel.aio_integration_id.is_some() && crate::xtream::features::aiostreams_config_enabled() {
        resolve_aio_later("channel", channel.id()).await;
    }
    Ok(answer(next))
}

/// `findCurrentFailoverCandidate()`: the position of the failover the proxy is playing, or
/// `None` when the current URL isn't a failover (the primary is playing). The one playing
/// can't come before the proxy's index, since skips only push it further along, so the
/// search starts there, and the earliest match settles duplicate URLs.
async fn current_failover(
    failovers: &[(StreamChannel, Option<Streaming>)],
    lookup: &Lookup<'_>,
    context: Option<&Streaming>,
) -> laravel::Result<Option<usize>> {
    for (index, (failover, playlist)) in failovers.iter().enumerate() {
        let Some(playlist) = playlist else {
            continue;
        };
        if (index as i64) < lookup.index {
            continue;
        }
        if source::channel_url(failover, &context.unwrap_or(playlist).playlist).await? == lookup.current_url {
            return Ok(Some(index));
        }
    }
    Ok(None)
}

/// `resolveEpisodeFailoverUrl()`.
pub async fn resolve_episode(episode_id: i64, lookup: Lookup<'_>) -> Value {
    match resolve_episode_inner(episode_id, &lookup).await {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(
                episode_id,
                playlist_uuid = lookup.playlist_uuid,
                failover_index = lookup.index,
                status_code = lookup.status_code,
                "Error resolving episode failover URL"
            );
            failed(error.to_string())
        }
    }
}

async fn resolve_episode_inner(episode_id: i64, lookup: &Lookup<'_>) -> laravel::Result<Value> {
    let Some(episode) = StreamEpisode::find(episode_id).await? else {
        return Ok(failed(format!(
            "No query results for model [App\\Models\\Episode] {episode_id}"
        )));
    };
    let context = context_playlist(lookup.context_uuid).await?;
    let settings = GeneralSettings::load().await?;
    let conditions = FailConditions::load(&settings);

    let mut loaded = Loaded::default();
    let mut failovers = Vec::new();
    for failover in StreamEpisode::failovers(episode.id()).await? {
        let playlist = failover.playlist_in(&mut loaded).await?;
        failovers.push((failover, playlist));
    }
    if conditions.matches(lookup.status_code) {
        let uuids: Vec<Option<String>> = failovers
            .iter()
            .map(|(_, playlist)| playlist.as_ref().map(|playlist| playlist.uuid().to_owned()))
            .collect();
        mark_failing(&uuids, lookup, context.as_ref(), &conditions).await;
    }

    let mut next = None;
    for (index, (failover, playlist)) in failovers.iter().enumerate() {
        let Some(playlist) = playlist else {
            continue;
        };
        if (index as i64) < lookup.index || skipped_as_failing(playlist, &conditions).await {
            continue;
        }
        let url = source::episode_url(failover, &context.as_ref().unwrap_or(playlist).playlist).await?;
        if url == lookup.current_url {
            continue;
        }
        let origins = network_guard::stream_origins(failover.row.user_id).await;
        if network_guard::check_stream_source(&url, origins.as_deref())
            .await
            .is_err()
        {
            continue;
        }
        if has_room(playlist).await {
            next = Some(Next {
                url,
                playlist_uuid: playlist.uuid().to_owned(),
                source_playlist_uuid: Some(playlist.uuid().to_owned()),
            });
            break;
        }
        tracing::debug!(
            playlist_uuid = playlist.uuid(),
            episode_id = failover.id(),
            "Failover URL playlist at capacity, skipping"
        );
    }

    let custom = episode.row.is_custom;
    if next.is_none()
        && custom
        && episode
            .row
            .aio_item_id
            .as_deref()
            .is_some_and(|id| !id.is_empty() && id != "0")
        && crate::xtream::features::aiostreams_config_enabled()
    {
        resolve_aio_later("episode", episode.id()).await;
    }
    Ok(answer(next))
}

/// The stream's own playlist context (`resolvePlaylistByUuid()`), when it named one.
async fn context_playlist(uuid: &str) -> laravel::Result<Option<Streaming>> {
    if uuid.is_empty() || uuid == "0" {
        return Ok(None);
    }
    Streaming::resolve(uuid).await
}

/// A failover's playlist marked failing by a fail condition that hasn't expired.
async fn skipped_as_failing(playlist: &Streaming, conditions: &FailConditions) -> bool {
    if !conditions.enabled {
        return false;
    }
    invalid_until(playlist.uuid())
        .await
        .is_some_and(|until| app_time::instant().as_second() < until)
}

/// `ResolveAioStreamsChannel::dispatch()` / `ResolveAioStreamsEpisode::dispatch()`: fresh
/// candidates for the next attempt.
async fn resolve_aio_later(kind: &str, id: i64) {
    if let Err(error) = crate::jobs::queue_aiostreams_resolution(kind, id).await {
        tracing::warn!(kind, id, error = %error, "Could not queue the AIOStreams re-resolution");
    }
}

/// "Clear failed playlists": forgets every playlist marked invalid for failover
/// (`Redis::hlen()`, then `Redis::del()`), returning how many there were.
pub async fn clear_invalid_playlists() -> laravel::Result<i64> {
    let connection = redis::default_connection()?;
    let count: i64 = connection
        .eval("local count = redis.call('hlen', KEYS[1]) if count > 0 then redis.call('del', KEYS[1]) end return count")
        .key(invalid_key())
        .await?;
    Ok(count)
}
