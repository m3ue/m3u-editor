//! `WebDavMediaService`'s library scan: `PROPFIND` listings of the integration's paths on a
//! WebDAV server (in the server's order), the same file name parsing as local media, and the
//! torrent-name mode, which groups episode and season-pack folders into one series per show.

use std::collections::HashMap;
use std::sync::LazyLock;

use laravel::http::Method;
use laravel::time::ToSpan;
use quick_xml::events::Event;
use quick_xml::name::ResolveResult;
use quick_xml::reader::NsReader;
use serde_json::{Value, json};

use super::Sync;
use super::library::{self, FileEntry, LibraryOptions, WebDavConnection};
use super::torrent::{self, Parsed};
use crate::support::hash;
use crate::support::pcre::Pattern;

pub(super) const PROPFIND_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?>
                        <D:propfind xmlns:D="DAV:">
                            <D:prop>
                                <D:resourcetype/>
                                <D:getcontentlength/>
                                <D:displayname/>
                            </D:prop>
                        </D:propfind>"#;

/// A season folder name without an episode marker (`/\b[Ss]\d{1,2}\b/u`).
static SEASON_MARKER: LazyLock<Pattern> = LazyLock::new(|| Pattern::compile(r"/\b[Ss]\d{1,2}\b/u").unwrap());
static NFO_TITLE: LazyLock<Pattern> = LazyLock::new(|| Pattern::compile(r"/^Title\s*:\s*(.+)$/mi").unwrap());
static APOSTROPHES: LazyLock<Pattern> = LazyLock::new(|| Pattern::compile("/['\\x{2019}\\x{2018}]/u").unwrap());
static NOT_WORD: LazyLock<Pattern> = LazyLock::new(|| Pattern::compile(r"/[^\p{L}\p{N} ]/u").unwrap());
static WHITESPACE_RUN: LazyLock<Pattern> = LazyLock::new(|| Pattern::compile(r"/\s+/").unwrap());

/// An episode folder of a torrent-grouped show.
#[derive(Debug, Clone)]
pub struct EpisodeFolder {
    pub folder: FileEntry,
    pub season: i64,
    pub episode: Option<i64>,
}

/// A season pack folder of a torrent-grouped show.
#[derive(Debug, Clone)]
pub struct PackFolder {
    pub folder: FileEntry,
    pub season: i64,
}

/// A torrent-grouped series' folders (`_torrent_episode_dirs` / `_torrent_season_pack_dirs`).
#[derive(Debug, Clone)]
pub enum TorrentSeries {
    Episodes {
        name: String,
        folders: Vec<EpisodeFolder>,
        supplement: Vec<PackFolder>,
    },
    SeasonPacks {
        name: String,
        folders: Vec<PackFolder>,
    },
}

/// An insertion-ordered PHP array of series keyed by id: assigning an existing key keeps its
/// place.
#[derive(Default)]
struct SeriesMap {
    items: Vec<(String, Value)>,
    index: HashMap<String, usize>,
}

impl SeriesMap {
    fn contains(&self, id: &str) -> bool {
        self.index.contains_key(id)
    }

    fn set(&mut self, id: String, item: Value) {
        match self.index.get(&id) {
            Some(&at) => self.items[at].1 = item,
            None => {
                self.index.insert(id.clone(), self.items.len());
                self.items.push((id, item));
            }
        }
    }

    fn len(&self) -> usize {
        self.items.len()
    }
}

/// `rawurlencode()`.
fn rawurlencode(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => encoded.push(byte as char),
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    encoded
}

/// `urldecode()`: `+` as a space and `%XX` escapes as bytes.
fn urldecode(value: &str) -> Vec<u8> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => decoded.push(b' '),
            b'%' if index + 2 < bytes.len()
                && bytes[index + 1].is_ascii_hexdigit()
                && bytes[index + 2].is_ascii_hexdigit() =>
            {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
                match hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                    Some(byte) => {
                        decoded.push(byte);
                        index += 2;
                    }
                    None => decoded.push(b'%'),
                }
            }
            other => decoded.push(other),
        }
        index += 1;
    }
    decoded
}

/// `mb_scrub()`: invalid UTF-8 sequences as `?`.
fn scrub(bytes: &[u8]) -> String {
    let mut scrubbed = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        scrubbed.push_str(chunk.valid());
        if !chunk.invalid().is_empty() {
            scrubbed.push('?');
        }
    }
    scrubbed
}

/// `normalizeSeriesTitle()`: the key shows are grouped by.
fn normalize_series_title(title: &str) -> String {
    let title = title.to_lowercase().replace('&', "and");
    let title = APOSTROPHES.replace_all(&title, "").unwrap_or(title);
    let title = NOT_WORD.replace_all(&title, " ").unwrap_or(title);
    let title = WHITESPACE_RUN.replace_all(&title, " ").unwrap_or(title);
    crate::support::strings::trim(&title).to_string()
}

/// `$parsed['title'] ?: $fallback`.
fn title_or(parsed: &Parsed, fallback: &str) -> String {
    if crate::support::strings::falsy(&parsed.title) {
        fallback.to_string()
    } else {
        parsed.title.clone()
    }
}

/// An episode built from a torrent-parsed file name.
fn torrent_episode(file: &FileEntry, series_name: &str, name: String, parsed: &Parsed, season: i64) -> Value {
    let container = library::extension(&file.name).to_lowercase();
    json!({
        "Id": hash::base64_encode(file.path.as_bytes()),
        "SeriesName": series_name,
        "Name": name,
        "IndexNumber": parsed.episode,
        "ParentIndexNumber": parsed.season.unwrap_or(season),
        "Path": file.path,
        "Container": container,
        "Type": "Episode",
        "Overview": null,
        "CommunityRating": null,
        "RunTimeTicks": null,
        "MediaSources": [{ "Container": container, "Path": file.path, "Size": file.size }],
    })
}

impl Sync<'_> {
    pub(super) fn webdav(&self) -> (&LibraryOptions, &WebDavConnection) {
        let options = self
            .options
            .library
            .as_ref()
            .expect("a WebDAV sync has its library options");
        let connection = options.webdav.as_ref().expect("a WebDAV sync has its server");
        (options, connection)
    }

    /// The server's URL without the integration's base path, and that path (empty without one).
    fn webdav_origin(&self) -> (&str, &str) {
        let url = self.webdav().1.base_url.trim_end_matches('/');
        let host = url.find("://").map_or(0, |scheme| scheme + 3);
        match url[host..].find('/') {
            Some(slash) => url.split_at(host + slash),
            None => (url, ""),
        }
    }

    /// A library folder's path on the server: under the integration's base path, as the paths
    /// the server lists are.
    pub(super) fn webdav_folder(&self, configured: &str) -> String {
        let (_, base_path) = self.webdav_origin();
        // The base path may be entered encoded; a `+` in it is itself
        let base_path = scrub(&urldecode(&base_path.replace('+', "%2B")));
        format!("{base_path}/{}", configured.trim_matches('/'))
    }

    /// `pathToUrl()`: the server URL of a path on it, each segment encoded.
    fn webdav_url(&self, path: &str) -> String {
        let encoded: Vec<String> = path.trim_start_matches('/').split('/').map(rawurlencode).collect();
        format!("{}/{}", self.webdav_origin().0, encoded.join("/"))
    }

    pub(super) fn webdav_request(&self, method: Method, url: String) -> laravel::http::client::PendingRequest {
        let (_, connection) = self.webdav();
        let verify = connection.verify_tls;
        let mut request = self
            .guarded(laravel::http::client::request(method, url))
            .timeout(connection.request_timeout.seconds())
            .configure_transport(move |transport| transport.tls_danger_accept_invalid_certs(!verify));
        if let (Some(username), Some(password)) = (&connection.username, &connection.password)
            && !crate::support::strings::falsy(username)
            && !crate::support::strings::falsy(password)
        {
            request = request.basic_auth(username, password);
        }
        request
    }

    /// `listWebDavDirectory()`: a folder's entries, or none (with the folder noted as unlisted,
    /// so the cleanup keeps what it held) when the server fails.
    pub(super) async fn webdav_list(&self, path: &str) -> Vec<FileEntry> {
        let entries = self.webdav_entries(path).await;
        // A library folder that is missing or empty may be a drive the server hasn't mounted
        let is_library = || {
            let library = &self.webdav().0.paths;
            library.iter().any(|config| self.webdav_folder(&config.path) == path)
        };
        if entries.is_empty() && is_library() {
            self.unlisted.note_if_held(path, "it's missing or empty");
        }
        entries
    }

    async fn webdav_entries(&self, path: &str) -> Vec<FileEntry> {
        let mut url = self.webdav_url(path);
        if !url.ends_with('/') {
            url.push('/');
        }
        let propfind = Method::from_bytes(b"PROPFIND").expect("PROPFIND is a valid method");
        let request = self
            .webdav_request(propfind, url)
            .header("Depth", "1")
            .body(PROPFIND_BODY, "application/xml");
        let status = match request.send().await {
            Ok(response) if response.status().as_u16() == 207 || response.successful() => {
                return parse_propfind(response.bytes(), path).unwrap_or_else(|| {
                    self.unlisted.note(path, "the server's answer isn't a WebDAV listing");
                    Vec::new()
                });
            }
            Ok(response) => response.status().as_u16(),
            Err(laravel::http::client::Error::Status(response)) => response.status().as_u16(),
            Err(error) => {
                tracing::error!(path, %error, "WebDavMediaService: Error listing directory");
                self.unlisted.note(path, error.to_string());
                return Vec::new();
            }
        };
        tracing::warn!(path, status, "WebDavMediaService: Failed to list directory");
        // A folder that's gone holds nothing any more
        if status != 404 {
            self.unlisted.note(path, format!("HTTP {status}"));
        }
        Vec::new()
    }

    /// `scanWebDavDirectoryForVideoFiles()`: depth first, in the server's order.
    async fn webdav_video_files(&self, path: &str, recursive: bool) -> Vec<FileEntry> {
        let mut files = Vec::new();
        let mut stack = vec![self.webdav_list(path).await.into_iter()];
        while let Some(items) = stack.last_mut() {
            let Some(item) = items.next() else {
                stack.pop();
                continue;
            };
            if item.is_directory {
                if recursive {
                    let listed = self.webdav_list(&item.path).await;
                    stack.push(listed.into_iter());
                }
            } else if self.webdav().0.is_video(&library::extension(&item.name).to_lowercase()) {
                files.push(item);
            }
        }
        files
    }

    /// `fetchNfoDisplayTitle()`: the `Title:` line of an NFO file, best effort.
    async fn webdav_nfo_title(&self, path: &str) -> Option<String> {
        let response = self
            .webdav_request(Method::GET, self.webdav_url(path))
            .send()
            .await
            .ok()?;
        if !response.successful() {
            return None;
        }
        let content = scrub(response.bytes());
        let title = NFO_TITLE.first_group(&content)?;
        let title = crate::support::strings::trim(&title);
        (!title.is_empty()).then(|| title.to_string())
    }

    /// `looksLikeMovieDirectory()`: a folder of video files, none of them an episode.
    async fn webdav_looks_like_movie_folder(&self, path: &str) -> bool {
        let (options, _) = self.webdav();
        let items = self.webdav_list(path).await;
        if items.iter().any(|item| item.is_directory) {
            return false;
        }
        let videos: Vec<&FileEntry> = items
            .iter()
            .filter(|item| options.is_video(&library::extension(&item.name).to_lowercase()))
            .collect();
        !videos.is_empty()
            && !videos
                .iter()
                .any(|video| torrent::parse(&video.name, self.current_year()).is_episode)
    }

    /// `WebDavMediaService::fetchMovies()`, reporting the scan's progress as it goes.
    pub(super) async fn webdav_movies(&mut self) -> laravel::Result<Vec<Value>> {
        let options = self.webdav().0.clone();
        let use_parser = options.use_torrent_parser;
        let year = self.current_year();
        let mut movies = Vec::new();
        let mut scan_count = 0usize;

        for config in options.paths_for("movies") {
            if config.path.is_empty() {
                continue;
            }
            let path = &self.webdav_folder(&config.path);
            let genre = config.genre();
            let both = config.kind == "both";
            let scan_path = path.trim_end_matches('/');

            for file in self.webdav_video_files(path, options.scan_recursive).await {
                let folder = library::dirname(&file.path);
                let folder = folder.trim_end_matches('/');
                if folder != scan_path {
                    let parent = library::basename(folder);
                    let in_series_folder = if use_parser {
                        let parsed = torrent::parse(parent, year);
                        parsed.is_episode || parsed.is_pack
                    } else {
                        SEASON_MARKER.is_match(parent)
                    };
                    if in_series_folder {
                        continue;
                    }
                }

                let parsed = use_parser.then(|| torrent::parse(&file.name, year));
                let is_episode = match &parsed {
                    Some(parsed) => parsed.is_episode,
                    None => {
                        both && library::EPISODE_PATTERNS
                            .iter()
                            .any(|pattern| pattern.is_match(&file.name))
                    }
                };
                if is_episode {
                    continue;
                }

                let movie = match &parsed {
                    Some(parsed) => {
                        let title = title_or(parsed, library::filename(&file.name));
                        let container = library::extension(&file.name).to_lowercase();
                        let genres = if genre.is_empty() {
                            json!(["Uncategorized"])
                        } else {
                            json!([genre])
                        };
                        json!({
                            "Id": hash::base64_encode(file.path.as_bytes()),
                            "Name": title,
                            "OriginalTitle": title,
                            "ProductionYear": parsed.year,
                            "Path": file.path,
                            "Container": container,
                            "Type": "Movie",
                            "Genres": genres,
                            "Overview": null,
                            "CommunityRating": null,
                            "RunTimeTicks": null,
                            "People": [],
                            "MediaSources": [{ "Container": container, "Path": file.path, "Size": file.size }],
                        })
                    }
                    None => library::parse_movie(&file.name, &file.path, file.size, &genre),
                };
                movies.push(movie);

                // The job's scan callback: every 10 movies, 5% to 40%
                if movies.len() - scan_count >= 10 {
                    scan_count = movies.len();
                    self.set_progress("movie_progress", (5 + scan_count / 2).min(40) as i32)
                        .await?;
                }
            }
        }
        Ok(movies)
    }

    /// `WebDavMediaService::fetchSeries()`.
    pub(super) async fn webdav_series(&mut self) -> laravel::Result<Vec<Value>> {
        let options = self.webdav().0.clone();
        let mut map = SeriesMap::default();
        let mut scan_count = 0usize;

        for config in options.paths_for("tvshows") {
            if config.path.is_empty() {
                continue;
            }
            let path = &self.webdav_folder(&config.path);
            let genre = config.genre();
            if options.use_torrent_parser {
                self.webdav_torrent_series(path, &mut map, &genre, &mut scan_count)
                    .await?;
            } else {
                for folder in self.webdav_list(path).await {
                    if !folder.is_directory {
                        continue;
                    }
                    let id = hash::md5(&folder.path);
                    if !map.contains(&id) {
                        map.set(id, library::series_from_folder(&folder.name, &folder.path, &genre));
                    }
                }
            }
        }
        Ok(map.items.into_iter().map(|(_, item)| item).collect())
    }

    /// `parseTorrentSeriesDirectory()`.
    async fn webdav_torrent_series(
        &mut self,
        base_path: &str,
        map: &mut SeriesMap,
        genre: &str,
        scan_count: &mut usize,
    ) -> laravel::Result<()> {
        let year = self.current_year();
        // Keyed by the normalised show title, in insertion order
        let mut episode_keys: Vec<String> = Vec::new();
        let mut episode_groups: HashMap<String, (String, Vec<EpisodeFolder>, Vec<PackFolder>)> = HashMap::new();
        let mut pack_keys: Vec<String> = Vec::new();
        let mut pack_groups: HashMap<String, (String, Option<i64>, Vec<PackFolder>)> = HashMap::new();

        for folder in self.webdav_list(base_path).await {
            if !folder.is_directory {
                continue;
            }
            let parsed = torrent::parse(&folder.name, year);
            // A title with several literal '?' was stored in an incompatible encoding
            let resolved = title_or(&parsed, &folder.name);
            if resolved.matches('?').count() >= 2 {
                tracing::debug!(
                    dir = folder.name,
                    title = resolved,
                    "WebDavMediaService: Skipping directory with garbled title"
                );
                continue;
            }

            if parsed.is_episode {
                let key = normalize_series_title(&resolved);
                if !episode_groups.contains_key(&key) {
                    episode_keys.push(key.clone());
                    episode_groups.insert(key.clone(), (resolved.clone(), Vec::new(), Vec::new()));
                }
                episode_groups.get_mut(&key).unwrap().1.push(EpisodeFolder {
                    folder,
                    season: parsed.season.unwrap_or(1),
                    episode: parsed.episode,
                });
            } else if parsed.is_pack
                && !parsed.is_multi_season_pack
                && let Some(season) = parsed.season
            {
                let key = normalize_series_title(&resolved);
                match pack_groups.get_mut(&key) {
                    None => {
                        pack_keys.push(key.clone());
                        pack_groups.insert(key.clone(), (resolved.clone(), parsed.year, Vec::new()));
                    }
                    Some(group) if group.1.is_none() && parsed.year.is_some() => {
                        group.1 = parsed.year;
                        group.0 = resolved.clone();
                    }
                    Some(_) => {}
                }
                let group = pack_groups.get_mut(&key).unwrap();
                if !group.2.iter().any(|pack| pack.season == season) {
                    group.2.push(PackFolder { folder, season });
                }
            } else {
                // A regular series folder or a multi-season pack, keyed by its path
                if !parsed.is_pack && parsed.season.is_none() && self.webdav_looks_like_movie_folder(&folder.path).await
                {
                    continue;
                }
                let id = hash::md5(&folder.path);
                if !map.contains(&id) {
                    map.set(
                        id.clone(),
                        library::series_item(&id, &resolved, &folder.path, parsed.year, genre),
                    );
                }
            }
        }

        // A season pack whose title starts an episode group's title supplements that group
        let mut merged_packs = Vec::new();
        for pack_key in &pack_keys {
            if let Some(episode_key) = episode_keys
                .iter()
                .find(|episode_key| *episode_key != pack_key && episode_key.starts_with(&format!("{pack_key} ")))
            {
                let folders = pack_groups[pack_key].2.clone();
                episode_groups.get_mut(episode_key).unwrap().2.extend(folders);
                merged_packs.push(pack_key.clone());
            }
        }

        for key in &episode_keys {
            let (name, folders, supplement) = episode_groups.remove(key).unwrap();
            let id = hash::md5(&format!("torrent-show:{key}"));
            map.set(id.clone(), library::series_item(&id, &name, base_path, None, genre));
            self.torrent_series.insert(
                id,
                TorrentSeries::Episodes {
                    name,
                    folders,
                    supplement,
                },
            );
            self.series_scan_progress(map.len(), scan_count).await?;
        }
        for key in pack_keys.iter().filter(|key| !merged_packs.contains(key)) {
            let (name, year, folders) = pack_groups.remove(key).unwrap();
            let id = hash::md5(&format!("torrent-season-pack:{key}"));
            map.set(id.clone(), library::series_item(&id, &name, base_path, year, genre));
            self.torrent_series
                .insert(id, TorrentSeries::SeasonPacks { name, folders });
            self.series_scan_progress(map.len(), scan_count).await?;
        }
        Ok(())
    }

    /// The job's series scan callback: every 5 series, 5% to 40%.
    async fn series_scan_progress(&mut self, found: usize, scan_count: &mut usize) -> laravel::Result<()> {
        if found - *scan_count >= 5 {
            *scan_count = found;
            self.set_progress("series_progress", (5 + found / 2).min(40) as i32)
                .await?;
        }
        Ok(())
    }

    /// `WebDavMediaService::fetchSeasons()`.
    pub(super) async fn webdav_seasons(&self, series_id: &str) -> Vec<Value> {
        match self.torrent_series.get(series_id) {
            Some(TorrentSeries::Episodes {
                folders, supplement, ..
            }) => {
                let mut seasons = seasons_from_episode_folders(folders);
                let known: Vec<i64> = seasons
                    .iter()
                    .filter_map(|season| season["IndexNumber"].as_i64())
                    .collect();
                for pack in seasons_from_pack_folders(supplement) {
                    if !pack["IndexNumber"]
                        .as_i64()
                        .is_some_and(|number| known.contains(&number))
                    {
                        seasons.push(pack);
                    }
                }
                library::sort_seasons(seasons)
            }
            Some(TorrentSeries::SeasonPacks { folders, .. }) => seasons_from_pack_folders(folders),
            None => {
                let (options, _) = self.webdav();
                for config in options.paths_for("tvshows") {
                    for folder in self.webdav_list(&self.webdav_folder(&config.path)).await {
                        if folder.is_directory && hash::md5(&folder.path) == series_id {
                            return self.webdav_seasons_in(&folder.path).await;
                        }
                    }
                }
                Vec::new()
            }
        }
    }

    /// `scanWebDavSeasonsInSeries()`.
    async fn webdav_seasons_in(&self, series_path: &str) -> Vec<Value> {
        let mut seasons = Vec::new();
        for folder in self.webdav_list(series_path).await {
            if !folder.is_directory {
                continue;
            }
            if let Some(number) = library::SEASON_FOLDER.first_group(&folder.name) {
                let episodes = self.webdav_video_files(&folder.path, false).await.len();
                seasons.push(library::season_item(
                    &hash::md5(&folder.path),
                    library::php_int(&number),
                    &folder.path,
                    episodes,
                ));
            }
        }
        let direct = self.webdav_video_files(series_path, false).await;
        if !direct.is_empty() && seasons.is_empty() {
            seasons.push(library::season_item(
                &hash::md5(&format!("{series_path}/season1")),
                1,
                series_path,
                direct.len(),
            ));
        }
        library::sort_seasons(seasons)
    }

    /// `WebDavMediaService::fetchEpisodes()`.
    pub(super) async fn webdav_episodes(&self, series_id: &str, season_id: &str) -> Vec<Value> {
        match self.torrent_series.get(series_id).cloned() {
            Some(TorrentSeries::Episodes {
                name,
                folders,
                supplement,
            }) => {
                self.episodes_from_episode_folders(&name, &folders, &supplement, season_id)
                    .await
            }
            Some(TorrentSeries::SeasonPacks { name, folders }) => {
                self.episodes_from_pack_folders(&name, &folders, season_id).await
            }
            None => {
                let (options, _) = self.webdav();
                let use_parser = options.use_torrent_parser;
                let mut episodes = Vec::new();
                for config in options.paths_for("tvshows") {
                    for folder in self.webdav_list(&self.webdav_folder(&config.path)).await {
                        if !folder.is_directory || hash::md5(&folder.path) != series_id {
                            continue;
                        }
                        let series_name = library::basename(&folder.path).to_string();
                        let season_path = self
                            .webdav_seasons_in(&folder.path)
                            .await
                            .into_iter()
                            .find(|season| season["Id"] == season_id)
                            .and_then(|season| season["Path"].as_str().map(str::to_string));
                        let files = match season_path {
                            Some(season_path) => self.webdav_video_files(&season_path, false).await,
                            None => self.webdav_video_files(&folder.path, true).await,
                        };
                        for file in files {
                            // Junk in a series torrent (promos, samples) isn't an episode
                            if use_parser && !torrent::parse(&file.name, self.current_year()).is_episode {
                                continue;
                            }
                            if let Some(episode) =
                                library::parse_episode(&file.name, &file.path, file.size, &series_name)
                            {
                                episodes.push(episode);
                            }
                        }
                    }
                }
                episodes
            }
        }
    }

    /// `buildEpisodesFromSeasonPackDirs()`.
    async fn episodes_from_pack_folders(
        &self,
        series_name: &str,
        folders: &[PackFolder],
        season_id: &str,
    ) -> Vec<Value> {
        let mut episodes = Vec::new();
        for pack in folders {
            if hash::md5(&format!("torrent-season:{}", pack.season)) != season_id {
                continue;
            }
            for file in self.webdav_video_files(&pack.folder.path, true).await {
                let parsed = torrent::parse(&file.name, self.current_year());
                if !parsed.is_episode {
                    continue;
                }
                let name = format!("Episode {}", parsed.episode.unwrap_or_default());
                episodes.push(torrent_episode(&file, series_name, name, &parsed, pack.season));
            }
        }
        episodes
    }

    /// `buildEpisodesFromTorrentDirs()`: each episode folder's videos (named by its NFO's title),
    /// then the supplementing season packs' episodes no folder covered.
    async fn episodes_from_episode_folders(
        &self,
        series_name: &str,
        folders: &[EpisodeFolder],
        supplement: &[PackFolder],
        season_id: &str,
    ) -> Vec<Value> {
        let (options, _) = self.webdav();
        let mut episodes: Vec<Value> = Vec::new();
        for entry in folders {
            if hash::md5(&format!("torrent-season:{}", entry.season)) != season_id {
                continue;
            }
            let mut files = Vec::new();
            let mut nfo_title: Option<String> = None;
            for item in self.webdav_list(&entry.folder.path).await {
                if item.is_directory {
                    continue;
                }
                let extension = library::extension(&item.name).to_lowercase();
                if options.is_video(&extension) {
                    files.push(item);
                } else if extension == "nfo" && nfo_title.is_none() {
                    nfo_title = self.webdav_nfo_title(&item.path).await;
                }
            }

            for file in files {
                let parsed = torrent::parse(&file.name, self.current_year());
                if parsed.is_episode {
                    let name = nfo_title
                        .clone()
                        .unwrap_or_else(|| format!("Episode {}", parsed.episode.unwrap_or_default()));
                    episodes.push(torrent_episode(&file, series_name, name, &parsed, entry.season));
                } else if let Some(mut episode) = library::parse_episode(&file.name, &file.path, file.size, series_name)
                {
                    if episode["ParentIndexNumber"].as_i64().unwrap_or(0) == 0 {
                        episode["ParentIndexNumber"] = json!(entry.season);
                    }
                    if episode["IndexNumber"].as_i64().unwrap_or(0) == 0 {
                        episode["IndexNumber"] = json!(entry.episode);
                    }
                    episodes.push(episode);
                }
            }
        }

        if !supplement.is_empty() {
            let key = |episode: &Value| {
                format!(
                    "{}:{}",
                    crate::support::json::to_string(&episode["ParentIndexNumber"]),
                    crate::support::json::to_string(&episode["IndexNumber"])
                )
            };
            let mut covered: Vec<String> = episodes.iter().map(key).collect();
            for episode in self
                .episodes_from_pack_folders(series_name, supplement, season_id)
                .await
            {
                let cover = key(&episode);
                if !covered.contains(&cover) {
                    covered.push(cover);
                    episodes.push(episode);
                }
            }
        }
        episodes
    }
}

/// `buildSeasonsFromSeasonPackDirs()`.
fn seasons_from_pack_folders(folders: &[PackFolder]) -> Vec<Value> {
    library::sort_seasons(
        folders
            .iter()
            .map(|pack| {
                library::season_item(
                    &hash::md5(&format!("torrent-season:{}", pack.season)),
                    pack.season,
                    &pack.folder.path,
                    0,
                )
            })
            .collect(),
    )
}

/// `buildSeasonsFromEpisodeDirs()`: one season per number, counting its folders.
fn seasons_from_episode_folders(folders: &[EpisodeFolder]) -> Vec<Value> {
    let mut seasons: Vec<Value> = Vec::new();
    for entry in folders {
        match seasons.iter_mut().find(|season| season["IndexNumber"] == entry.season) {
            Some(season) => {
                let count = season["EpisodeCount"].as_i64().unwrap_or(0);
                season["EpisodeCount"] = json!(count + 1);
            }
            None => seasons.push(library::season_item(
                &hash::md5(&format!("torrent-season:{}", entry.season)),
                entry.season,
                "",
                1,
            )),
        }
    }
    library::sort_seasons(seasons)
}

/// `parseWebDavResponse()`: the `DAV:` responses of a `PROPFIND` body, without the listed
/// folder itself. `None` for a body that isn't one: a listing always holds its own folder.
fn parse_propfind(xml: &[u8], base_path: &str) -> Option<Vec<FileEntry>> {
    struct Response {
        href: Option<String>,
        is_directory: bool,
        size: Option<i64>,
    }

    let mut reader = NsReader::from_reader(xml);
    let mut buffer = Vec::new();
    let mut responses: Vec<Response> = Vec::new();
    // The open DAV: elements, by local name (`None` for other namespaces)
    let mut path: Vec<Option<String>> = Vec::new();
    let mut text: Option<String> = None;

    loop {
        let event = match reader.read_resolved_event_into(&mut buffer) {
            Ok(event) => event,
            Err(error) => {
                tracing::error!(%error, "WebDavMediaService: Invalid XML response from WebDAV server.");
                return None;
            }
        };
        match event {
            (resolved, Event::Start(start)) => {
                let local = matches!(resolved, ResolveResult::Bound(ref ns) if ns.as_ref() == "DAV:")
                    .then(|| start.local_name().as_ref().to_string());
                if local.as_deref() == Some("response") {
                    responses.push(Response {
                        href: None,
                        is_directory: false,
                        size: None,
                    });
                }
                if matches!(local.as_deref(), Some("href") | Some("getcontentlength")) {
                    text = Some(String::new());
                }
                path.push(local);
            }
            (resolved, Event::Empty(empty)) => {
                let local = matches!(resolved, ResolveResult::Bound(ref ns) if ns.as_ref() == "DAV:")
                    .then(|| empty.local_name().as_ref().to_string());
                let parent = path.last().cloned().flatten();
                if let Some(response) = responses.last_mut() {
                    if local.as_deref() == Some("collection") && parent.as_deref() == Some("resourcetype") {
                        response.is_directory = true;
                    }
                    if local.as_deref() == Some("getcontentlength") && response.size.is_none() {
                        response.size = Some(0);
                    }
                    // A direct child of the response: <href/> is an empty href
                    if local.as_deref() == Some("href")
                        && parent.as_deref() == Some("response")
                        && response.href.is_none()
                    {
                        response.href = Some(String::new());
                    }
                }
            }
            (_, Event::Text(content)) => {
                if let Some(text) = text.as_mut() {
                    text.push_str(&content.xml10_content());
                }
            }
            (_, Event::GeneralRef(reference)) => {
                if let Some(text) = text.as_mut() {
                    let name = reference.as_ref().to_string();
                    text.push_str(&resolve_reference(&name));
                }
            }
            (_, Event::CData(content)) => {
                if let Some(text) = text.as_mut() {
                    text.push_str(content.as_ref());
                }
            }
            (_, Event::End(_)) => {
                let closed = path.pop().flatten();
                let parent = path.last().cloned().flatten();
                if let Some(response) = responses.last_mut() {
                    match closed.as_deref() {
                        Some("collection") if parent.as_deref() == Some("resourcetype") => {
                            response.is_directory = true;
                        }
                        Some("href") => {
                            let value = text.take().unwrap_or_default();
                            if parent.as_deref() == Some("response") && response.href.is_none() {
                                response.href = Some(value);
                            }
                        }
                        Some("getcontentlength") => {
                            let value = text.take().unwrap_or_default();
                            if response.size.is_none() {
                                response.size = Some(php_int_prefix(&value));
                            }
                        }
                        _ => {}
                    }
                }
            }
            (_, Event::Eof) => break,
            _ => {}
        }
        buffer.clear();
    }

    if responses.is_empty() {
        return None;
    }

    let base = format!("/{}", base_path.trim_start_matches('/'));
    let base = base.trim_end_matches('/');
    let mut items = Vec::new();
    for response in responses {
        let Some(href) = response.href else {
            continue;
        };
        // parse_url() replaces control bytes (below 0x20 and 0x7F, as musl's iscntrl() counts
        // them in the editor's image) with '_'; without a path the decoded href itself is used
        let raw = urldecode(&href);
        let decoded = scrub(&raw);
        let controlled: Vec<u8> = raw
            .iter()
            .map(|byte| if *byte < 0x20 || *byte == 0x7F { b'_' } else { *byte })
            .collect();
        let controlled = scrub(&controlled);
        let href_path = crate::support::php_url::path(&controlled).unwrap_or(&decoded);
        if href_path.is_empty() {
            continue;
        }
        let full = if href_path.starts_with('/') {
            href_path.to_string()
        } else {
            format!("{base}/{}", href_path.trim_start_matches('/'))
        };
        let full = full.trim_end_matches('/');
        if full == base {
            continue;
        }
        items.push(FileEntry {
            name: library::basename(full).to_string(),
            path: full.to_string(),
            is_directory: response.is_directory,
            size: response.size,
        });
    }
    Some(items)
}

/// An XML entity reference's text.
fn resolve_reference(name: &str) -> String {
    match name {
        "amp" => "&".into(),
        "lt" => "<".into(),
        "gt" => ">".into(),
        "quot" => "\"".into(),
        "apos" => "'".into(),
        _ => {
            let code = name
                .strip_prefix("#x")
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| name.strip_prefix('#').and_then(|decimal| decimal.parse().ok()));
            code.and_then(char::from_u32).map(String::from).unwrap_or_default()
        }
    }
}

/// `(int) $string`: the leading integer (after whitespace), else 0.
fn php_int_prefix(value: &str) -> i64 {
    let trimmed = value.trim_start_matches([' ', '\t', '\n', '\r', '\x0B', '\x0C']);
    let mut end = 0;
    for (index, character) in trimmed.char_indices() {
        if character.is_ascii_digit() || (index == 0 && (character == '-' || character == '+')) {
            end = index + 1;
        } else {
            break;
        }
    }
    trimmed[..end].parse().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_a_propfind_response_like_php() {
        let xml = br#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:">
  <d:response><d:href>/Movies/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response>
  <d:response><d:href>/Movies/A%20Film%20(2020).mkv</d:href><d:propstat><d:prop><d:resourcetype/><d:getcontentlength>1234</d:getcontentlength></d:prop></d:propstat></d:response>
  <d:response><d:href>http://host/Movies/Sub+Dir/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response>
</d:multistatus>"#;
        let items = parse_propfind(xml, "Movies").expect("a listing");

        assert_eq!(items.len(), 2);
        assert_eq!(items[0].name, "A Film (2020).mkv");
        assert_eq!(items[0].path, "/Movies/A Film (2020).mkv");
        assert_eq!(items[0].size, Some(1234));
        assert!(!items[0].is_directory);
        assert_eq!(items[1].path, "/Movies/Sub Dir");
        assert!(items[1].is_directory);
        assert_eq!(items[1].size, None);
        assert!(parse_propfind(b"<html>Down</html>", "Movies").is_none());
    }

    #[test]
    fn groups_show_titles_like_php() {
        assert_eq!(normalize_series_title("Mandy's Show & Co."), "mandys show and co");
        assert_eq!(rawurlencode("A Film (2020).mkv"), "A%20Film%20%282020%29.mkv");
    }
}
