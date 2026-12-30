//! `M3uProxyApiController`'s stream entry points (`channel()`, `channelPlayer()`,
//! `episode()`, `episodePlayer()`): the stream profile for the request, then a redirect to
//! the proxy URL `getChannelUrl()` / `getEpisodeUrl()` give.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

use super::media_source;
use super::playlist::Streaming;
use super::source::{StreamChannel, StreamEpisode};
use super::stream_profile::{self, StreamProfile};
use super::streams::{self, Failure, StreamRequest, TIMESHIFT_REDIRECT_MAX_AGE};
use super::timeshift;
use crate::support::json as php;

/// What a stream request ends with.
#[derive(Debug)]
pub enum Played {
    /// A redirect, cacheable by the client for this long when set.
    Redirect {
        url: String,
        max_age: Option<u32>,
    },
    Json(u16, Value),
    /// `abort(503, ...)`.
    Unavailable(&'static str),
    /// An uncaught exception (a 500).
    Error(laravel::Error),
    /// `findOrFail($id)` found nothing (a 404): the model and the id.
    NotFound(&'static str, i64),
}

impl From<Failure> for Played {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Unavailable(message) => Self::Unavailable(message),
            Failure::Error(error) => Self::Error(error),
        }
    }
}

impl From<laravel::Error> for Played {
    fn from(error: laravel::Error) -> Self {
        Self::Error(error)
    }
}

/// A client-selected transcoding profile (`client_stream_profile`, validated upstream).
#[derive(Debug, Clone, Copy)]
pub enum ClientProfile {
    /// `none`: direct proxy, without the playlist's profile.
    Direct,
    Id(i64),
}

/// The proxy controller's inputs beyond the stream request.
pub struct ProxyCall {
    pub id: i64,
    pub uuid: Option<String>,
    /// `$request->input('username', $request->header('X-Username'))`.
    pub username: Option<String>,
    pub playlist_auth_id: Option<i64>,
    pub client_profile: Option<ClientProfile>,
}

/// `appendClientId()`: a valid `client_id` carried onto the proxy URL.
fn append_client_id(url: String, request: &StreamRequest) -> String {
    static CLIENT_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\w-]{1,128}$").unwrap());
    match request.input.get("client_id") {
        Some(Value::String(client_id)) if CLIENT_ID.is_match(client_id) && client_id.is_ascii() => format!(
            "{url}{}client_id={}",
            if url.contains('?') { '&' } else { '?' },
            crate::support::url::rawurlencode(client_id)
        ),
        _ => url,
    }
}

/// The playlist a call streams through: the uuid's, else the item's own. `None` is the
/// controller's `Playlist not found` 404.
async fn call_playlist(
    uuid: Option<&str>,
    fallback: Option<Streaming>,
) -> laravel::Result<Result<Option<Streaming>, Played>> {
    match uuid {
        Some(uuid) => match Streaming::resolve(uuid).await? {
            Some(playlist) => Ok(Ok(Some(playlist))),
            None => Ok(Err(Played::Json(404, json!({ "error": "Playlist not found" })))),
        },
        None => Ok(Ok(fallback)),
    }
}

/// `$playlistProfile` with the client's choice applied.
async fn client_override(
    default: Option<StreamProfile>,
    client: Option<ClientProfile>,
    user_id: i64,
) -> laravel::Result<Option<StreamProfile>> {
    match client {
        None => Ok(default),
        Some(ClientProfile::Direct) => Ok(None),
        Some(ClientProfile::Id(id)) => StreamProfile::owned(id, user_id).await,
    }
}

fn redirect(url: String, request: &StreamRequest, cacheable: bool) -> Played {
    Played::Redirect {
        url: append_client_id(url, request),
        max_age: cacheable.then_some(TIMESHIFT_REDIRECT_MAX_AGE),
    }
}

/// `preferMediaServerSource()` for a channel: the media item (and no uuid) when swapped.
async fn prefer_media_channel(
    request: &mut StreamRequest,
    channel: StreamChannel,
    uuid: Option<String>,
) -> laravel::Result<(StreamChannel, Option<String>)> {
    if request.requested_channel_id.is_none() {
        request.requested_channel_id = Some(channel.id());
    }
    match media_source::resolve_channel(&channel).await? {
        Some(media) => Ok((media, None)),
        None => Ok((channel, uuid)),
    }
}

async fn prefer_media_episode(
    request: &mut StreamRequest,
    episode: StreamEpisode,
    uuid: Option<String>,
) -> laravel::Result<(StreamEpisode, Option<String>)> {
    if request.requested_episode_id.is_none() {
        request.requested_episode_id = Some(episode.id());
    }
    match media_source::resolve_episode(&episode).await? {
        Some(media) => Ok((media, None)),
        None => Ok((episode, uuid)),
    }
}

/// Runs to its end though the player leaves meanwhile, which would drop it with the request: the
/// provider account's slot it reserves is only given back, or handed to the stream, at the end.
async fn finish(playing: impl Future<Output = Played> + Send + 'static) -> Played {
    match laravel::task::spawn(playing).await {
        Ok(played) => played,
        Err(error) => Played::Error(laravel::Error::msg(error.to_string())),
    }
}

/// `channel()` (external clients: the channel's, else the playlist's profile) and
/// `channelPlayer()` (the in-app player: the channel's, else the global default).
pub async fn channel(request: StreamRequest, call: ProxyCall, player: bool) -> Played {
    finish(play_channel(request, call, player)).await
}

async fn play_channel(mut request: StreamRequest, call: ProxyCall, player: bool) -> Played {
    let outcome = async {
        let Some(channel) = StreamChannel::find(call.id, false).await? else {
            return Ok::<_, laravel::Error>(Played::NotFound("Channel", call.id));
        };
        let (channel, uuid) = prefer_media_channel(&mut request, channel, call.uuid.clone()).await?;
        let fallback = channel.effective_playlist().await?;
        let playlist = match call_playlist(uuid.as_deref(), fallback).await? {
            Ok(playlist) => playlist,
            Err(played) if !player => return Ok(played),
            Err(_) => None,
        };
        let Some(playlist) = playlist else {
            return Ok(Played::Error(laravel::Error::msg("The channel has no playlist")));
        };

        let channel_profile = StreamProfile::find_some(channel.stream_profile_id).await?;
        let profile = if player {
            let key = if channel.is_vod() {
                "default_vod_stream_profile_id"
            } else {
                "default_stream_profile_id"
            };
            match channel_profile {
                Some(profile) => Some(profile),
                None => {
                    let global = request.settings.value(key).filter(|id| php::truthy(id)).map(php::int);
                    StreamProfile::find_some(global).await?
                }
            }
        } else {
            let playlist_default = StreamProfile::find_some(if channel.is_vod() {
                playlist.vod_stream_profile_id
            } else {
                playlist.stream_profile_id
            })
            .await?;
            let playlist_profile =
                client_override(playlist_default, call.client_profile, playlist.playlist.user_id).await?;
            channel_profile.or(playlist_profile)
        };
        let profile = stream_profile::unwrap(profile, channel.row.stream_stats.as_ref()).await?;

        let cacheable = !player && timeshift::is_timeshift_request(&request.input);
        Ok(
            match streams::channel_url(
                &request,
                playlist,
                channel,
                profile,
                call.username.as_deref(),
                call.playlist_auth_id,
                true,
            )
            .await
            {
                Ok(url) => redirect(url, &request, cacheable),
                Err(failure) => failure.into(),
            },
        )
    }
    .await;
    outcome.unwrap_or_else(Played::Error)
}

/// `episode()` (the playlist's VOD profile) and `episodePlayer()` (the global VOD default).
pub async fn episode(request: StreamRequest, call: ProxyCall, player: bool) -> Played {
    finish(play_episode(request, call, player)).await
}

async fn play_episode(mut request: StreamRequest, call: ProxyCall, player: bool) -> Played {
    let outcome = async {
        let Some(episode) = StreamEpisode::find(call.id).await? else {
            return Ok::<_, laravel::Error>(Played::NotFound("Episode", call.id));
        };
        let (episode, uuid) = prefer_media_episode(&mut request, episode, call.uuid.clone()).await?;
        let fallback = episode.playlist().await?;
        let playlist = match call_playlist(uuid.as_deref(), fallback).await? {
            Ok(playlist) => playlist,
            Err(played) if !player => return Ok(played),
            Err(_) => None,
        };
        let Some(playlist) = playlist else {
            return Ok(Played::Error(laravel::Error::msg("The episode has no playlist")));
        };
        let profile = if player {
            let global = request
                .settings
                .value("default_vod_stream_profile_id")
                .filter(|id| php::truthy(id))
                .map(php::int);
            StreamProfile::find_some(global).await?
        } else {
            let default = StreamProfile::find_some(playlist.vod_stream_profile_id).await?;
            client_override(default, call.client_profile, playlist.playlist.user_id).await?
        };
        Ok(
            match streams::episode_url(
                &request,
                playlist,
                episode,
                profile,
                call.username.as_deref(),
                call.playlist_auth_id,
            )
            .await
            {
                Ok(url) => redirect(url, &request, false),
                Err(failure) => failure.into(),
            },
        )
    }
    .await;
    outcome.unwrap_or_else(Played::Error)
}
