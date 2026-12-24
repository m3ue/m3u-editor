//! A playlist's XMLTV guide (`EpgGenerateController`): `/{uuid}/epg.xml` and its gzipped
//! `/{uuid}/epg.xml.gz`. Each is kept on the `local` disk for six hours (the editor's file,
//! shared with it), written while the first request streams it.

use std::io::Write;

use flate2::Compression;
use flate2::write::GzEncoder;
use futures_util::StreamExt;
use laravel::db;
use laravel::http::Streamed;
use laravel::prelude::*;
use laravel::storage::{self, Bytes};
use serde::Serialize;
use tokio::sync::mpsc;

use crate::http::exceptions;
use crate::http::response::php_json;
use crate::playlist::output::epg::{self, Prepared};
use crate::playlist::output::m3u::Environment;
use crate::playlist::output::{self, Kind, Playlist};
use crate::support::settings::GeneralSettings;
use crate::support::storage as support_storage;
use crate::support::{app_time, strings};

/// `EpgGenerateController::CACHE_TTL_HOURS`
const CACHE_TTL_SECONDS: i64 = 6 * 3600;

pub(super) fn routes(router: &mut Router) {
    router.get("/{uuid}/epg.xml", |Params(uuid): Params<String>, request: Request| {
        guide(uuid, false, request)
    });
    router.get(
        "/{uuid}/epg.xml.gz",
        |Params(uuid): Params<String>, request: Request| guide(uuid, true, request),
    );
    // `{record}`, as the EPG pages under `/epgs` name it
    router.get(
        "/epgs/{record}/epg.xml",
        |Params(uuid): Params<String>, request: Request| epg_file(uuid, request),
    );
}

/// `EpgFileController`: an EPG's source file as it was downloaded or uploaded.
async fn epg_file(uuid: String, request: Request) -> laravel::Result<Response> {
    // The uuid column can't hold anything else: a query error
    let Ok(parsed) = laravel::str::Uuid::try_parse(&uuid) else {
        return Ok(exceptions::server_error(&request));
    };
    let row = db::table("epgs")
        .select(["name", "url", "uploads", "user_id"])
        .filter(crate::models::Epg::uuid_is(&parsed))
        .first::<(String, Option<String>, Option<String>, i64)>()
        .await?;
    let Some((name, url, uploads, user_id)) = row else {
        return Ok(exceptions::model_not_found(&request, "Epg", &[]));
    };
    let disk = support_storage::local_disk();
    // `Epg::getFilePathAttribute()`
    let file_path = disk.join(format!("epg/{parsed}/epg.xml"));
    let url = url.filter(|url| !url.is_empty());
    // The upload is stored JSON-encoded (cast to an array), or as a plain path
    let uploads = crate::models::Playlist::decode_upload(uploads.as_deref());
    let path = match (url, uploads) {
        (Some(url), _) if url.starts_with("http") => file_path,
        (_, Some(uploads)) if disk.join(&uploads).exists() => disk.join(uploads),
        (Some(url), _) if crate::models::User::reads_local_paths(user_id).await? => std::path::PathBuf::from(url),
        // An unprivileged owner's path stays unread
        (Some(_), _) => return Ok(exceptions::abort(&request, 404, "")),
        // A SchedulesDirect EPG's generated file
        _ => file_path,
    };
    if !path.is_file() {
        return Ok(exceptions::abort(&request, 404, ""));
    }
    let streamed = Streamed::channel(move |sender| async move {
        use tokio::io::AsyncReadExt;
        let mut file = tokio::fs::File::open(&path).await?;
        let mut buffer = vec![0u8; 8192];
        loop {
            let read = file.read(&mut buffer).await?;
            if read == 0 {
                return Ok(());
            }
            sender.send(buffer[..read].to_vec()).await?;
        }
    })
    .content_type("application/xml")
    .with_header("Access-Control-Allow-Origin", "*")
    .with_header(
        "Content-Disposition",
        format!("attachment; filename={}.xml", strings::slug(&name)),
    );
    Ok(Response::new(streamed))
}

#[derive(Serialize)]
struct Error {
    #[serde(rename = "Error")]
    error: &'static str,
}

/// `__invoke()` and `compressed()`.
pub(super) async fn guide(uuid: String, compressed: bool, request: Request) -> laravel::Result<Response> {
    let Some(playlist) = output::resolve(&uuid).await? else {
        return Ok(php_json(
            404,
            &Error {
                error: "Playlist Not Found",
            },
        ));
    };
    // A network playlist's guide is its networks' schedules (only the plain file asks)
    if !compressed && playlist.kind == Kind::Standard && playlist.is_network_playlist {
        return super::network::playlist_guide(&playlist, &request).await;
    }
    if !playlist.xmltv_enabled {
        return Ok(php_json(
            403,
            &Error {
                error: "Output disabled",
            },
        ));
    }

    let path = epg::cache_path(&playlist, compressed);
    if is_fresh(&path).await {
        return Ok(cached(path, &playlist, compressed));
    }

    let settings = GeneralSettings::load().await?;
    let environment = Environment::new(crate::http::root_url(&request), settings);
    let prepared = epg::prepare(&playlist, environment, &support_storage::local_disk()).await?;
    Ok(generate(*prepared, path, &playlist, compressed))
}

/// `isCacheValid()`: the file exists and was written within the last six hours.
async fn is_fresh(path: &str) -> bool {
    let Ok(disk) = storage::disk("local") else {
        return false;
    };
    let Ok(Some(modified)) = disk.last_modified(path).await else {
        return false;
    };
    let modified = modified
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64);
    modified >= app_time::instant().as_second() - CACHE_TTL_SECONDS
}

/// The response's headers: `X-EPG-Cache` says whether the file was already there.
fn headers(streamed: Streamed, playlist: &Playlist, compressed: bool, hit: bool) -> Response {
    let filename = format!(
        "{}{}",
        strings::slug(&playlist.name),
        if compressed { ".xml.gz" } else { ".xml" }
    );
    Response::new(
        streamed
            .content_type(if compressed {
                "application/gzip"
            } else {
                "application/xml"
            })
            .with_header("Access-Control-Allow-Origin", "*")
            .with_header("Cache-Control", "no-store, no-cache, must-revalidate")
            .with_header("Content-Disposition", format!("attachment; filename=\"{filename}\""))
            .with_header("X-EPG-Cache", if hit { "HIT" } else { "MISS" }),
    )
}

/// `serveCachedFile()`.
fn cached(path: String, playlist: &Playlist, compressed: bool) -> Response {
    let streamed = Streamed::channel(|sender| async move {
        let mut file = storage::disk("local")?.read_stream(&path).await?.stream;
        while let Some(chunk) = file.next().await {
            sender.send(chunk?).await?;
        }
        Ok(())
    });
    headers(streamed, playlist, compressed, true)
}

/// `generateAndCache()`: streams the guide (gzipped on the fly for `.gz`) and writes the same
/// bytes to the disk, which replaces the cached file only once the guide is complete. When the
/// disk can't be written, the guide still streams, uncached.
fn generate(prepared: Prepared, path: String, playlist: &Playlist, compressed: bool) -> Response {
    let streamed = Streamed::channel(move |sender| async move {
        let (cache, writer) = cache_writer(path);
        let mut encoder = compressed.then(|| GzEncoder::new(Vec::new(), Compression::new(6)));
        let (chunks, mut received) = mpsc::channel::<String>(16);
        let producer = laravel::task::spawn(epg::write(prepared, chunks));

        let mut outcome: laravel::Result<()> = Ok(());
        while let Some(chunk) = received.recv().await {
            let bytes = Bytes::from(match encoder.as_mut() {
                Some(encoder) => {
                    encoder.write_all(chunk.as_bytes())?;
                    std::mem::take(encoder.get_mut())
                }
                None => chunk.into_bytes(),
            });
            if bytes.is_empty() {
                continue;
            }
            let _ = cache.send(Ok(bytes.clone())).await;
            if let Err(error) = sender.send(bytes).await {
                outcome = Err(error);
                break;
            }
        }
        drop(received);
        let produced = producer
            .await
            .map_err(|error| laravel::Error::msg(error.to_string()))
            .and_then(|result| result);

        let finished = outcome.and(produced);
        let finished = match (finished, encoder) {
            (Ok(()), Some(encoder)) => match encoder.finish() {
                Ok(tail) => {
                    let tail = Bytes::from(tail);
                    let _ = cache.send(Ok(tail.clone())).await;
                    sender.send(tail).await
                }
                Err(error) => Err(error.into()),
            },
            (finished, _) => finished,
        };
        // An unfinished guide fails the write, which leaves the cached file as it was
        if finished.is_err() {
            let _ = cache
                .send(Err(laravel::Error::msg("the guide was not completed")))
                .await;
        }
        drop(cache);
        let _ = writer.await;
        finished
    });
    headers(streamed, playlist, compressed, false)
}

type CacheSender = mpsc::Sender<laravel::Result<Bytes>>;

/// The cached file's writer: the `local` disk's `write_stream()`, fed what the guide sends.
/// (The editor's file, so the disk is named rather than the default.)
fn cache_writer(path: String) -> (CacheSender, tokio::task::JoinHandle<laravel::Result<()>>) {
    let (sender, receiver) = mpsc::channel::<laravel::Result<Bytes>>(16);
    let chunks = futures_util::stream::unfold(receiver, |mut receiver| async move {
        receiver.recv().await.map(|chunk| (chunk, receiver))
    });
    let writer = laravel::task::spawn(async move { storage::disk("local")?.write_stream(&path, chunks).await });
    (sender, writer)
}
