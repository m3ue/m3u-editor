//! `SchedulesDirectService`'s program artwork: the best images per XMLTV type, and their
//! proxied URLs.

use serde_json::{Value, json};

use crate::support::json::{int, to_string};

/// `selectBestArtwork()`: the best 1-2 images per type (2 posters, 1 of the rest), plus the
/// best 16:9 image when none of those picks is one, since guides frame programme art as 16:9.
pub fn select_best(items: &[Value], base_url: &str, epg_uuid: &str) -> Vec<Value> {
    // Grouped by type, in the order each type first appears
    let mut groups: Vec<(&'static str, Vec<&Value>)> = Vec::new();
    for artwork in items {
        if !artwork.get("uri").is_some_and(crate::support::json::truthy) {
            continue;
        }
        let kind = xmltv_type(&artwork.get("category").map(to_string).unwrap_or_default());
        if kind.is_empty() {
            continue;
        }
        match groups.iter_mut().find(|(group, _)| *group == kind) {
            Some((_, artworks)) => artworks.push(artwork),
            None => groups.push((kind, vec![artwork])),
        }
    }

    let mut selected = Vec::new();
    for (kind, artworks) in &groups {
        let mut sorted = artworks.clone();
        sorted.sort_by_key(|artwork| std::cmp::Reverse(score(artwork)));
        let limit = if *kind == "poster" { 2 } else { 1 };
        for artwork in sorted.into_iter().take(limit) {
            selected.push(info(artwork, kind, base_url, epg_uuid));
        }
    }

    if !selected.iter().any(is_wide) {
        let mut best: Option<(&str, &Value)> = None;
        for (kind, artworks) in &groups {
            for artwork in artworks {
                if is_wide(artwork) && best.is_none_or(|(_, best)| score(artwork) > score(best)) {
                    best = Some((kind, artwork));
                }
            }
        }
        if let Some((kind, artwork)) = best {
            selected.push(info(artwork, kind, base_url, epg_uuid));
        }
    }
    selected
}

/// `buildArtworkInfo()`: the XMLTV icon attributes of one image. `last_update` is its
/// `lastUpdate` as a UNIX timestamp, which the image proxy versions its copy by.
fn info(artwork: &Value, kind: &str, base_url: &str, epg_uuid: &str) -> Value {
    let uri = artwork.get("uri").map(to_string).unwrap_or_default();
    let last_update = artwork
        .get("lastUpdate")
        .filter(|value| !value.is_null())
        .and_then(|value| strtotime(&to_string(value)));
    let width = artwork
        .get("width")
        .filter(|value| !value.is_null())
        .cloned()
        .unwrap_or(json!(0));
    let height = artwork
        .get("height")
        .filter(|value| !value.is_null())
        .cloned()
        .unwrap_or(json!(0));
    let (pixels_width, pixels_height) = (int(&width), int(&height));
    json!({
        "uri": uri,
        "last_update": last_update,
        "url": image_url(&uri, base_url, epg_uuid, last_update),
        "type": kind,
        "width": width,
        "height": height,
        "orient": if pixels_width == 0 || pixels_height == 0 || pixels_width <= pixels_height { "P" } else { "L" },
        "size": match pixels_width * pixels_height {
            pixels if pixels >= 1_000_000 => "3",
            pixels if pixels >= 250_000 => "2",
            _ => "1",
        },
        "category": artwork.get("category").filter(|value| !value.is_null()).cloned().unwrap_or(json!("")),
        "tier": artwork.get("tier").filter(|value| !value.is_null()).cloned().unwrap_or(json!("")),
    })
}

/// `isWideArtwork()`: 16:9 by the `aspect` field, or for a picked image its dimensions.
fn is_wide(artwork: &Value) -> bool {
    if let Some(aspect) = artwork.get("aspect").filter(|aspect| !aspect.is_null()) {
        return aspect.as_str() == Some("16x9");
    }
    let width = artwork.get("width").map_or(0, int);
    let height = artwork.get("height").map_or(0, int);
    height > 0 && (width as f64 / height as f64 - 16.0 / 9.0).abs() < 0.05
}

/// `calculateArtworkScore()`: resolution, then tier, then category.
fn score(artwork: &Value) -> i64 {
    let pixels = artwork.get("width").map_or(0, int) * artwork.get("height").map_or(0, int);
    let mut score = match pixels {
        pixels if pixels >= 1_000_000 => 100,
        pixels if pixels >= 500_000 => 80,
        pixels if pixels >= 250_000 => 60,
        pixels if pixels >= 100_000 => 40,
        _ => 20,
    };
    score += match artwork
        .get("tier")
        .map(to_string)
        .unwrap_or_default()
        .to_lowercase()
        .as_str()
    {
        "episode" => 50,
        "season" => 40,
        "series" => 30,
        _ => 20,
    };
    let category = artwork
        .get("category")
        .map(to_string)
        .unwrap_or_default()
        .to_lowercase();
    score += if category.contains("iconic") {
        30
    } else if category.contains("poster") {
        25
    } else if category.contains("banner-l1") {
        20
    } else if category.contains("banner") {
        10
    } else {
        0
    };
    score
}

/// `mapSchedulesDirectCategoryToXMLTV()`: empty for logos, which are skipped.
fn xmltv_type(category: &str) -> &'static str {
    match category.to_lowercase().as_str() {
        "iconic" | "poster art" | "box art" => "poster",
        "banner" | "banner-l1" | "banner-l2" | "banner-l3" | "banner-lo" | "banner-lot" => "backdrop",
        "scene still" | "photo" | "still" => "still",
        "cast ensemble" | "cast in character" => "character",
        "photo-headshot" => "person",
        "logo" | "staple" => "",
        _ => "poster",
    }
}

/// `buildImageUrl()`: an image proxied by the editor, versioned by its `lastUpdate` since
/// SchedulesDirect URIs aren't content hashes.
pub fn image_url(uri: &str, base_url: &str, epg_uuid: &str, last_update: Option<i64>) -> String {
    if uri.starts_with("https://") {
        return uri.to_owned();
    }
    let version = last_update
        .filter(|stamp| *stamp != 0)
        .map(|stamp| format!("?v={stamp}"))
        .unwrap_or_default();
    format!("{base_url}/schedules-direct/{epg_uuid}/image/{uri}{version}")
}

/// `strtotime()` of SchedulesDirect's `lastUpdate` (ISO 8601, or a date and time in UTC).
fn strtotime(value: &str) -> Option<i64> {
    if let Ok(at) = value.parse::<laravel::time::Timestamp>() {
        return Some(at.as_second());
    }
    value
        .parse::<laravel::time::civil::DateTime>()
        .ok()
        .and_then(|at| at.to_zoned_datetime(laravel::time::tz::TimeZone::UTC).ok())
        .map(|at| at.timestamp().as_second())
        .filter(|stamp| *stamp != 0)
}
