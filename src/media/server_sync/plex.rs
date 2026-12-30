//! `PlexService`'s library reads: the movie and show sections (or the selected ones), each
//! section's items, a show's details, seasons and episodes, every item normalized to the
//! Emby/Jellyfin shape the sync reads (`normalizeItem()`).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{Sync, list};
use crate::support::json;

/// The selected library keys per type, when the integration has a library selection.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlexLibraries {
    /// `getSelectedLibraryIdsForType('movies')`.
    #[serde(default)]
    pub movies: Vec<String>,
    /// `getSelectedLibraryIdsForType('tvshows')`.
    #[serde(default)]
    pub tvshows: Vec<String>,
}

/// `normalizeItem()`.
pub fn normalize(item: &Value) -> Value {
    let get = |key: &str| item.get(key).filter(|value| !value.is_null());
    let filled = |key: &str| get(key).filter(|value| json::truthy(value));

    let people: Vec<Value> = list(item.get("Role"))
        .iter()
        .map(|person| {
            let thumb = person.get("thumb").filter(|thumb| !thumb.is_null());
            json!({
                "Name": person.get("tag").filter(|tag| !tag.is_null()).or(person.get("name")).cloned().unwrap_or(Value::Null),
                "Type": "Actor",
                "Role": person.get("role").cloned().unwrap_or(Value::Null),
                // Plex only exposes its own agent id; `thumb` is an absolute URL when present
                "PrimaryImageUrl": thumb
                    .filter(|thumb| json::to_string(thumb).starts_with("http"))
                    .cloned()
                    .unwrap_or(Value::Null),
            })
        })
        .collect();
    let directors: Vec<Value> = list(item.get("Director"))
        .iter()
        .filter(|director| director.get("tag").is_some_and(|tag| !tag.is_null()))
        .map(|director| director["tag"].clone())
        .collect();

    let mut provider_ids = Map::new();
    provider_ids.insert("Tmdb".into(), Value::Null);
    provider_ids.insert("Tvdb".into(), Value::Null);
    provider_ids.insert("Imdb".into(), Value::Null);
    for guid in list(item.get("Guid")) {
        let Some(id) = guid.get("id").filter(|id| json::truthy(id)).map(json::to_string) else {
            continue;
        };
        for (prefix, key) in [("tmdb://", "Tmdb"), ("tvdb://", "Tvdb"), ("imdb://", "Imdb")] {
            if id.starts_with(prefix) {
                provider_ids.insert(key.into(), json!(id.replace(prefix, "")));
                break;
            }
        }
    }

    let media = list(item.get("Media"));
    let bitrate = media
        .first()
        .and_then(|first| first.get("bitrate"))
        .filter(|bitrate| json::truthy(bitrate))
        .map(json::int);
    let file = media
        .first()
        .and_then(|first| first.pointer("/Part/0/file"))
        .filter(|file| !file.is_null())
        .cloned()
        .unwrap_or(Value::Null);

    let kind = get("type").map(json::to_string).unwrap_or_default();
    let mut kind_chars = kind.chars();
    let kind = match kind_chars.next() {
        Some(first) => first.to_ascii_uppercase().to_string() + kind_chars.as_str(),
        None => String::new(),
    };

    json!({
        "Id": item.get("ratingKey").cloned().unwrap_or(Value::Null),
        "Name": item.get("title").cloned().unwrap_or(Value::Null),
        "OriginalTitle": get("originalTitle").cloned().unwrap_or(Value::Null),
        "Type": kind,
        "ProductionYear": get("year").cloned().unwrap_or(Value::Null),
        "PremiereDate": get("originallyAvailableAt").cloned().unwrap_or(Value::Null),
        // When the item was added to the library, as `gmdate('Y-m-d\TH:i:s\Z')`
        "DateCreated": filled("addedAt").map(|added| gmdate_iso(json::int(added))).map_or(Value::Null, Value::String),
        "Path": file,
        // Prefer the audience score, else the critic score
        "CommunityRating": get("audienceRating").or_else(|| get("rating")).cloned().unwrap_or(Value::Null),
        "OfficialRating": get("contentRating").cloned().unwrap_or(Value::Null),
        "Overview": get("summary").cloned().unwrap_or(Value::Null),
        "RunTimeTicks": get("duration").map_or(Value::Null, |duration| match duration.as_i64() {
            Some(milliseconds) => json!(milliseconds * 10_000),
            None => json!(json::float(duration) * 10_000.0),
        }),
        "IndexNumber": get("index").cloned().unwrap_or(Value::Null),
        "ParentIndexNumber": get("parentIndex").cloned().unwrap_or(Value::Null),
        "Genres": list(item.get("Genre")).iter().map(|genre| genre.get("tag").cloned().unwrap_or(Value::Null)).collect::<Vec<_>>(),
        "Studios": filled("studio").map_or_else(|| json!([]), |studio| json!([{ "Name": studio }])),
        "People": people,
        "Directors": directors,
        "ImageTags": {
            "Primary": get("thumb").cloned().unwrap_or(Value::Null),
            "Backdrop": get("art").cloned().unwrap_or(Value::Null),
        },
        "BackdropImageTags": filled("art").map_or_else(|| json!([]), |art| json!([art])),
        "MediaSources": media.iter().map(|source| json!({
            "Container": source.get("container").filter(|value| !value.is_null()).cloned().unwrap_or(Value::Null),
            "Bitrate": source.get("bitrate").filter(|value| !value.is_null()).cloned().unwrap_or(Value::Null),
        })).collect::<Vec<_>>(),
        "Bitrate": bitrate,
        "ProviderIds": provider_ids,
    })
}

/// `gmdate('Y-m-d\TH:i:s\Z', $seconds)`.
fn gmdate_iso(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let time = seconds.rem_euclid(86_400);
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        time / 3600,
        time % 3600 / 60,
        time % 60
    )
}

impl Sync<'_> {
    /// `fetchPlexLibraries()`: the sections of a type (`movie` or `show`), only the selected
    /// ones when the integration has a selection. A failed listing fails the sync, since the
    /// cleanup would remove what no section lists.
    async fn plex_sections(&self, kind: &str) -> laravel::Result<Vec<Value>> {
        let data = self.get("/library/sections", &[]).await.map_err(|error| {
            tracing::error!(integration_id = self.options.integration_id, %error, "PlexService: Error fetching libraries");
            laravel::Error::msg(format!("Failed to fetch libraries from the media server: {error}"))
        })?;
        let sections = list(data.pointer("/MediaContainer/Directory"));
        let selected = self.options.plex_libraries.as_ref().map(|libraries| {
            if kind == "movie" {
                &libraries.movies
            } else {
                &libraries.tvshows
            }
        });
        Ok(sections
            .into_iter()
            .filter(|section| {
                section
                    .get("type")
                    .is_some_and(|value| json::loose_eq(value, &json!(kind)))
            })
            .filter(|section| match selected {
                Some(ids) => {
                    let key = section.get("key").cloned().unwrap_or(Value::Null);
                    ids.iter().any(|id| json::loose_eq(&key, &json!(id)))
                }
                None => true,
            })
            .collect())
    }

    /// `fetchMovies()` / `fetchSeries()`: every item of the sections; a failed section fails
    /// the sync, since a partial list would remove what it misses.
    pub(super) async fn plex_items(&self, kind: &str, label: &str) -> laravel::Result<Vec<Value>> {
        let mut items = Vec::new();
        for section in self.plex_sections(kind).await? {
            let key = json::to_string(section.get("key").unwrap_or(&Value::Null));
            let data = self
                .get(&format!("/library/sections/{key}/all"), &[("includeGuids".into(), "1".into())])
                .await
                .map_err(|error| {
                    tracing::error!(integration_id = self.options.integration_id, library_id = key, %error, "PlexService: Error fetching {label} from library");
                    laravel::Error::msg(format!("Failed to fetch {label} from the media server: {error}"))
                })?;
            items.extend(list(data.pointer("/MediaContainer/Metadata")).iter().map(normalize));
        }
        Ok(items)
    }

    /// `fetchSeriesDetails()`: null when the request fails.
    pub(super) async fn plex_series_details(&self, series_id: &str) -> Option<Value> {
        match self
            .get(
                &format!("/library/metadata/{series_id}"),
                &[("includeGuids".into(), "1".into())],
            )
            .await
        {
            Ok(data) => data
                .pointer("/MediaContainer/Metadata/0")
                .filter(|item| !item.is_null())
                .map(normalize),
            Err(error) => {
                tracing::error!(integration_id = self.options.integration_id, series_id, %error, "PlexService: Error fetching series details");
                None
            }
        }
    }

    /// `fetchEpisodes($seriesId)` without a season: every episode of the show.
    pub(super) async fn plex_leaves(&self, series_id: &str) -> laravel::Result<Vec<Value>> {
        match self
            .get(
                &format!("/library/metadata/{series_id}/allLeaves"),
                &[("includeGuids".into(), "1".into())],
            )
            .await
        {
            Ok(data) => Ok(list(data.pointer("/MediaContainer/Metadata"))
                .iter()
                .map(normalize)
                .collect()),
            Err(error) => {
                tracing::error!(integration_id = self.options.integration_id, series_id, %error, "PlexService: Error fetching episodes");
                Err(laravel::Error::msg(format!(
                    "Failed to fetch episodes from the media server: {error}"
                )))
            }
        }
    }

    /// `fetchSeasons()` / `fetchEpisodes()`: a show's or a season's children.
    pub(super) async fn plex_children(&self, id: &str, label: &str) -> laravel::Result<Vec<Value>> {
        match self
            .get(
                &format!("/library/metadata/{id}/children"),
                &[("includeGuids".into(), "1".into())],
            )
            .await
        {
            Ok(data) => Ok(list(data.pointer("/MediaContainer/Metadata"))
                .iter()
                .map(normalize)
                .collect()),
            Err(error) => {
                tracing::error!(integration_id = self.options.integration_id, id, %error, "PlexService: Error fetching {label}");
                Err(laravel::Error::msg(format!(
                    "Failed to fetch {label} from the media server: {error}"
                )))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_a_plex_item_like_php() {
        let item = json!({
            "ratingKey": "42", "title": "Film", "type": "movie", "year": 2020, "addedAt": 1_704_067_200,
            "duration": 5_400_000, "audienceRating": 7.5, "rating": 6.1, "studio": "Studio",
            "Genre": [{"tag": "Drama"}], "Role": [{"tag": "Actor A", "role": "Lead", "thumb": "https://img/a.jpg"}, {"tag": "Actor B"}],
            "Director": [{"tag": "Dir"}], "Guid": [{"id": "imdb://tt0000042"}, {"id": "tmdb://42"}],
            "Media": [{"container": "MKV", "bitrate": 8000, "Part": [{"file": "/x/film.mkv"}]}], "thumb": "/t", "art": "/a",
        });
        let normalized = normalize(&item);

        assert_eq!(normalized["Id"], "42");
        assert_eq!(normalized["Type"], "Movie");
        assert_eq!(normalized["DateCreated"], "2024-01-01T00:00:00Z");
        assert_eq!(normalized["RunTimeTicks"], 54_000_000_000i64);
        assert_eq!(normalized["CommunityRating"], 7.5);
        assert_eq!(normalized["People"][0]["PrimaryImageUrl"], "https://img/a.jpg");
        assert_eq!(normalized["People"][1]["PrimaryImageUrl"], Value::Null);
        assert_eq!(
            normalized["ProviderIds"],
            json!({"Tmdb": "42", "Tvdb": null, "Imdb": "tt0000042"})
        );
        assert_eq!(normalized["Studios"], json!([{"Name": "Studio"}]));
        assert_eq!(normalized["BackdropImageTags"], json!(["/a"]));
        assert_eq!(normalized["Path"], "/x/film.mkv");
        assert_eq!(normalized["Bitrate"], 8000);
    }
}
