//! `App\Support\TmdbEnrichment`: keeping what TMDB wrote on a row when a provider or media
//! server refresh replaces its `info` / `metadata`.

use serde_json::{Map, Value};

use crate::support::json;

/// Keys only TMDB enrichment writes (their presence also marks a row as enriched).
pub const PROVIDER_ABSENT_KEYS: [&str; 7] = [
    "cast_list",
    "clearlogo",
    "related_tmdb",
    "content_rating",
    "networks",
    "tmdb_certification",
    "studios",
];
/// FetchTmdbIds' bookkeeping markers, carried over like `PROVIDER_ABSENT_KEYS`.
pub const TMDB_MARKER_KEYS: [&str; 2] = ["tmdb_genre_checked", "tmdb_episodes_checked_at"];
/// Fields TMDB only fills when the provider left them empty.
pub const TMDB_FILLED_KEYS: [&str; 3] = ["plot", "cover", "cover_big"];
/// `MEDIA_SERVER_PREFERRED_VOD_INFO_KEYS`: VOD `info` keys a TMDB-checked channel keeps over a
/// media server sync.
pub const MEDIA_SERVER_PREFERRED_VOD_INFO_KEYS: [&str; 11] = [
    "backdrop_path",
    "cast",
    "director",
    "youtube_trailer",
    "rating",
    "vote_count",
    "cast_list",
    "clearlogo",
    "studios",
    "cover_big",
    "plot",
];
/// `PREFERRED_SERIES_METADATA_KEYS`.
pub const PREFERRED_SERIES_METADATA_KEYS: [&str; 1] = ["vote_count"];
/// `MEDIA_SERVER_PREFERRED_SERIES_METADATA_KEYS`.
/// `PREFERRED_VOD_INFO_KEYS`: VOD info keys an enriched title keeps over the provider's.
pub const PREFERRED_VOD_INFO_KEYS: [&str; 6] = [
    "backdrop_path",
    "cast",
    "director",
    "youtube_trailer",
    "rating",
    "vote_count",
];

/// `PREFERRED_SERIES_COLUMNS`: series columns an enriched series keeps over a refresh.
pub const PREFERRED_SERIES_COLUMNS: [&str; 6] = [
    "backdrop_path",
    "cast",
    "director",
    "youtube_trailer",
    "rating",
    "rating_5based",
];

/// `TmdbEnrichment::isEnriched()`: TMDB-only keys present.
pub fn is_enriched(existing: &Map<String, Value>) -> bool {
    PROVIDER_ABSENT_KEYS.iter().any(|key| existing.contains_key(*key))
}

/// `TmdbEnrichment::isTmdbChecked()`: TMDB enrichment has run on the row.
pub fn is_tmdb_checked(existing: &Map<String, Value>) -> bool {
    existing.contains_key("related_tmdb")
}

pub const MEDIA_SERVER_PREFERRED_SERIES_METADATA_KEYS: [&str; 4] = ["vote_count", "cast_list", "clearlogo", "networks"];

/// `TmdbEnrichment::preserveOnProviderRefresh($existing, $incoming, $preferredKeys)`: TMDB-only
/// keys carried over when the refresh didn't send them, TMDB-filled fields kept over blanks on
/// a TMDB-checked row, and (on an enriched row) the preferred keys kept over the refresh.
pub fn preserve_on_provider_refresh(
    existing: &Map<String, Value>,
    incoming: Option<Map<String, Value>>,
    preferred: &[&str],
) -> Option<Map<String, Value>> {
    let mut incoming = incoming?;
    if existing.is_empty() {
        return Some(incoming);
    }
    for key in PROVIDER_ABSENT_KEYS.iter().chain(TMDB_MARKER_KEYS.iter()) {
        if let Some(value) = existing.get(*key)
            && !incoming.contains_key(*key)
        {
            incoming.insert((*key).into(), value.clone());
        }
    }
    if existing.contains_key("related_tmdb") {
        for key in TMDB_FILLED_KEYS {
            if json::blank(incoming.get(key)) && !json::blank(existing.get(key)) {
                incoming.insert(key.into(), existing[key].clone());
            }
        }
    }
    let enriched = PROVIDER_ABSENT_KEYS.iter().any(|key| existing.contains_key(*key));
    if !preferred.is_empty() && enriched {
        for key in preferred {
            if !json::blank(existing.get(*key)) {
                incoming.insert((*key).into(), existing[*key].clone());
            }
        }
    }
    Some(incoming)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keeps_tmdb_enrichment_across_provider_refreshes() {
        let existing = json!({"plot": "TMDB plot", "related_tmdb": [1], "clearlogo": "x.png", "cover": ""});
        let incoming = json!({"plot": " ", "name": "Movie"});
        let merged = preserve_on_provider_refresh(
            existing.as_object().unwrap(),
            Some(incoming.as_object().unwrap().clone()),
            &[],
        )
        .unwrap();
        assert_eq!(
            Value::Object(merged),
            json!({"plot": "TMDB plot", "name": "Movie", "clearlogo": "x.png", "related_tmdb": [1]})
        );
    }

    #[test]
    fn keeps_preferred_keys_on_an_enriched_row() {
        let existing = json!({"cast": "TMDB cast", "clearlogo": "x.png", "rating": ""});
        let incoming = json!({"cast": "Server cast", "rating": 7});
        let merged = preserve_on_provider_refresh(
            existing.as_object().unwrap(),
            Some(incoming.as_object().unwrap().clone()),
            &["cast", "rating"],
        )
        .unwrap();
        assert_eq!(
            Value::Object(merged),
            json!({"cast": "TMDB cast", "rating": 7, "clearlogo": "x.png"})
        );
    }
}
