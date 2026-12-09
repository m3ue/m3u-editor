//! The parts of `DvrArtworkService` the library integration uses: the signed URLs of the
//! generated poster and backdrop for a channel logo (the editor renders them on request), and
//! whether the logo can be fetched at all, which also warms the logo cache they're rendered
//! from.

use std::collections::HashMap;

use laravel::time::tz::TimeZone;

use crate::media::logo_cache::{self, Cache, MAX_IMAGE_BYTES};
use crate::support::settings::GeneralSettings;
use crate::support::{hash, network_guard, url};

pub const POSTER: &str = "poster";
pub const BACKDROP: &str = "backdrop";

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

    /// `logoBytes() !== null`: the logo proxy's cached copy, else the logo fetched behind the
    /// private-network guard and added to that cache under its sniffed type.
    async fn logo_bytes(&self, logo_url: &str) -> bool {
        let source_key = logo_cache::source_key_for_url(logo_url);
        if logo_cache::find_any_copy(&source_key).is_some() {
            return true;
        }
        let Some(response) = network_guard::get(logo_url, None).await else {
            return false;
        };
        let bytes = if response.successful() {
            response.bytes().to_vec()
        } else {
            Vec::new()
        };
        let mime_type = if bytes.len() <= MAX_IMAGE_BYTES && !bytes.is_empty() {
            logo_cache::sniff_raster_mime(&bytes)
        } else {
            None
        };
        let Some(mime_type) = mime_type else {
            return false;
        };
        let cache = Cache {
            settings: self.settings,
            timezone: self.timezone,
        };
        cache.store_image(&source_key, &bytes, Some(mime_type), None, None);
        true
    }
}
