//! A playlist's XMLTV guide (`EpgGenerateController`): `/{uuid}/epg.xml` and its gzipped
//! `/{uuid}/epg.xml.gz`. Each is kept on the `local` disk for six hours (the editor's file,
//! shared with it), written while the first request streams it.

use std::io::Write;
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::write::GzEncoder;
use laravel::http::{Request, Response, Streamed};
use laravel::routing::{Params, Router};
use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use super::response::{editor, php_json};
use crate::playlist::output::epg::{self, Plan, Prepared};
use crate::playlist::output::m3u::Environment;
use crate::playlist::output::{self, Kind, Playlist};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, storage, strings};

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
}

#[derive(Serialize)]
struct Error {
    #[serde(rename = "Error")]
    error: &'static str,
}

/// `__invoke()` and `compressed()`.
async fn guide(uuid: String, compressed: bool, request: Request) -> laravel::Result<Response> {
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

    let disk = storage::local_disk();
    let path = epg::cache_path(&disk, &playlist, compressed);
    if is_fresh(&path).await {
        return Ok(cached(path, &playlist, compressed));
    }

    let settings = GeneralSettings::load().await?;
    let environment = Environment::new(super::root_url(&request), settings);
    match epg::prepare(&playlist, environment, &disk).await? {
        Plan::Editor => Ok(editor(&request)),
        Plan::Generate(prepared) => Ok(generate(*prepared, path, &playlist, compressed)),
    }
}

/// `isCacheValid()`: the file exists and was written within the last six hours.
async fn is_fresh(path: &Path) -> bool {
    let Ok(modified) = tokio::fs::metadata(path).await.and_then(|metadata| metadata.modified()) else {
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
fn cached(path: PathBuf, playlist: &Playlist, compressed: bool) -> Response {
    let streamed = Streamed::channel(|sender| async move {
        let mut file = tokio::fs::File::open(&path).await?;
        let mut buffer = vec![0; 65_536];
        loop {
            let read = file.read(&mut buffer).await?;
            if read == 0 {
                return Ok(());
            }
            sender.send(buffer[..read].to_vec()).await?;
        }
    });
    headers(streamed, playlist, compressed, true)
}

/// `generateAndCache()`: streams the guide (gzipped on the fly for `.gz`) and writes the same
/// bytes to a temporary file, moved over the cached one only once the guide is complete.
fn generate(prepared: Prepared, path: PathBuf, playlist: &Playlist, compressed: bool) -> Response {
    let streamed = Streamed::channel(move |sender| async move {
        let mut cache = CacheFile::open(&path).await;
        let mut encoder = compressed.then(|| GzEncoder::new(Vec::new(), Compression::new(6)));
        let (chunks, mut received) = mpsc::channel::<String>(16);
        let producer = laravel::task::spawn(epg::write(prepared, chunks));

        let mut outcome: laravel::Result<()> = Ok(());
        while let Some(chunk) = received.recv().await {
            let bytes = match encoder.as_mut() {
                Some(encoder) => {
                    encoder.write_all(chunk.as_bytes())?;
                    std::mem::take(encoder.get_mut())
                }
                None => chunk.into_bytes(),
            };
            if bytes.is_empty() {
                continue;
            }
            cache.write(&bytes).await;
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
                    cache.write(&tail).await;
                    sender.send(tail).await
                }
                Err(error) => Err(error.into()),
            },
            (finished, _) => finished,
        };
        cache.close(finished.is_ok()).await;
        finished
    });
    headers(streamed, playlist, compressed, false)
}

/// The temporary file a guide is written to (`{path}.tmp`). When it can't be created, the
/// guide still streams, uncached.
struct CacheFile {
    path: PathBuf,
    temporary: PathBuf,
    file: Option<tokio::fs::File>,
}

impl CacheFile {
    async fn open(path: &Path) -> Self {
        let temporary = PathBuf::from(format!("{}.tmp", path.display()));
        if let Some(directory) = path.parent() {
            let _ = tokio::fs::create_dir_all(directory).await;
        }
        Self {
            path: path.to_path_buf(),
            file: tokio::fs::File::create(&temporary).await.ok(),
            temporary,
        }
    }

    async fn write(&mut self, bytes: &[u8]) {
        if let Some(file) = self.file.as_mut() {
            let _ = file.write_all(bytes).await;
        }
    }

    /// Keeps the file when the guide completed, else removes it, then (as the editor's
    /// shutdown handler does) clears any `.tmp` file left in the directory.
    async fn close(mut self, completed: bool) {
        let opened = match self.file.take() {
            Some(mut file) => {
                let _ = file.flush().await;
                true
            }
            None => false,
        };
        if completed && opened {
            let _ = tokio::fs::rename(&self.temporary, &self.path).await;
        } else {
            let _ = tokio::fs::remove_file(&self.temporary).await;
        }
        if let Some(directory) = self.path.parent()
            && let Ok(mut entries) = tokio::fs::read_dir(directory).await
        {
            while let Ok(Some(entry)) = entries.next_entry().await {
                if entry.path().extension().is_some_and(|extension| extension == "tmp") {
                    let _ = tokio::fs::remove_file(entry.path()).await;
                }
            }
        }
    }
}
