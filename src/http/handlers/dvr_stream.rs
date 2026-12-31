//! `DvrStreamController`: a recording's file (with Range support), the live HLS playlist of
//! one still recording, and its commercial cuts, for the owner's default login or a Playlist
//! Auth with DVR access, or by a signed URL scoped to the recording.

use std::path::PathBuf;
use std::sync::LazyLock;

use laravel::db::{self, Builder, Selection, col};
use laravel::http::client;
use laravel::http::{HeaderValue, header};
use laravel::prelude::*;
use laravel::time::ToSpan;
use regex::Regex;
use serde_json::{Value, json};

use super::media_proxy::serve_local_file;
use crate::dvr::artwork;
use crate::http::exceptions;
use crate::http::response::php_json;
use crate::media::logo_cache;
use crate::models::PlaylistAuth;
use crate::playlist::output::Playlist;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, php_url, storage};

pub(super) fn routes(router: &mut Router) {
    router.get(
        "/dvr/signed/{file}",
        |Params(file): Params<String>, request: Request| signed_stream(request, file),
    );
    router.get(
        "/dvr/signed/{uuid}/live.m3u8",
        |Params(uuid): Params<String>, request: Request| signed_live(request, uuid),
    );
    router.get(
        "/dvr/{username}/{password}/{file}",
        |Params((username, password, file)): Params<(String, String, String)>, request: Request| {
            stream(request, username, password, file)
        },
    );
    router.get(
        "/dvr/{username}/{password}/{uuid}/live.m3u8",
        |Params((username, password, uuid)): Params<(String, String, String)>, request: Request| {
            live(request, username, password, uuid)
        },
    );
    router.get(
        "/dvr/{username}/{password}/{uuid}/edl",
        |Params((username, password, uuid)): Params<(String, String, String)>, request: Request| {
            edl(request, username, password, uuid)
        },
    );
}

/// A recording, with the columns the routes read.
#[derive(db::FromRow)]
pub(super) struct Recording {
    status: String,
    file_path: Option<String>,
    proxy_network_id: Option<String>,
    setting_enabled: Option<bool>,
    storage_disk: Option<String>,
}

impl Recording {
    /// `servesLivePlaylist()`.
    fn serves_live_playlist(&self) -> bool {
        self.proxy_network_id.is_some() && matches!(self.status.as_str(), "recording" | "post_processing")
    }

    /// `hasFilePath()`.
    fn file(&self) -> Option<&str> {
        self.file_path
            .as_deref()
            .filter(|path| self.status == "completed" && !path.is_empty() && *path != "0")
    }

    /// `resolveStorageDisk()`'s root on this machine.
    fn disk_root(&self) -> Option<PathBuf> {
        storage::disk_root(&crate::dvr::files::resolve_disk(self.storage_disk.as_deref()))
    }
}

/// Who a stream URL's credentials name: the playlist owner, and the Playlist Auth for a
/// guest's own login (`resolveUser()`).
struct Viewer {
    user_id: i64,
    playlist_auth: Option<PlaylistAuth>,
    /// The playlist the credentials are for.
    playlist: Playlist,
}

async fn resolve_viewer(username: &str, password: &str) -> laravel::Result<Option<Viewer>> {
    // A login's expiry is kept in the editor's wall clock
    let now = app_time::now(&GeneralSettings::load().await?.timezone());
    if let Some(auth) = crate::xtream::login::active_playlist_auth(username, password, now).await? {
        // A guest whose login has no playlist has no owner (the editor's 401)
        let playlist = crate::xtream::login::assigned_playlist(auth.id).await?;
        return Ok(playlist.map(|playlist| Viewer {
            user_id: playlist.user_id,
            playlist_auth: Some(auth),
            playlist,
        }));
    }
    Ok(crate::xtream::login::default_login(username, password)
        .await?
        .map(|playlist| Viewer {
            user_id: playlist.user_id,
            playlist_auth: None,
            playlist,
        }))
}

/// A recording by uuid, scoped to those the viewer may reach (`features::reachable_recordings()`)
/// and to live recordings when asked. `Err` when the uuid isn't one (the editor's query fails).
async fn find(uuid: &str, viewer: Option<&Viewer>, live_only: bool) -> laravel::Result<Result<Option<Recording>, ()>> {
    let scope = match viewer {
        Some(viewer) => {
            let auth_id = viewer.playlist_auth.as_ref().map(|auth| auth.id);
            let reachable = crate::xtream::features::reachable_recordings(&viewer.playlist, auth_id, "r.").await?;
            let Some(reachable) = reachable else {
                return Ok(Ok(None));
            };
            Some(reachable)
        }
        None => None,
    };
    // `uuid = cast(? as uuid)`: an id Postgres can't read as a uuid fails the query, as the
    // editor's does
    let found = recordings()
        .filter(col("r.uuid").eq(db::raw!("cast({uuid} as uuid)")))
        .when_some(viewer, |query, viewer| {
            query.filter(col("r.user_id").eq(viewer.user_id))
        })
        .when_some(scope, |query, scope| query.filter(scope))
        .when(live_only, |query| {
            query.filter(
                col("r.status").is_in(["recording", "post_processing"]) & col("r.proxy_network_id").is_not_null(),
            )
        })
        .first::<Recording>()
        .await;
    Ok(found.map_err(|_| ()))
}

/// The recordings with their DVR setting's columns (`Recording`).
fn recordings() -> Builder {
    db::table("dvr_recordings as r")
        .left_join("dvr_settings as s", col("s.id").eq(col("r.dvr_setting_id")))
        .select([
            col("r.status").into(),
            col("r.file_path").into(),
            col("r.proxy_network_id").into(),
            col("s.enabled").alias("setting_enabled"),
            col("s.storage_disk").into(),
        ] as [Selection; 5])
}

/// A recording by id (the Dispatcharr-style DVR API's `findRecording()` has scoped it).
pub(super) async fn by_id(id: i64) -> laravel::Result<Option<Recording>> {
    recordings().filter(col("r.id").eq(id)).first().await
}

/// `DvrCapabilityGate::granted()`.
fn granted(recording: &Recording, viewer: Option<&Viewer>) -> bool {
    if !crate::xtream::features::dvr_enabled() || !crate::xtream::features::proxy_integration_enabled() {
        return false;
    }
    if !recording.setting_enabled.unwrap_or(false) {
        return false;
    }
    match viewer.and_then(|viewer| viewer.playlist_auth.as_ref()) {
        None => true,
        Some(auth) => auth.dvr_enabled.unwrap_or(false),
    }
}

/// `{uuid}.{format?}`: the uuid up to the first dot.
fn uuid_of(file: &str) -> &str {
    file.split_once('.').map_or(file, |(uuid, _)| uuid)
}

/// A credentialed lookup: the recording, or the editor's error response.
async fn credentialed(
    request: &Request,
    username: &str,
    password: &str,
    uuid: &str,
    live_only: bool,
) -> laravel::Result<Result<Recording, Response>> {
    if uuid.is_empty() {
        return Ok(Err(exceptions::route_not_found(request)));
    }
    let Some(viewer) = resolve_viewer(username, password).await? else {
        return Ok(Err(exceptions::abort(request, 401, "Invalid credentials")));
    };
    match find(uuid, Some(&viewer), live_only).await? {
        Ok(Some(recording)) if granted(&recording, Some(&viewer)) => Ok(Ok(recording)),
        Ok(_) => Ok(Err(exceptions::abort(request, 404, not_found(live_only)))),
        Err(()) => Ok(Err(exceptions::server_error(request))),
    }
}

/// `stream()`, unless the path is `/dvr/artwork/{kind}/{logo}.jpg`, which is matched first.
async fn stream(request: Request, username: String, password: String, file: String) -> laravel::Result<Response> {
    if username == "artwork"
        && matches!(password.as_str(), artwork::POSTER | artwork::BACKDROP)
        && let Some(logo) = file.strip_suffix(".jpg")
        && !logo.is_empty()
        && logo
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return serve_artwork(&request, &password, logo).await;
    }
    match credentialed(&request, &username, &password, uuid_of(&file), false).await? {
        Ok(recording) => serve_recording(&request, &recording).await,
        Err(response) => Ok(response),
    }
}

/// `hlsPlaylist()`.
async fn live(request: Request, username: String, password: String, uuid: String) -> laravel::Result<Response> {
    match credentialed(&request, &username, &password, &uuid, true).await? {
        Ok(recording) => serve_live_playlist(&request, &recording).await,
        Err(response) => Ok(response),
    }
}

/// `DvrArtworkController`: the generated poster or backdrop for a channel logo.
async fn serve_artwork(request: &Request, kind: &str, logo: &str) -> laravel::Result<Response> {
    if !request.has_valid_relative_signature() {
        return Ok(exceptions::invalid_signature(request));
    }
    let Some(logo_url) = artwork::decode_logo_parameter(logo) else {
        return Ok(exceptions::abort(request, 404, ""));
    };
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let file = artwork::cached_file(&settings, &timezone, kind, &logo_url).await?;
    Ok(logo_cache::stream_response(
        &file,
        Some("image/jpeg"),
        logo_cache::DEFAULT_MAX_AGE,
        &[],
    ))
}

/// `signedStream()`.
async fn signed_stream(request: Request, file: String) -> laravel::Result<Response> {
    if request.validate_relative_signature(&["client_id".to_owned()]).is_err() {
        return Ok(exceptions::invalid_signature(&request));
    }
    let uuid = uuid_of(&file);
    if uuid.is_empty() {
        return Ok(exceptions::route_not_found(&request));
    }
    match find(uuid, None, false).await? {
        Ok(Some(recording)) if granted(&recording, None) => serve_recording(&request, &recording).await,
        Ok(_) => Ok(exceptions::abort(&request, 404, not_found(false))),
        Err(()) => Ok(exceptions::server_error(&request)),
    }
}

/// `signedHlsPlaylist()`.
async fn signed_live(request: Request, uuid: String) -> laravel::Result<Response> {
    if request.validate_relative_signature(&["client_id".to_owned()]).is_err() {
        return Ok(exceptions::invalid_signature(&request));
    }
    match find(&uuid, None, true).await? {
        Ok(Some(recording)) if granted(&recording, None) => serve_live_playlist(&request, &recording).await,
        Ok(_) => Ok(exceptions::abort(&request, 404, not_found(true))),
        Err(()) => Ok(exceptions::server_error(&request)),
    }
}

/// The 404's message for a recording the lookup didn't find.
fn not_found(live_only: bool) -> &'static str {
    if live_only {
        "Recording not found or not in progress"
    } else {
        "Recording not found"
    }
}

/// `serveRecording()`: a recording still in progress (or finalizing) as its live playlist,
/// else its finished file.
pub(super) async fn serve_recording(request: &Request, recording: &Recording) -> laravel::Result<Response> {
    if recording.serves_live_playlist() {
        return serve_live_playlist(request, recording).await;
    }
    let Some(file) = recording.file() else {
        return Ok(exceptions::abort(request, 404, "Recording file not available"));
    };
    // `Storage::disk()` of a disk the editor doesn't have throws
    let Some(root) = recording.disk_root() else {
        return Ok(exceptions::server_error(request));
    };
    let full = root.join(file);
    let size = std::fs::metadata(&full).map(|meta| meta.len()).unwrap_or(0);
    if !full.is_file() || size < 1 {
        return Ok(exceptions::abort(request, 404, "Recording file not found on disk"));
    }
    let mime = match php_url::extension(file).to_lowercase().as_str() {
        "mp4" => "video/mp4",
        "mkv" => "video/x-matroska",
        _ => "video/mp2t",
    };
    Ok(serve_local_file(
        &full.to_string_lossy(),
        size,
        mime,
        php_url::basename(file),
        request.header("range"),
        &[],
    ))
}

/// `serveLivePlaylist()`'s 503 (its `abort()` for a failed fetch is caught and becomes this).
fn unavailable(request: &Request) -> Response {
    exceptions::abort(request, 503, "Broadcast not available")
}

/// `serveLivePlaylist()`: the proxy's playlist for the broadcast, its segment names made
/// absolute URLs on the proxy's public address. Any failure is the editor's 503.
pub(super) async fn serve_live_playlist(request: &Request, recording: &Recording) -> laravel::Result<Response> {
    static SEGMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^(live\d+\.ts)\r?$").unwrap());
    let network = recording.proxy_network_id.clone().unwrap_or_default();
    let encoded = crate::support::url::rawurlencode(&network);
    let Some(base) = crate::proxy::client::api_base_url() else {
        return Ok(unavailable(request));
    };
    let mut fetch = client::get(format!("{base}/broadcast/{encoded}/live.m3u8")).timeout(10.seconds());
    if let Some(token) = crate::proxy::client::api_token() {
        fetch = fetch.header("X-API-Token", token);
    }
    let body = match fetch.await {
        Ok(response) if response.successful() => response.text().into_owned(),
        _ => return Ok(unavailable(request)),
    };
    let settings = GeneralSettings::load().await?;
    let root_url = crate::http::root_url(request);
    let environment = crate::playlist::output::m3u::Environment::new(root_url, settings.clone());
    let public = crate::proxy::streams::proxy_public_url(
        &crate::http::scheme_and_host(request),
        &environment.base_url,
        &settings,
    );
    let segment_base = format!("{}/broadcast/{encoded}/segment/", public.trim_end_matches('/'));
    let playlist = SEGMENT.replace_all(&body, |captures: &regex::Captures<'_>| {
        format!("{segment_base}{}", &captures[1])
    });

    let mut response = Response::new(playlist.into_owned());
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/vnd.apple.mpegurl"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-store, must-revalidate"),
    );
    headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    Ok(response)
}

/// `edl()`: the commercial cuts (type 0) of the recording's `.edl` sidecar, if any.
async fn edl(request: Request, username: String, password: String, uuid: String) -> laravel::Result<Response> {
    let recording = match credentialed(&request, &username, &password, &uuid, false).await? {
        Ok(recording) => recording,
        Err(response) => return Ok(response),
    };
    let (Some(file), Some(root)) = (recording.file(), recording.disk_root()) else {
        return Ok(php_json(200, &json!([])));
    };
    // `pathinfo()`'s dirname is `.` for a bare file name
    let directory = match file.rfind('/') {
        Some(0) => "/",
        Some(index) => &file[..index],
        None => ".",
    };
    let name = php_url::filename(php_url::basename(file));
    let Ok(text) = std::fs::read_to_string(root.join(format!("{directory}/{name}.edl"))) else {
        return Ok(php_json(200, &json!([])));
    };
    let mut segments = Vec::new();
    for line in text.trim().split('\n') {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 3 {
            continue;
        }
        if crate::support::numbers::int(parts[2]) == 0 {
            segments.push(json!({
                "start": crate::support::numbers::float(parts[0]),
                "end": crate::support::numbers::float(parts[1]),
            }));
        }
    }
    Ok(php_json(200, &Value::Array(segments)))
}
