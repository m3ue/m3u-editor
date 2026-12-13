//! `DvrArtworkService`: library artwork for DVR recordings no metadata provider matched. The
//! channel logo becomes the title logo, and the poster and backdrop are rendered from it: a
//! soft wash of the logo's own colors, shaded where clients draw text, with the logo centered
//! on the poster. Art depends only on the logo, so it's rendered once per logo and kept with
//! the cached logos.
//!
//! The rendering follows the editor's GD steps; the JPEG bytes aren't GD's.

use std::collections::HashMap;

use image::codecs::jpeg::JpegEncoder;
use image::imageops::{self, FilterType};
use image::{DynamicImage, Rgba, RgbaImage};
use laravel::time::tz::TimeZone;

use crate::media::logo_cache::{self, Cache, MAX_IMAGE_BYTES};
use crate::support::settings::GeneralSettings;
use crate::support::{hash, network_guard, php_url, storage, url};

pub const POSTER: &str = "poster";
pub const BACKDROP: &str = "backdrop";

/// Bumped when the rendering changes, so cached art is rendered again.
const RENDER_VERSION: u32 = 1;

/// How long art rendered without the logo is served before the logo is fetched again.
const LOGO_RETRY_HOURS: i64 = 1;

/// `#14151b`.
const BASE_COLOR: Rgba<u8> = Rgba([0x14, 0x15, 0x1b, 255]);

const SHADE_COLOR: Rgba<u8> = Rgba([10, 10, 14, 255]);

/// `url()`: the signed URL of the `kind` art for the logo, signed on its relative path (as the
/// DVR stream URL is) so it survives a host or port change.
pub fn url(kind: &str, logo_url: &str) -> String {
    let logo = hash::base64_encode(logo_url.as_bytes())
        .replace('+', "-")
        .replace('/', "_")
        .trim_end_matches('=')
        .to_string();
    format!(
        "{}{}",
        url::console_root(),
        url::signed_relative(&format!("/dvr/artwork/{kind}/{logo}.jpg"))
    )
}

/// One integration's view of the logos it checks: each is fetched at most once.
pub struct Logos<'a> {
    settings: &'a GeneralSettings,
    timezone: &'a TimeZone,
    usable: HashMap<String, bool>,
}

impl<'a> Logos<'a> {
    pub fn new(settings: &'a GeneralSettings, timezone: &'a TimeZone) -> Self {
        Self {
            settings,
            timezone,
            usable: HashMap::new(),
        }
    }

    /// `hasUsableLogo()`: whether the logo is cached or can be fetched as a raster image.
    pub async fn has_usable_logo(&mut self, logo_url: &str) -> bool {
        if let Some(usable) = self.usable.get(logo_url) {
            return *usable;
        }
        let usable = self.logo_bytes(logo_url).await;
        self.usable.insert(logo_url.to_string(), usable);
        usable
    }

    async fn logo_bytes(&self, logo_url: &str) -> bool {
        logo_bytes(self.settings, self.timezone, logo_url).await.is_some()
    }
}

/// `logoBytes()`: the logo proxy's cached copy, else the logo fetched behind the
/// private-network guard and added to that cache under its sniffed type.
async fn logo_bytes(settings: &GeneralSettings, timezone: &TimeZone, logo_url: &str) -> Option<Vec<u8>> {
    let source_key = logo_cache::source_key_for_url(logo_url);
    if let Some(cached) = logo_cache::find_any_copy(&source_key) {
        return std::fs::read(storage::local_disk().join(cached)).ok();
    }
    let response = network_guard::get(logo_url, None).await?;
    let bytes = if response.successful() {
        response.bytes().to_vec()
    } else {
        Vec::new()
    };
    let mime_type = if bytes.len() <= MAX_IMAGE_BYTES {
        raster_mime_type(&bytes)
    } else {
        None
    };
    let mime_type = mime_type?;
    let cache = Cache { settings, timezone };
    cache.store_image(&source_key, &bytes, Some(mime_type), None, None);
    Some(bytes)
}

/// `rasterMimeType()`: the image type of raster bytes small enough to decode safely.
fn raster_mime_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.is_empty() {
        return None;
    }
    let mime_type = logo_cache::sniff_raster_mime(bytes)?;
    let (width, height) = logo_cache::dimensions(bytes)?;
    logo_cache::within_pixel_limit(width, height).then_some(mime_type)
}

/// `decodeLogoParameter()`: the logo URL a route's `{logo}` carries (URL-safe base64 without
/// padding), when it's a valid URL.
pub fn decode_logo_parameter(encoded: &str) -> Option<String> {
    if encoded.len() % 4 == 1 {
        return None;
    }
    let decoded = String::from_utf8(hash::base64_decode(&encoded.replace('-', "+").replace('_', "/"))).ok()?;
    php_url::is_valid(&decoded).then_some(decoded)
}

/// `cachedFile()`: the cached file (on the local disk) holding the `kind` art for the logo,
/// rendering it first when needed. Art rendered without the logo (it couldn't be fetched) is
/// reused for an hour, so a logo host that was briefly down gets another chance.
pub async fn cached_file(
    settings: &GeneralSettings,
    timezone: &TimeZone,
    kind: &str,
    logo_url: &str,
) -> laravel::Result<String> {
    let source_key = format!("dvr-art://v{RENDER_VERSION}/{kind}/{logo_url}");
    let without_logo_key = format!("dvr-art://v{RENDER_VERSION}/{kind}/no-logo/{logo_url}");
    let cache = Cache { settings, timezone };
    if let Some(cached) = cache
        .find_image(&source_key, None, None)
        .or_else(|| cache.find_image(&without_logo_key, None, Some(LOGO_RETRY_HOURS)))
    {
        return Ok(cached);
    }

    let logo = logo_bytes(settings, timezone, logo_url).await;
    let kind_owned = kind.to_owned();
    let has_logo = logo.is_some();
    let jpeg = laravel::task::spawn_blocking(move || render(&kind_owned, logo.as_deref()))
        .await
        .map_err(|error| laravel::Error::msg(error.to_string()))??;
    let key = if has_logo { source_key } else { without_logo_key };
    Ok(cache.store_image(&key, &jpeg, Some("image/jpeg"), None, None))
}

/// `render()`: the `kind` art as JPEG bytes. Without a usable logo it's the plain base color,
/// so a broken logo never breaks the card.
pub fn render(kind: &str, logo_bytes: Option<&[u8]>) -> laravel::Result<Vec<u8>> {
    let (width, height) = match kind {
        POSTER => (600, 900),
        BACKDROP => (1280, 720),
        _ => {
            return Err(laravel::Error::msg(format!("Unknown DVR artwork kind [{kind}]")));
        }
    };
    let logo = logo_bytes
        .filter(|bytes| raster_mime_type(bytes).is_some())
        .and_then(|bytes| image::load_from_memory(bytes).ok())
        .map(|logo| logo.to_rgba8());

    let mut canvas = match &logo {
        Some(logo) => ambient_wash(logo, width, height),
        None => RgbaImage::from_pixel(width, height, BASE_COLOR),
    };

    // Darker toward the bottom (and the left on backdrops), where clients draw the title,
    // rating chips and clearlogo over the art
    shade(&mut canvas, true, 0.35, 0.85);
    if kind == BACKDROP {
        shade(&mut canvas, false, 0.45, 0.6);
    }

    if let Some(logo) = logo.filter(|_| kind == POSTER) {
        let fitted = scale_down(
            &logo,
            (f64::from(width) * 0.7) as u32,
            (f64::from(height) * 0.32) as u32,
        );
        let x = (i64::from(width) - i64::from(fitted.width())) / 2;
        let y = (i64::from(height) - i64::from(fitted.height())) / 2 + (-f64::from(height) * 0.06) as i64;
        imageops::overlay(&mut canvas, &fitted, x, y);
    }

    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 85)
        .encode_image(&DynamicImage::ImageRgba8(canvas).to_rgb8())
        .map_err(|error| laravel::Error::msg(error.to_string()))?;
    Ok(jpeg)
}

/// `ambientWash()`: the logo shrunk to a few pixels over the base color, blurred, scaled back
/// up bilinearly, then dimmed toward the base color.
fn ambient_wash(logo: &RgbaImage, width: u32, height: u32) -> RgbaImage {
    let (tiny_width, tiny_height) = if width >= height { (6, 4) } else { (4, 6) };
    let tiny = DynamicImage::ImageRgba8(logo.clone())
        .resize_to_fill(tiny_width, tiny_height, FilterType::Triangle)
        .to_rgba8();
    let mut sample = RgbaImage::from_pixel(tiny_width, tiny_height, BASE_COLOR);
    imageops::overlay(&mut sample, &tiny, 0, 0);
    let mut blurred = imageops::resize(&sample, tiny_width * 8, tiny_height * 8, FilterType::Triangle);
    for _ in 0..40 {
        blurred = gaussian_blur(&blurred);
    }
    let mut wash = imageops::resize(&blurred, width, height, FilterType::Triangle);
    // GD alpha 51 of 127 transparent
    blend_all(&mut wash, BASE_COLOR, 1.0 - 51.0 / 127.0);
    wash
}

/// GD's `IMG_FILTER_GAUSSIAN_BLUR`: one pass of the 3x3 kernel 1-2-1, edges clamped.
fn gaussian_blur(image: &RgbaImage) -> RgbaImage {
    const KERNEL: [[u32; 3]; 3] = [[1, 2, 1], [2, 4, 2], [1, 2, 1]];
    let (width, height) = image.dimensions();
    RgbaImage::from_fn(width, height, |x, y| {
        let mut sums = [0u32; 4];
        for (row, weights) in KERNEL.iter().enumerate() {
            for (column, weight) in weights.iter().enumerate() {
                let sample_x = (i64::from(x) + column as i64 - 1).clamp(0, i64::from(width) - 1) as u32;
                let sample_y = (i64::from(y) + row as i64 - 1).clamp(0, i64::from(height) - 1) as u32;
                let pixel = image.get_pixel(sample_x, sample_y);
                for (sum, channel) in sums.iter_mut().zip(pixel.0) {
                    *sum += weight * u32::from(channel);
                }
            }
        }
        Rgba(sums.map(|sum| ((sum + 8) / 16) as u8))
    })
}

/// `shade()`: a dark gradient laid over the image a line at a time, clear up to `from` (a
/// fraction of the height, or of the width from the right when not `vertical`), eased to
/// `strength` opacity at the far edge.
fn shade(image: &mut RgbaImage, vertical: bool, from: f64, strength: f64) {
    let (width, height) = image.dimensions();
    let length = if vertical { height } else { width };
    let start = (f64::from(length) * from) as u32;
    for offset in start..length {
        let opacity = strength * (f64::from(offset - start + 1) / f64::from(length - start)).powf(1.6);
        // GD's 7-bit alpha
        let alpha = (127.0 * (1.0 - opacity)).round();
        let opacity = 1.0 - alpha / 127.0;
        if vertical {
            for x in 0..width {
                blend(image.get_pixel_mut(x, offset), SHADE_COLOR, opacity);
            }
        } else {
            let x = length - 1 - offset;
            for y in 0..height {
                blend(image.get_pixel_mut(x, y), SHADE_COLOR, opacity);
            }
        }
    }
}

/// `scaleDown()`: fitted within the box, aspect kept, never enlarged.
fn scale_down(image: &RgbaImage, max_width: u32, max_height: u32) -> RgbaImage {
    let (width, height) = image.dimensions();
    if width <= max_width && height <= max_height {
        return image.clone();
    }
    let ratio = (f64::from(max_width) / f64::from(width)).min(f64::from(max_height) / f64::from(height));
    let fitted_width = ((f64::from(width) * ratio).round() as u32).max(1);
    let fitted_height = ((f64::from(height) * ratio).round() as u32).max(1);
    imageops::resize(image, fitted_width, fitted_height, FilterType::Triangle)
}

fn blend_all(image: &mut RgbaImage, color: Rgba<u8>, opacity: f64) {
    for pixel in image.pixels_mut() {
        blend(pixel, color, opacity);
    }
}

fn blend(pixel: &mut Rgba<u8>, color: Rgba<u8>, opacity: f64) {
    for channel in 0..3 {
        let under = f64::from(pixel.0[channel]);
        pixel.0[channel] = (under + (f64::from(color.0[channel]) - under) * opacity).round() as u8;
    }
    pixel.0[3] = 255;
}
