//! `App\Support\EpgProgrammeArtwork`: picks role-specific artwork out of a cached programme's
//! `images` list, read as PHP reads the decoded JSON (loose casts, lists or maps alike).

use serde_json::Value;

use crate::support::json;
use crate::support::numbers;
use crate::support::php_url;
use crate::support::strings;

/// A decoded array's values in order (a JSON list or object), or none for anything else.
pub fn values(images: Option<&Value>) -> Vec<&Value> {
    match images {
        Some(Value::Array(items)) => items.iter().collect(),
        Some(Value::Object(fields)) => fields.values().collect(),
        _ => Vec::new(),
    }
}

/// `trim((string) ($image[$key] ?? ''))`.
pub fn text(image: &Value, key: &str) -> String {
    strings::trim(&image.get(key).map(json::to_string).unwrap_or_default()).to_owned()
}

/// `(int) ($image[$key] ?? 0)`.
fn int(image: &Value, key: &str) -> i64 {
    image.get(key).map_or(0, json::int)
}

/// `urlGeometry()`: the single geometry the images declare for one URL, `(0, 0)` when none
/// declares any, `None` when entries for that URL disagree.
pub fn url_geometry(images: &[&Value], url: &str) -> Option<(i64, i64)> {
    let mut dimensions = (0, 0);
    for image in images {
        if !image.is_object() || text(image, "url") != url {
            continue;
        }
        let (width, height) = (int(image, "width"), int(image, "height"));
        if width <= 0 || height <= 0 {
            continue;
        }
        if dimensions != (0, 0) && dimensions != (width, height) {
            return None;
        }
        dimensions = (width, height);
    }
    Some(dimensions)
}

/// `poster()`: the portrait poster, keeping the selected URL when it is eligible, else the
/// known-portrait images first, then the largest.
pub fn poster<'a>(images: &[&'a Value], selected: Option<&Value>) -> Option<&'a Value> {
    let mut posters: Vec<&Value> = valid_images(images)
        .into_iter()
        .filter(|image| {
            let url = text(image, "url");
            let scheme = url.split_once(':').map(|(scheme, _)| scheme.to_lowercase());
            matches!(scheme.as_deref(), Some("http" | "https"))
                && match orientation(image).as_deref() {
                    Some("P") => matches!(kind(image).as_str(), "poster" | ""),
                    None => kind(image) == "poster" && (int(image, "width") <= 0 || int(image, "height") <= 0),
                    _ => false,
                }
        })
        .collect();

    let selected = strings::trim(&selected.map(json::to_string).unwrap_or_default()).to_owned();
    if let Some(found) = posters.iter().find(|poster| text(poster, "url") == selected) {
        return Some(found);
    }

    posters.sort_by(|a, b| {
        let rank = |image: &Value| (orientation(image).as_deref() == Some("P"), area(image));
        rank(b).cmp(&rank(a))
    });
    posters.first().copied()
}

/// `wide()`: the landscape image closest to 16:9, the widest on ties.
pub fn wide<'a>(images: &[&'a Value]) -> Option<&'a Value> {
    let mut best = None;
    let mut best_distance: Option<f64> = None;
    let mut best_width = 0;
    for image in valid_images(images) {
        let (width, height) = (int(image, "width"), int(image, "height"));
        if height <= 0 || width <= height {
            continue;
        }
        let distance = numbers::round((width as f64 / height as f64 - 16.0 / 9.0).abs(), 2);
        if best_distance.is_none_or(|best| distance < best || (distance == best && width > best_width)) {
            best = Some(image);
            best_distance = Some(distance);
            best_width = width;
        }
    }
    best
}

/// `backdrop()`: typed backdrops first, then programme (not still or cast) artwork, closest
/// to 16:9.
pub fn backdrop<'a>(images: &[&'a Value]) -> Option<&'a Value> {
    let programme_images: Vec<&Value> = valid_images(images)
        .into_iter()
        .filter(|image| !matches!(kind(image).as_str(), "still" | "screenshot" | "person" | "character"))
        .collect();
    let backdrops: Vec<&Value> = programme_images
        .iter()
        .copied()
        .filter(|image| {
            kind(image) == "backdrop"
                && match orientation(image).as_deref() {
                    Some("L") => true,
                    None => int(image, "width") <= 0 || int(image, "height") <= 0,
                    _ => false,
                }
        })
        .collect();

    wide(&backdrops)
        .or_else(|| backdrops.first().copied())
        .or_else(|| wide(&programme_images))
}

/// `still()`: a landscape (or unsized) still, closest to 16:9.
pub fn still<'a>(images: &[&'a Value]) -> Option<&'a Value> {
    let stills: Vec<&Value> = valid_images(images)
        .into_iter()
        .filter(|image| {
            kind(image) == "still"
                && match orientation(image).as_deref() {
                    Some("L") => true,
                    None => int(image, "width") <= 0 || int(image, "height") <= 0,
                    _ => false,
                }
        })
        .collect();
    wide(&stills).or_else(|| stills.first().copied())
}

/// `orientation()`: `P` or `L` from known dimensions, else the declared `orient`.
pub fn orientation(image: &Value) -> Option<String> {
    let (width, height) = (int(image, "width"), int(image, "height"));
    if width > 0 && height > 0 {
        return match height.cmp(&width) {
            std::cmp::Ordering::Greater => Some("P".into()),
            std::cmp::Ordering::Less => Some("L".into()),
            std::cmp::Ordering::Equal => None,
        };
    }
    let declared = text(image, "orient").to_uppercase();
    matches!(declared.as_str(), "P" | "L").then_some(declared)
}

/// `size()`: 1 small (<200px), 2 medium (<=400px), 3 large, else the declared size.
pub fn size(image: &Value) -> Option<i64> {
    let (width, height) = (int(image, "width"), int(image, "height"));
    if width > 0 && height > 0 {
        let largest = width.max(height);
        return Some(if largest < 200 {
            1
        } else if largest <= 400 {
            2
        } else {
            3
        });
    }
    let declared = int(image, "size");
    (1..=3).contains(&declared).then_some(declared)
}

/// `type()`.
pub fn kind(image: &Value) -> String {
    text(image, "type").to_lowercase()
}

/// `validImages()`: arrays whose URL passes `FILTER_VALIDATE_URL`.
fn valid_images<'a>(images: &[&'a Value]) -> Vec<&'a Value> {
    images
        .iter()
        .copied()
        .filter(|image| image.is_object() && php_url::is_valid(&text(image, "url")))
        .collect()
}

fn area(image: &Value) -> i64 {
    int(image, "width").max(0) * int(image, "height").max(0)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn picks_posters_and_backdrops_like_the_editor() {
        let images = json!([
            {"url": "https://img.test/wide.jpg", "type": "", "width": 1920, "height": 1080},
            {"url": "https://img.test/tall.jpg", "type": "poster", "width": 600, "height": 900},
            {"url": "https://img.test/small-tall.jpg", "type": "", "width": 200, "height": 300},
            {"url": "https://img.test/back.jpg", "type": "backdrop", "orient": "l"},
            {"url": "not a url", "type": "still"},
        ]);
        let list = values(Some(&images));

        let poster = poster(&list, None).unwrap();
        assert_eq!(text(poster, "url"), "https://img.test/tall.jpg");
        let chosen = super::poster(&list, Some(&json!(" https://img.test/small-tall.jpg "))).unwrap();
        assert_eq!(text(chosen, "url"), "https://img.test/small-tall.jpg");
        assert_eq!(text(backdrop(&list).unwrap(), "url"), "https://img.test/back.jpg");
        assert_eq!(url_geometry(&list, "https://img.test/wide.jpg"), Some((1920, 1080)));
        assert_eq!(size(list[0]), Some(3));
        assert_eq!(orientation(list[3]).as_deref(), Some("L"));
    }
}
