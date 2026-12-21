//! `AssetInventoryService`: the `assets` table's index of the files the Assets page lists (the
//! logo cache, uploads and the placeholder images), and deleting them with their logo metadata.

use std::path::Path;
use std::time::SystemTime;

use laravel::db::{self, Values};
use laravel::prelude::*;
use laravel::storage::{self, Disk};
use laravel::stream::TryStreamExt;
use laravel::time::Timestamp;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value};

use crate::media::logo_cache;
use crate::models::Asset;
use crate::support::app_time;
use crate::support::settings::GeneralSettings;

/// Extensions accepted for uploaded assets: raster images only. SVG is left out (it can embed
/// `<script>`, and there's no sanitizer for uploads), and nothing here runs on the server.
pub const SAFE_IMAGE_EXTENSIONS: [&str; 7] = ["jpg", "jpeg", "png", "gif", "webp", "bmp", "ico"];

/// The MIME types of [`SAFE_IMAGE_EXTENSIONS`], for the upload's file picker.
pub const SAFE_IMAGE_MIME_TYPES: [&str; 7] = [
    "image/jpeg",
    "image/png",
    "image/gif",
    "image/webp",
    "image/bmp",
    "image/x-icon",
    "image/vnd.microsoft.icon",
];

/// The directory uploads go to, on the public disk.
pub const UPLOAD_DIRECTORY: &str = "assets/library";

/// `directories()`: the folders indexed, by disk, with the source their files are listed as.
const DIRECTORIES: [(&str, &str, &str); 3] = [
    ("local", logo_cache::CACHE_DIRECTORY, "logo_cache"),
    ("public", UPLOAD_DIRECTORY, "upload"),
    ("public", "managed-assets", "upload"),
];

/// `placeholderFiles()`: the placeholder images at the public disk's root.
const PLACEHOLDER_FILES: [&str; 3] = [
    "placeholder.png",
    "episode-placeholder.png",
    "vod-series-poster-placeholder.png",
];

/// The sources `sync()` prunes.
const SOURCES: [&str; 3] = ["logo_cache", "upload", "placeholder"];

/// `Storage::disk($disk)->allFiles($directory)`: every file below it (none for a missing folder).
async fn all_files(disk: &Disk, directory: &str) -> Vec<String> {
    let mut files: Vec<String> = disk.all_files(directory).try_collect().await.unwrap_or_default();
    files.sort();
    files
}

/// `File::mimeType()`, from the file's first bytes: the image types by their signatures,
/// SVG by its opening tag, and JSON and text as `finfo` reads them.
fn mime_type(head: &[u8]) -> String {
    if head.is_empty() {
        return "application/x-empty".to_owned();
    }
    let image = match image::guess_format(head) {
        Ok(image::ImageFormat::Jpeg) => Some("image/jpeg"),
        Ok(image::ImageFormat::Png) => Some("image/png"),
        Ok(image::ImageFormat::Gif) => Some("image/gif"),
        Ok(image::ImageFormat::WebP) => Some("image/webp"),
        Ok(image::ImageFormat::Bmp) => Some("image/bmp"),
        Ok(image::ImageFormat::Ico) => Some("image/vnd.microsoft.icon"),
        Ok(image::ImageFormat::Avif) => Some("image/avif"),
        Ok(image::ImageFormat::Tiff) => Some("image/tiff"),
        _ => None,
    };
    if let Some(image) = image {
        return image.to_owned();
    }
    if logo_cache::is_svg(head) {
        return "image/svg+xml".to_owned();
    }
    match std::str::from_utf8(head) {
        Ok(text) if text.trim_start().starts_with(['{', '[']) => "application/json",
        Ok(_) => "text/plain",
        Err(_) => "application/octet-stream",
    }
    .to_owned()
}

/// A file's size, modification time and first bytes, from one read.
async fn inspect(disk: &Disk, path: &str) -> Option<(u64, Option<SystemTime>, Vec<u8>)> {
    let mut file = disk.read_stream(path).await.ok()?;
    let mut head = Vec::new();
    while head.len() < 4096 {
        match file.stream.try_next().await {
            Ok(Some(chunk)) => head.extend_from_slice(&chunk),
            _ => break,
        }
    }
    head.truncate(4096);
    Some((file.metadata.size, file.metadata.last_modified, head))
}

/// `buildRow()`: a file's row, stamped with the editor's wall clock (`now`).
async fn build_row(disk_name: &str, path: &str, source: &str, now: DateTime) -> laravel::Result<Values> {
    let disk = storage::disk(disk_name)?;
    let name = path.rsplit('/').next().unwrap_or(path).to_owned();
    let extension = Path::new(&name)
        .extension()
        .map(|extension| extension.to_string_lossy().to_lowercase())
        .filter(|extension| !extension.is_empty());
    let (size, modified, mime) = match inspect(&disk, path).await {
        Some((size, modified, head)) => (i64::try_from(size).ok(), modified, Some(mime_type(&head))),
        None => (None, None, None),
    };
    let is_image = mime.as_deref().is_some_and(|mime| mime.starts_with("image/"));
    // `CarbonImmutable::createFromTimestamp()`: UTC in Carbon 3
    let modified = modified
        .and_then(|modified| Timestamp::try_from(modified).ok())
        .map(|modified| app_time::column(modified, &TimeZone::UTC));
    Ok(Values::new()
        .set("disk", disk_name)
        .set("path", path)
        .set("source", source)
        .set("name", name)
        .set("extension", extension)
        .set("mime_type", mime)
        .set("size_bytes", size)
        .set("is_image", is_image)
        .set("last_modified_at", modified)
        .set("created_at", now)
        .set("updated_at", now))
}

/// The columns an existing row's upsert updates.
const UPDATED: [&str; 8] = [
    "source",
    "name",
    "extension",
    "mime_type",
    "size_bytes",
    "is_image",
    "last_modified_at",
    "updated_at",
];

/// `sync()`: indexes every file of the indexed folders and the placeholders, and removes the
/// rows of files that are gone. Returns how many files it indexed.
pub async fn sync(timezone: &TimeZone) -> laravel::Result<usize> {
    let now = app_time::column(app_time::instant(), timezone);
    let mut rows = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (disk, directory, source) in DIRECTORIES {
        for path in all_files(&storage::disk(disk)?, directory).await {
            // The logo cache's metadata files aren't assets
            if source == "logo_cache" && path.to_lowercase().ends_with(".json") {
                continue;
            }
            rows.push(build_row(disk, &path, source, now).await?);
            seen.insert(format!("{disk}:{path}"));
        }
    }
    let public = storage::disk("public")?;
    for path in PLACEHOLDER_FILES {
        if public.exists(path).await.unwrap_or(false) {
            rows.push(build_row("public", path, "placeholder", now).await?);
            seen.insert(format!("public:{path}"));
        }
    }
    let count = rows.len();

    // Batched to stay under Postgres's bound-parameter limit on a large logo cache
    let mut rows = rows.into_iter().peekable();
    while rows.peek().is_some() {
        let batch: Vec<Values> = rows.by_ref().take(500).collect();
        db::table("assets").upsert(batch, ["disk", "path"], UPDATED).await?;
    }

    let indexed = Asset::query().filter(Asset::source.is_in(SOURCES)).get().await?;
    for asset in indexed {
        if !seen.contains(&format!("{}:{}", asset.disk, asset.path)) {
            asset.delete().await?;
        }
    }
    Ok(count)
}

/// A public file's address for players and other clients: under `/storage` at the playlists'
/// base (the URL override, else `APP_URL` with `APP_PORT`, `PlaylistService::getBaseUrl()`).
pub fn public_url(settings: &GeneralSettings, path: &str) -> String {
    crate::xtream::library::get_base_url(settings, &format!("storage/{}", path.trim_start_matches('/')))
}

/// `indexFile()`: one file's row, added or refreshed.
pub async fn index_file(disk: &str, path: &str, source: &str, timezone: &TimeZone) -> laravel::Result<Asset> {
    let now = app_time::column(app_time::instant(), timezone);
    db::table("assets")
        .upsert(
            vec![build_row(disk, path, source, now).await?],
            ["disk", "path"],
            UPDATED,
        )
        .await?;
    Asset::query()
        .filter(Asset::disk.eq(disk) & Asset::path.eq(path))
        .first()
        .await?
        .or_abort(404)
}

/// `deleteAsset()`: the file, a cached logo's metadata (unless it's a size variant, whose
/// source's metadata still describes the other copies), and its row.
pub async fn delete_asset(asset: Asset) -> laravel::Result<()> {
    let disk = storage::disk(&asset.disk)?;
    if asset.source == "logo_cache"
        && !is_logo_variant(&asset.path)
        && let Some(meta) = metadata_path(&asset.path)
    {
        disk.delete(&meta).await?;
    }
    disk.delete(&asset.path).await?;
    asset.delete().await?;
    Ok(())
}

/// The asset's file (`AssetPreviewController`), when it's still there.
pub async fn read(asset: &Asset) -> Option<Vec<u8>> {
    let disk = storage::disk(&asset.disk).ok()?;
    disk.get(&asset.path).await.ok().map(|bytes| bytes.to_vec())
}

/// `getMetadataForAsset()`: a cached logo's metadata file, decoded.
pub async fn metadata_for(asset: &Asset) -> Option<Map<String, Value>> {
    if asset.source != "logo_cache" {
        return None;
    }
    let meta = metadata_path(&asset.path)?;
    let bytes = storage::disk(&asset.disk).ok()?.get(&meta).await.ok()?;
    match serde_json::from_slice(&bytes).ok()? {
        Value::Object(metadata) => Some(metadata),
        _ => None,
    }
}

/// `isLogoVariant()`: `logo_x@w600.jpg` is a size variant of `logo_x`.
fn is_logo_variant(path: &str) -> bool {
    let stem = Path::new(path)
        .file_stem()
        .map_or_else(String::new, |stem| stem.to_string_lossy().into_owned());
    logo_cache::cache_base_name_of(path) != stem
}

/// `companionLogoMetadataPath()`: `{directory}/{base name}.meta.json`, shared by a logo's
/// size variants.
fn metadata_path(path: &str) -> Option<String> {
    if path.to_lowercase().ends_with(".json") {
        return None;
    }
    let directory = match path.rsplit_once('/') {
        Some((directory, _)) => directory.trim_matches('/'),
        None => "",
    };
    let file = format!("{}.meta.json", logo_cache::cache_base_name_of(path));
    Some(if directory.is_empty() {
        file
    } else {
        format!("{directory}/{file}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logo_variants_share_their_source_metadata() {
        assert_eq!(
            metadata_path("cached-logos/logo_abc@w600.jpg").as_deref(),
            Some("cached-logos/logo_abc.meta.json")
        );
        assert_eq!(metadata_path("logo_abc.png").as_deref(), Some("logo_abc.meta.json"));
        assert_eq!(metadata_path("cached-logos/logo_abc.meta.json"), None);
        assert!(is_logo_variant("cached-logos/logo_abc@w600h300.jpg"));
        assert!(!is_logo_variant("cached-logos/logo_abc.jpg"));
    }
}
