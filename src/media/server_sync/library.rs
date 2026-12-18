//! What `LocalMediaService` and `WebDavMediaService` share: the library paths a sync reads,
//! the filename patterns, and the Emby-shaped movie, episode and series items they build from
//! file names (`parseMovieFile()`, `parseEpisodeFile()`, the series folder name and year).

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::support::pcre::Pattern;
use crate::support::{hash, strings};

/// One of the integration's `local_media_paths`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PathConfig {
    /// `$pathConfig['path'] ?? ''`.
    #[serde(default)]
    pub path: String,
    /// `$pathConfig['name']`, null when missing.
    #[serde(default)]
    pub name: Option<String>,
    /// `$pathConfig['type'] ?? ''`.
    #[serde(default, rename = "type")]
    pub kind: String,
}

impl PathConfig {
    /// `$pathConfig['name'] ?? basename($path)`, then `trim()`ed when truthy (the genre).
    pub fn genre(&self) -> String {
        let library = self.name.clone().unwrap_or_else(|| basename(&self.path).to_string());
        if strings::falsy(&library) {
            String::new()
        } else {
            strings::trim(&library).to_string()
        }
    }
}

/// The settings a local or WebDAV library sync reads, resolved by the editor.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LibraryOptions {
    /// `local_media_paths`, in order.
    #[serde(default)]
    pub paths: Vec<PathConfig>,
    /// `getVideoExtensions()`.
    #[serde(default)]
    pub video_extensions: Vec<String>,
    #[serde(default)]
    pub scan_recursive: bool,
    #[serde(default)]
    pub use_torrent_parser: bool,
    /// The WebDAV server (WebDAV integrations only).
    #[serde(default)]
    pub webdav: Option<WebDavConnection>,
}

impl LibraryOptions {
    /// `getLocalMediaPathsForType()`: the paths of a type, or of both types.
    pub fn paths_for(&self, kind: &str) -> Vec<&PathConfig> {
        self.paths
            .iter()
            .filter(|path| path.kind == kind || path.kind == "both")
            .collect()
    }

    /// `in_array($extension, getVideoExtensions())`.
    pub fn is_video(&self, extension: &str) -> bool {
        self.video_extensions.iter().any(|video| video == extension)
    }
}

/// `WebDavMediaService::getBaseUrl()` and `getHttpClient()`'s settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebDavConnection {
    pub base_url: String,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    pub verify_tls: bool,
    /// `config('dev.media_server_request_timeout')`.
    pub request_timeout: i64,
}

fn pattern(source: &str) -> Pattern {
    Pattern::compile(source).unwrap_or_else(|error| panic!("invalid pattern {source}: {error}"))
}

/// `$moviePatterns`.
static MOVIE_PATTERNS: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    [
        r"/^(?<title>.+?)\s*\((?<year>\d{4})\)\s*(?:\[.*?\])?\s*\.(?<ext>\w+)$/i",
        r"/^(?<title>.+?)\.(?<year>(?:19|20)\d{2})\..*\.(?<ext>\w+)$/i",
        r"/^(?<title>.+?)\.(?<year>(?:19|20)\d{2})\.(?<ext>\w+)$/i",
        r"/^(?<title>.+?)\s+(?<year>(?:19|20)\d{2})\s*\.(?<ext>\w+)$/i",
        r"/^(?<title>.+?)\.(?<ext>\w+)$/i",
    ]
    .into_iter()
    .map(pattern)
    .collect()
});

/// `$episodePatterns`.
pub static EPISODE_PATTERNS: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    [
        r"/^(?<show>.+?)\s*[Ss](?<season>\d{1,2})[Ee](?<episode>\d{1,2})(?:\s*-\s*(?<title>.+?))?\.(?<ext>\w+)$/i",
        r"/^(?<show>.+?)[.\s]+[Ss](?<season>\d{1,2})[Ee](?<episode>\d{1,2})[.\s]*(?<title>.+?)?\.(?<ext>\w+)$/i",
        r"/^(?<show>.+?)\s*(?<season>\d{1,2})x(?<episode>\d{1,2})(?:\s*-?\s*(?<title>.+?))?\.(?<ext>\w+)$/i",
        r"/^[Ss](?<season>\d{1,2})[Ee](?<episode>\d{1,2})(?:\s*-\s*(?<title>.+?))?\.(?<ext>\w+)$/i",
        r"/^(?<episode>\d{1,2})\s*[-.]?\s*(?<title>.+?)?\.(?<ext>\w+)$/i",
    ]
    .into_iter()
    .map(pattern)
    .collect()
});

/// A season folder: `Season 1`, `S01`, `s2`.
pub static SEASON_FOLDER: LazyLock<Pattern> = LazyLock::new(|| pattern(r"/[Ss](?:eason)?\s*(\d{1,2})/i"));
static SEPARATORS: LazyLock<Pattern> = LazyLock::new(|| pattern(r"/[._]+/"));
static QUALITY: LazyLock<Pattern> =
    LazyLock::new(|| pattern(r"/\b(1080p|720p|480p|2160p|4k|hdr|bluray|webrip|webdl|dvdrip|hdtv)\b/i"));
static FOLDER_YEAR: LazyLock<Pattern> = LazyLock::new(|| pattern(r"/\((\d{4})\)/"));
static FOLDER_YEAR_STRIP: LazyLock<Pattern> = LazyLock::new(|| pattern(r"/\s*\(\d{4}\)\s*/"));

/// `preg_replace('/[._]+/', ' ', $value)`.
pub fn spaced(value: &str) -> String {
    SEPARATORS.replace_all(value, " ").unwrap_or_default()
}

/// PHP `basename()` of a path.
pub fn basename(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return "";
    }
    trimmed.rsplit('/').next().unwrap_or(trimmed)
}

/// PHP `dirname()` of a path.
pub fn dirname(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        None => ".".into(),
        Some(0) => "/".into(),
        Some(slash) => trimmed[..slash].trim_end_matches('/').to_string(),
    }
}

/// `pathinfo($name, PATHINFO_EXTENSION)`.
pub fn extension(name: &str) -> &str {
    let base = basename(name);
    base.rfind('.').map_or("", |dot| &base[dot + 1..])
}

/// `pathinfo($name, PATHINFO_FILENAME)`.
pub fn filename(name: &str) -> &str {
    let base = basename(name);
    base.rfind('.').map_or(base, |dot| &base[..dot])
}

/// A file a scan found: its name, full path and size (null when the server didn't say).
#[derive(Debug, Clone)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_directory: bool,
    pub size: Option<i64>,
}

/// `$genre !== '' ? [$genre] : ['Uncategorized']`.
fn genres(genre: &str) -> Value {
    if genre.is_empty() {
        json!(["Uncategorized"])
    } else {
        json!([genre])
    }
}

/// `parseMovieFile()`: a movie from its file name.
pub fn parse_movie(name: &str, path: &str, size: Option<i64>, genre: &str) -> Value {
    let mut title: Option<String> = None;
    let mut year: Option<String> = None;
    for movie_pattern in MOVIE_PATTERNS.iter() {
        if let Some(groups) = movie_pattern.captures(name) {
            title = groups.get("title").cloned();
            year = groups.get("year").cloned();
            break;
        }
    }

    let mut title = title.filter(|title| !strings::falsy(title)).map(|title| {
        let title = spaced(&title);
        let title = QUALITY.replace_all(&title, "").unwrap_or_default();
        strings::trim(&title).to_string()
    });
    if title.as_deref().is_none_or(strings::falsy) {
        title = Some(spaced(filename(name)));
    }
    let title = title.unwrap_or_default();
    let container = extension(name).to_lowercase();

    json!({
        "Id": hash::base64_encode(path.as_bytes()),
        "Name": title,
        "OriginalTitle": title,
        "ProductionYear": year.filter(|year| !strings::falsy(year)).map(|year| year.parse::<i64>().unwrap_or(0)),
        "Path": path,
        "Container": container,
        "Type": "Movie",
        "Genres": genres(genre),
        "Overview": null,
        "CommunityRating": null,
        "RunTimeTicks": null,
        "People": [],
        "MediaSources": [{ "Container": container, "Path": path, "Size": size }],
    })
}

/// `parseEpisodeFile()`: an episode from its file name, or `None` without an episode number.
pub fn parse_episode(name: &str, path: &str, size: Option<i64>, show_name: &str) -> Option<Value> {
    let mut show = show_name.to_string();
    let mut season: i64 = 1;
    let mut episode: Option<i64> = None;
    let mut title: Option<String> = None;

    let parent = dirname(path);
    if let Some(number) = SEASON_FOLDER.first_group(basename(&parent)) {
        season = php_int(&number);
    }

    for episode_pattern in EPISODE_PATTERNS.iter() {
        if let Some(groups) = episode_pattern.captures(name) {
            if let Some(matched) = groups.get("show").filter(|show| !strings::falsy(show)) {
                show = matched.clone();
            }
            if let Some(number) = groups.get("season") {
                season = php_int(number);
            }
            if let Some(number) = groups.get("episode") {
                episode = Some(php_int(number));
            }
            if let Some(matched) = groups.get("title").filter(|title| !strings::falsy(title)) {
                title = Some(matched.clone());
            }
            break;
        }
    }

    let Some(episode) = episode else {
        tracing::debug!(file = path, filename = name, "Could not parse episode number");
        return None;
    };

    let show = strings::trim(&spaced(&show)).to_string();
    let title = match title {
        Some(title) => strings::trim(&spaced(&title)).to_string(),
        None => format!("Episode {episode}"),
    };
    let container = extension(name).to_lowercase();

    Some(json!({
        "Id": hash::base64_encode(path.as_bytes()),
        "SeriesName": show,
        "Name": title,
        "IndexNumber": episode,
        "ParentIndexNumber": season,
        "Path": path,
        "Container": container,
        "Type": "Episode",
        "Overview": null,
        "CommunityRating": null,
        "RunTimeTicks": null,
        "MediaSources": [{ "Container": container, "Path": path, "Size": size }],
    }))
}

/// The series a folder holds (`scanSeriesDirectory()`): its name without separators or a
/// `(year)`, and that year as the string it matched.
pub fn series_from_folder(folder_name: &str, path: &str, genre: &str) -> Value {
    let mut clean = strings::trim(&spaced(folder_name)).to_string();
    let year = FOLDER_YEAR.first_group(folder_name);
    if year.is_some() {
        clean = FOLDER_YEAR_STRIP.replace_all(&clean, "").unwrap_or_default();
    }
    json!({
        "Id": hash::md5(path),
        "Name": clean,
        "Path": path,
        "ProductionYear": year,
        "Type": "Series",
        "Genres": genres(genre),
        "Overview": null,
        "CommunityRating": null,
    })
}

/// A series the editor builds without a folder of its own (torrent-grouped series).
pub fn series_item(id: &str, name: &str, path: &str, year: Option<i64>, genre: &str) -> Value {
    json!({
        "Id": id,
        "Name": name,
        "Path": path,
        "ProductionYear": year,
        "Type": "Series",
        "Genres": genres(genre),
        "Overview": null,
        "CommunityRating": null,
    })
}

/// A season (`scanSeasonsInSeries()` and the torrent builders).
pub fn season_item(id: &str, number: i64, path: &str, episodes: usize) -> Value {
    json!({
        "Id": id,
        "Name": format!("Season {number}"),
        "IndexNumber": number,
        "Path": path,
        "EpisodeCount": episodes,
    })
}

/// `Collection::sortBy('IndexNumber')->values()`: stable, by season number.
pub fn sort_seasons(mut seasons: Vec<Value>) -> Vec<Value> {
    seasons.sort_by_key(|season| season.get("IndexNumber").and_then(Value::as_i64).unwrap_or(0));
    seasons
}

/// `(int) $digits`.
pub fn php_int(digits: &str) -> i64 {
    digits.parse().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_names_like_php() {
        assert_eq!(basename("/media/Shows/Show (2020)"), "Show (2020)");
        assert_eq!(dirname("/media/Shows/S01/e.mkv"), "/media/Shows/S01");
        assert_eq!(extension("Movie.2020.mkv"), "mkv");
        assert_eq!(filename("Movie.2020.mkv"), "Movie.2020");

        let movie = parse_movie(
            "Some.Movie.2019.1080p.BluRay.mkv",
            "/m/Some.Movie.2019.1080p.BluRay.mkv",
            Some(5),
            "Films",
        );
        assert_eq!(movie["Name"], "Some Movie");
        assert_eq!(movie["ProductionYear"], 2019);
        assert_eq!(movie["Genres"], json!(["Films"]));

        let episode = parse_episode(
            "Show S02E03 - The Title.mkv",
            "/t/Show/Season 2/Show S02E03 - The Title.mkv",
            None,
            "Show",
        )
        .unwrap();
        assert_eq!(episode["ParentIndexNumber"], 2);
        assert_eq!(episode["IndexNumber"], 3);
        assert_eq!(episode["Name"], "The Title");
        assert!(parse_episode("Notes.mkv", "/t/Show/Notes.mkv", None, "Show").is_none());

        let series = series_from_folder("The.Show (2020)", "/t/The.Show (2020)", "");
        assert_eq!(series["Name"], "The Show");
        assert_eq!(series["ProductionYear"], "2020");
        assert_eq!(series["Genres"], json!(["Uncategorized"]));
    }
}
