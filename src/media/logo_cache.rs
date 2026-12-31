//! `LogoCacheService`: the artwork cache on the local disk (`cached-logos/`), shared with the
//! editor. Each source (an image URL, or a media server or Schedules Direct image) is cached
//! once as its original, with `@w{width}` copies downscaled for an image profile, and a
//! `.meta.json` companion naming the original's file, extension and content type.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use laravel::http::{HeaderValue, header};
use laravel::prelude::*;
use laravel::time::tz::TimeZone;
use regex::Regex;
use serde_json::{Map, Value};

use crate::support::settings::GeneralSettings;
use crate::support::{app_time, hash, json as php, php_url, storage};

pub const CACHE_DIRECTORY: &str = "cached-logos";
const LEGACY_EXTENSIONLESS_PREFIX: &str = "logo_";
/// `MAX_IMAGE_BYTES`: the largest image downloaded for the cache.
pub const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
/// `MAX_IMAGE_PIXELS`: the largest image decoded.
pub const MAX_IMAGE_PIXELS: u64 = 4096 * 4096;
/// `CACHED_EXTENSIONS`, probed in this order.
const CACHED_EXTENSIONS: [&str; 7] = ["jpg", "png", "gif", "webp", "svg", "bmp", "avif"];
/// `streamResponse()`'s default client cache lifetime (30 days).
pub const DEFAULT_MAX_AGE: i64 = 2_592_000;

/// `ImageProfile`: the roles cached artwork is sized for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageProfile {
    Poster,
    Backdrop,
    TitleLogo,
    Photo,
}

impl ImageProfile {
    /// `ImageProfile::cases()`.
    pub const ALL: [Self; 4] = [Self::Poster, Self::Backdrop, Self::TitleLogo, Self::Photo];

    /// `getLabel()`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Poster => "Poster",
            Self::Backdrop => "Backdrop",
            Self::TitleLogo => "Title logo",
            Self::Photo => "Cast photo",
        }
    }

    /// `getDescription()`.
    pub fn description(self) -> &'static str {
        match self {
            Self::Poster => "VOD and series covers, season covers and episode images.",
            Self::Backdrop => "Background art on detail screens and landscape programme art.",
            Self::TitleLogo => "Transparent title logos shown on detail screens.",
            Self::Photo => "Cast and crew headshots.",
        }
    }

    /// `ImageProfile::tryFrom()`.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "poster" => Self::Poster,
            "backdrop" => Self::Backdrop,
            "title_logo" => Self::TitleLogo,
            "photo" => Self::Photo,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Poster => "poster",
            Self::Backdrop => "backdrop",
            Self::TitleLogo => "title_logo",
            Self::Photo => "photo",
        }
    }

    /// `settingKey()`: the setting holding its saved max width.
    pub fn setting_key(self) -> &'static str {
        match self {
            Self::Poster => "image_poster_width",
            Self::Backdrop => "image_backdrop_width",
            Self::TitleLogo => "image_title_logo_width",
            Self::Photo => "image_photo_width",
        }
    }

    /// The environment variable that overrides the saved width (`configKey()`).
    pub fn env_key(self) -> &'static str {
        match self {
            Self::Poster => "PROXY_IMAGE_RESIZE_POSTER_WIDTH",
            Self::Backdrop => "PROXY_IMAGE_RESIZE_BACKDROP_WIDTH",
            Self::TitleLogo => "PROXY_IMAGE_RESIZE_TITLE_LOGO_WIDTH",
            Self::Photo => "PROXY_IMAGE_RESIZE_PHOTO_WIDTH",
        }
    }

    pub fn default_width(self) -> i64 {
        match self {
            Self::Poster => 600,
            Self::Backdrop => 1280,
            Self::TitleLogo => 800,
            Self::Photo => 300,
        }
    }

    /// `maxWidth()`: the width this role is cached at, or `None` while optimization is off.
    pub fn max_width(self, settings: &GeneralSettings) -> Option<i64> {
        if !optimization_enabled(settings) {
            return None;
        }
        let configured = env_int(self.env_key()).filter(|width| *width != 0);
        let width = configured
            .or_else(|| {
                settings
                    .value(self.setting_key())
                    .filter(|value| php::truthy(value))
                    .map(php::int)
            })
            .unwrap_or_else(|| self.default_width());
        let cap = env_int("PROXY_IMAGE_RESIZE_MAX").unwrap_or(1920);
        Some(width.min(cap).max(1))
    }

    /// `fromMediaServerImageType()`.
    pub fn from_media_server_image_type(kind: &str) -> Self {
        match kind.to_lowercase().as_str() {
            "backdrop" | "thumb" | "art" | "banner" => Self::Backdrop,
            "logo" => Self::TitleLogo,
            _ => Self::Poster,
        }
    }

    /// `nearestToWidth()`: the closest of poster, backdrop and photo.
    pub fn nearest_to_width(width: i64, settings: &GeneralSettings) -> Self {
        let mut nearest = Self::Poster;
        let mut nearest_distance = i64::MAX;
        for profile in [Self::Poster, Self::Backdrop, Self::Photo] {
            let distance = (profile.max_width(settings).unwrap_or_else(|| profile.default_width()) - width).abs();
            if distance < nearest_distance {
                nearest = profile;
                nearest_distance = distance;
            }
        }
        nearest
    }
}

/// An `env()` value read as `(int)`, `None` when unset.
fn env_int(name: &str) -> Option<i64> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.is_empty())
        .map(|value| crate::support::numbers::int(&value))
}

/// `ImageProfile::optimizationEnabled()`: `PROXY_IMAGE_RESIZE_ENABLED`, else the setting.
pub fn optimization_enabled(settings: &GeneralSettings) -> bool {
    match std::env::var("PROXY_IMAGE_RESIZE_ENABLED").ok() {
        Some(value) if !matches!(value.to_lowercase().as_str(), "null" | "(null)") => {
            crate::xtream::features::php_env_truthy(&value)
        }
        _ => settings.bool("image_optimization_enabled", true),
    }
}

/// `ImageProfile::quality()`: the encoder quality, or `None` for the default.
fn quality(settings: &GeneralSettings) -> Option<u8> {
    let quality = env_int("PROXY_IMAGE_RESIZE_QUALITY")
        .filter(|quality| *quality != 0)
        .or_else(|| settings.value("image_quality").map(php::int))
        .unwrap_or(0);
    (quality > 0).then(|| quality.min(100) as u8)
}

/// `LogoProxyController::clearCache()` (`app:logo-cleanup --force --all`): every cached logo
/// deleted, permanent or not. Returns how many files it deleted.
pub fn clear_all() -> usize {
    let Ok(entries) = std::fs::read_dir(disk().join(CACHE_DIRECTORY)) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| entry.path().is_file() && std::fs::remove_file(entry.path()).is_ok())
        .count()
}

/// `LogoProxyController::clearExpiredCache()` (the daily `app:logo-cleanup --force`): unless
/// the cache is permanent, the logos last written more than `LOGO_CACHE_EXPIRY_DAYS` ago
/// deleted, then each metadata file none of an original's copies are left for. Returns how
/// many files it deleted.
pub fn clear_expired(settings: &GeneralSettings) -> usize {
    if settings.bool("logo_cache_permanent", false) {
        return 0;
    }
    let expiry_seconds = crate::config::editor().logo_cache_expiry_days() as f64 * 86_400.0;
    let directory = disk().join(CACHE_DIRECTORY);
    let Ok(entries) = std::fs::read_dir(&directory) else {
        return 0;
    };
    let now = std::time::SystemTime::now();
    let mut cleared = 0;
    let mut remaining = std::collections::HashSet::new();
    let mut metadata_files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".meta.json") {
            metadata_files.push((path, name));
            continue;
        }
        let age = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .map_or(0.0, |age| age.as_secs_f64());
        if age > expiry_seconds {
            if std::fs::remove_file(&path).is_ok() {
                cleared += 1;
            }
            continue;
        }
        remaining.insert(cache_base_name_of(&name));
    }
    // An original and its size variants share one metadata file
    for (path, name) in metadata_files {
        if !remaining.contains(name.trim_end_matches(".meta.json")) && std::fs::remove_file(&path).is_ok() {
            cleared += 1;
        }
    }
    cleared
}

/// `LogoCacheService::cacheBaseNameOf()`: the file name without its extension or size suffix.
pub fn cache_base_name_of(file: &str) -> String {
    static SIZE_SUFFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"@w\d+(h\d+)?$").expect("a valid pattern"));
    let stem = Path::new(file)
        .file_stem()
        .map_or_else(String::new, |stem| stem.to_string_lossy().into_owned());
    SIZE_SUFFIX.replace(&stem, "").into_owned()
}

fn disk() -> PathBuf {
    storage::local_disk()
}

fn exists(file: &str) -> bool {
    disk().join(file).is_file()
}

pub fn cache_key_for_url(url: &str) -> String {
    format!("{LEGACY_EXTENSIONLESS_PREFIX}{}", hash::md5(url))
}

fn meta_file(key: &str) -> String {
    format!("{CACHE_DIRECTORY}/{}.meta.json", cache_key_for_url(key))
}

pub fn cache_file_for_url(key: &str, extension: &str) -> String {
    format!(
        "{CACHE_DIRECTORY}/{}.{}",
        cache_key_for_url(key),
        extension.to_lowercase().trim_start_matches('.')
    )
}

/// `variantFileFor()`: `name.jpg` becomes `name@w600.jpg`.
pub fn variant_file_for(key: &str, extension: &str, width: i64) -> String {
    format!(
        "{CACHE_DIRECTORY}/{}@w{width}.{}",
        cache_key_for_url(key),
        extension.to_lowercase().trim_start_matches('.')
    )
}

/// `readCacheMetadata()`.
pub fn read_metadata(key: &str) -> Option<Map<String, Value>> {
    let text = std::fs::read_to_string(disk().join(meta_file(key))).ok()?;
    match serde_json::from_str::<Value>(&text).ok()? {
        Value::Object(map) => Some(map),
        Value::Array(items) if items.is_empty() => Some(Map::new()),
        _ => None,
    }
}

/// `writeCacheMetadata()`: the changes (nulls skipped) merged over what's there, stamped.
fn write_metadata(key: &str, changes: &[(&str, Option<Value>)], timezone: &TimeZone) {
    let mut meta = read_metadata(key).unwrap_or_default();
    for (name, value) in changes {
        if let Some(value) = value {
            meta.insert((*name).to_owned(), value.clone());
        }
    }
    meta.insert("cached_at".into(), Value::String(app_time::iso8601(timezone)));
    let path = disk().join(meta_file(key));
    let _ = std::fs::write(path, php::json_encode_unescaped_slashes(&Value::Object(meta)));
}

/// `findCacheFileForUrl()`: the original's cache file, if any.
pub fn find_cache_file(key: &str) -> Option<String> {
    if let Some(meta) = read_metadata(key) {
        // Only a size copy is cached when the source needed resizing
        let file = meta.get("file").filter(|file| php::truthy(file)).map(php::to_string)?;
        return exists(&file).then_some(file);
    }
    for extension in CACHED_EXTENSIONS {
        let file = cache_file_for_url(key, extension);
        if exists(&file) {
            return Some(file);
        }
    }
    let legacy = format!("{CACHE_DIRECTORY}/{}", cache_key_for_url(key));
    exists(&legacy).then_some(legacy)
}

/// `findAnyCopy()`: the original's cache file, else its widest size copy.
pub fn find_any_copy(key: &str) -> Option<String> {
    if let Some(original) = find_cache_file(key) {
        return Some(original);
    }
    let prefix = format!("{}@w", cache_key_for_url(key));
    let mut names: Vec<String> = std::fs::read_dir(disk().join(CACHE_DIRECTORY))
        .ok()?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with(&prefix) && name[prefix.len()..].contains('.'))
        .collect();
    // `glob()` lists them sorted, and the stable `arsort()` keeps that order among equal widths
    names.sort();
    let width = |name: &str| -> Option<i64> {
        let digits: String = name[prefix.len()..].chars().take_while(char::is_ascii_digit).collect();
        (!digits.is_empty() && name[prefix.len() + digits.len()..].starts_with('.'))
            .then(|| digits.parse().unwrap_or(i64::MAX))
    };
    let mut best: Option<(i64, &String)> = None;
    for name in &names {
        if let Some(width) = width(name)
            && best.is_none_or(|(widest, _)| width > widest)
        {
            best = Some((width, name));
        }
    }
    best.map(|(_, name)| format!("{CACHE_DIRECTORY}/{name}"))
}

/// `clearByUrls()`: removes the cache files of each distinct non-empty valid URL, both under
/// the URL and under its source key, and counts the files removed.
pub fn clear_by_urls<'a>(urls: impl IntoIterator<Item = &'a str>) -> usize {
    let mut seen = std::collections::HashSet::new();
    urls.into_iter()
        .filter(|url| !url.is_empty() && *url != "0" && seen.insert(*url))
        .filter(|url| php_url::is_valid(url))
        .map(clear_by_url)
        .sum()
}

/// `clearByUrl()`.
fn clear_by_url(url: &str) -> usize {
    let source_key = source_key_for_url(url);
    let mut cleared = clear_by_source_key(url);
    if source_key != url {
        cleared += clear_by_source_key(&source_key);
    }
    cleared
}

/// `clearBySourceKey()`: the original's file, every size variant, the metadata and the legacy
/// extensionless file.
pub fn clear_by_source_key(key: &str) -> usize {
    let delete = |file: &str| usize::from(std::fs::remove_file(disk().join(file)).is_ok());
    let mut cleared = find_cache_file(key).map_or(0, |file| delete(&file));
    let variant_prefix = format!("{}@w", cache_key_for_url(key));
    if let Ok(entries) = std::fs::read_dir(disk().join(CACHE_DIRECTORY)) {
        let mut variants: Vec<String> = entries
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| {
                name.strip_prefix(&variant_prefix)
                    .is_some_and(|rest| rest.contains('.'))
            })
            .collect();
        variants.sort();
        for name in variants {
            cleared += delete(&format!("{CACHE_DIRECTORY}/{name}"));
        }
    }
    let meta = meta_file(key);
    if exists(&meta) {
        cleared += delete(&meta);
    }
    let legacy = format!("{CACHE_DIRECTORY}/{}", cache_key_for_url(key));
    if exists(&legacy) {
        cleared += delete(&legacy);
    }
    cleared
}

/// `isOlderThan()`: whether the cached copy predates the source's `updated_at` (unix
/// seconds), going by its recorded version, else when it was cached.
pub fn is_older_than(key: &str, source_updated_at: i64) -> bool {
    let meta = read_metadata(key).unwrap_or_default();
    let cached = meta
        .get("source_updated_at")
        .filter(|value| !value.is_null())
        .map(|value| Some(crate::support::numbers::int(&php::to_string(value))))
        .or_else(|| {
            meta.get("cached_at").filter(|value| !value.is_null()).map(|value| {
                crate::support::carbon::parse_iso(&php::to_string(value)).map(|at| at.timestamp().as_second())
            })
        })
        .flatten();
    cached.is_none_or(|cached| cached < source_updated_at)
}

/// `sourceKeyForUrl()`: media server and Schedules Direct proxy URLs are keyed by what they
/// point at; any other URL is its own key.
pub fn source_key_for_url(url: &str) -> String {
    static MEDIA: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"/media-server/(\d+)/image/([^/]+)(?:/([^/]+))?/?$").unwrap());
    static SCHEDULES_DIRECT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"/schedules-direct/([^/]+)/image/([^/]+)/?$").unwrap());
    let path = php_url::path(url).unwrap_or("");
    if let Some(captures) = MEDIA.captures(path) {
        return media_server_source_key(
            crate::support::numbers::int(&captures[1]),
            &rawurldecode(&captures[2]),
            &captures
                .get(3)
                .map_or_else(|| "Primary".to_owned(), |kind| rawurldecode(kind.as_str())),
        );
    }
    if let Some(captures) = SCHEDULES_DIRECT.captures(path) {
        return schedules_direct_source_key(&rawurldecode(&captures[1]), &rawurldecode(&captures[2]));
    }
    url.to_owned()
}

pub fn media_server_source_key(integration_id: i64, item_id: &str, image_type: &str) -> String {
    format!("media-server://{integration_id}/{item_id}/{image_type}")
}

pub fn schedules_direct_source_key(epg_uuid: &str, image_hash: &str) -> String {
    format!("schedules-direct://{epg_uuid}/{image_hash}")
}

/// `rawurldecode()`.
pub fn rawurldecode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && bytes[index + 1].is_ascii_hexdigit()
            && bytes[index + 2].is_ascii_hexdigit()
        {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("00");
            out.push(u8::from_str_radix(hex, 16).unwrap_or(0));
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A cache file's modification time, in seconds.
fn modified(file: &str) -> Option<i64> {
    let modified = std::fs::metadata(disk().join(file)).ok()?.modified().ok()?;
    let seconds = modified.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    i64::try_from(seconds).ok()
}

/// `isFresh()`.
fn is_fresh(file: &str, max_age_hours: Option<i64>) -> bool {
    match max_age_hours {
        None => true,
        Some(hours) => modified(file).is_some_and(|at| laravel::now().timestamp().as_second() - at < hours * 3600),
    }
}

/// What the cache reads beyond the disk: the settings and the app timezone.
pub struct Cache<'a> {
    pub settings: &'a GeneralSettings,
    pub timezone: &'a TimeZone,
}

impl Cache<'_> {
    /// `findImage()`: a cached copy sized for the profile (or the original), downscaling a
    /// wider cached original once into a size copy. Files older than `max_age_hours` count as
    /// missing.
    pub fn find_image(&self, key: &str, profile: Option<ImageProfile>, max_age_hours: Option<i64>) -> Option<String> {
        let original = find_cache_file(key);
        let fresh_original = original.clone().filter(|file| is_fresh(file, max_age_hours));
        let width = profile.and_then(|profile| profile.max_width(self.settings));
        let extension = read_metadata(key)
            .and_then(|meta| {
                meta.get("extension")
                    .filter(|value| !value.is_null())
                    .map(php::to_string)
            })
            .or_else(|| {
                original
                    .as_deref()
                    .map(|file| php_url::extension(php_url::basename(file)).to_lowercase())
            });
        let (Some(width), Some(extension)) = (
            width,
            extension.filter(|extension| php::truthy(&Value::String(extension.clone()))),
        ) else {
            return fresh_original;
        };
        // SVG scales losslessly on the client and is never rasterized here
        if extension == "svg" {
            return fresh_original;
        }
        let variant = variant_file_for(key, &extension, width);
        if exists(&variant) && is_fresh(&variant, max_age_hours) {
            return Some(variant);
        }
        let fresh_original = fresh_original?;
        // A header-only check, so an original that already fits is served without decoding
        let bytes = std::fs::read(disk().join(&fresh_original)).ok()?;
        let original_width = dimensions(&bytes).map(|(width, _)| i64::from(width));
        if original_width.is_none_or(|original| original == 0 || original <= width) {
            return Some(fresh_original);
        }
        // A failed resize stores the original bytes as this size's copy, so the work isn't
        // retried on every request
        let stored = self.optimize(&bytes, width).unwrap_or(bytes);
        let _ = std::fs::write(disk().join(&variant), stored);
        Some(variant)
    }

    /// `storeImage()`: fresh bytes cached, as a downscaled copy when the profile needs one,
    /// else as the original. Returns the file to serve.
    pub fn store_image(
        &self,
        key: &str,
        bytes: &[u8],
        content_type: Option<&str>,
        profile: Option<ImageProfile>,
        source_updated_at: Option<i64>,
    ) -> String {
        let _ = std::fs::create_dir_all(disk().join(CACHE_DIRECTORY));
        let extension = normalize_extension(content_type, Some(key));
        let width = if extension == "svg" {
            None
        } else {
            profile.and_then(|profile| profile.max_width(self.settings))
        };
        let optimized = width.and_then(|width| self.optimize(bytes, width));
        let file = match (&optimized, width) {
            (Some(_), Some(width)) => variant_file_for(key, &extension, width),
            _ => cache_file_for_url(key, &extension),
        };
        let _ = std::fs::write(disk().join(&file), optimized.as_deref().unwrap_or(bytes));
        write_metadata(
            key,
            &[
                ("file", optimized.is_none().then(|| Value::String(file.clone()))),
                ("extension", Some(Value::String(extension.clone()))),
                ("content_type", content_type.map(|kind| Value::String(kind.to_owned()))),
                (
                    "profile",
                    profile.map(|profile| Value::String(profile.name().to_owned())),
                ),
                ("source_updated_at", source_updated_at.map(Value::from)),
            ],
            self.timezone,
        );
        file
    }

    /// `optimize()`: downscaled to the width (aspect kept, never upscaled) in the source's
    /// format, or `None` when undecodable, already narrow enough, or no smaller.
    pub fn optimize(&self, bytes: &[u8], max_width: i64) -> Option<Vec<u8>> {
        let (width, height) = dimensions(bytes)?;
        if i64::from(width) <= max_width {
            return None;
        }
        if !within_pixel_limit(width, height) {
            tracing::warn!(width, height, "Image too large to resize, caching original");
            return None;
        }
        let format = image::guess_format(bytes).ok()?;
        let decoded = match image::load_from_memory_with_format(bytes, format) {
            Ok(decoded) => decoded,
            Err(error) => {
                tracing::warn!(width = max_width, error = %error, "Image optimization failed, caching original");
                return None;
            }
        };
        let target_width = u32::try_from(max_width).ok()?;
        let target_height = ((f64::from(height) * f64::from(target_width) / f64::from(width)).round() as u32).max(1);
        let resized = decoded.resize_exact(target_width, target_height, image::imageops::FilterType::Triangle);
        let mut out = Cursor::new(Vec::new());
        let encoded = match format {
            image::ImageFormat::Jpeg => {
                let encoder =
                    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality(self.settings).unwrap_or(75));
                resized.to_rgb8().write_with_encoder(encoder)
            }
            other => resized.write_to(&mut out, other),
        };
        if let Err(error) = encoded {
            tracing::warn!(width = max_width, error = %error, "Image optimization failed, caching original");
            return None;
        }
        let optimized = out.into_inner();
        (optimized.len() < bytes.len()).then_some(optimized)
    }
}

/// `getimagesizefromstring()`'s width and height.
pub fn dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
}

/// `withinPixelLimit()`.
pub fn within_pixel_limit(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && u64::from(width) * u64::from(height) <= MAX_IMAGE_PIXELS
}

/// The MIME type `getimagesizefromstring()` reports for raster bytes.
pub fn sniff_raster_mime(bytes: &[u8]) -> Option<&'static str> {
    dimensions(bytes)?;
    Some(match image::guess_format(bytes).ok()? {
        image::ImageFormat::Jpeg => "image/jpeg",
        image::ImageFormat::Png => "image/png",
        image::ImageFormat::Gif => "image/gif",
        image::ImageFormat::WebP => "image/webp",
        image::ImageFormat::Bmp => "image/bmp",
        _ => return None,
    })
}

/// `normalizeExtensionFromContentType()`.
pub fn normalize_extension(content_type: Option<&str>, source_url: Option<&str>) -> String {
    let kind = content_type.unwrap_or("").to_lowercase();
    for (needle, extension) in [
        ("jpeg", "jpg"),
        ("jpg", "jpg"),
        ("png", "png"),
        ("gif", "gif"),
        ("webp", "webp"),
        ("svg", "svg"),
        ("bmp", "bmp"),
        ("avif", "avif"),
    ] {
        if kind.contains(needle) {
            return extension.into();
        }
    }
    if let Some(url) = source_url.filter(|url| !url.is_empty()) {
        let extension = php_url::extension(php_url::basename(php_url::path(url).unwrap_or(""))).to_lowercase();
        if CACHED_EXTENSIONS.contains(&extension.as_str()) || extension == "jpeg" {
            return if extension == "jpeg" { "jpg".into() } else { extension };
        }
    }
    "png".into()
}

/// `contentTypeForFile()`: the sniffed image type, else by extension.
fn content_type_for_file(path: &Path, bytes: &[u8]) -> String {
    if let Some(mime) = sniff_raster_mime(bytes) {
        return mime.into();
    }
    if is_svg(bytes) {
        return "image/svg+xml".into();
    }
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("")
        .to_lowercase();
    match extension.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "avif" => "image/avif",
        _ => "image/png",
    }
    .into()
}

/// SVG bytes, by their opening tag.
pub fn is_svg(bytes: &[u8]) -> bool {
    static SVG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(<\?xml[^>]*>\s*)?<svg[\s>/]").unwrap());
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]);
    let head = head.trim_start();
    !head.is_empty() && SVG.is_match(head)
}

/// `gmdate('D, d M Y H:i:s \G\M\T', $at)`.
pub fn http_date(at: i64) -> String {
    laravel::time::Timestamp::from_second(at)
        .map(|at| {
            at.to_zoned_datetime(TimeZone::UTC)
                .strftime("%a, %d %b %Y %H:%M:%S GMT")
                .to_string()
        })
        .unwrap_or_default()
}

/// `streamResponse()`: a cached file with client cache headers. An image from another server
/// never runs script on the app's address, opened on its own included.
pub fn stream_response(file: &str, content_type: Option<&str>, max_age: i64, extra: &[(&str, String)]) -> Response {
    let path = disk().join(file);
    let bytes = std::fs::read(&path).unwrap_or_default();
    let content_type = content_type
        .filter(|kind| !kind.is_empty())
        .map_or_else(|| content_type_for_file(&path, &bytes), str::to_owned);
    let modified = modified(file).unwrap_or(0);
    let length = bytes.len();
    let mut response = Response::new(bytes);
    let headers = response.headers_mut();
    let mut set = |name: header::HeaderName, value: String| {
        if let Ok(value) = HeaderValue::from_str(&value) {
            headers.insert(name, value);
        }
    };
    set(header::CONTENT_TYPE, content_type);
    set(header::CONTENT_LENGTH, length.to_string());
    set(header::CACHE_CONTROL, format!("public, max-age={max_age}"));
    set(
        header::EXPIRES,
        http_date(laravel::now().timestamp().as_second() + max_age),
    );
    set(header::LAST_MODIFIED, http_date(modified));
    set(
        header::CONTENT_SECURITY_POLICY,
        "default-src 'none'; style-src 'unsafe-inline'; sandbox".to_owned(),
    );
    set(header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned());
    for (name, value) in extra {
        if let (Ok(name), Ok(value)) = (
            header::HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            headers.insert(name, value);
        }
    }
    response
}
