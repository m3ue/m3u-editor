//! `LocalMediaService`'s library scan: the video files under the integration's mounted paths,
//! read with Laravel's `File` helpers (Symfony Finder): dot files, dot folders and VCS folders
//! left out, symlinked folders listed but not descended, and every listing sorted by
//! `strcmp()` of the real path. A folder that can't be read is noted as `Unlisted`, as is a
//! library folder that is missing or empty: what an unmounted drive leaves.

use std::fs;
use std::path::Path;

use serde_json::Value;

use super::Unlisted;
use super::library::{self, LibraryOptions};
use crate::support::hash;

/// Finder's `IGNORE_VCS_FILES` folders.
const VCS_FOLDERS: [&str; 9] = [
    ".svn",
    "_svn",
    "CVS",
    "_darcs",
    ".arch-params",
    ".monotone",
    ".bzr",
    ".git",
    ".hg",
];

/// `Finder::normalizeDir()`: the path without its trailing slashes.
fn normalize(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() && path.starts_with('/') {
        "/".into()
    } else {
        trimmed.to_string()
    }
}

fn join(directory: &str, name: &str) -> String {
    if directory.ends_with('/') {
        format!("{directory}{name}")
    } else {
        format!("{directory}/{name}")
    }
}

/// `File::exists()`.
fn exists(path: &str) -> bool {
    !path.is_empty() && Path::new(path).exists()
}

fn is_directory(path: &str) -> bool {
    !path.is_empty() && Path::new(path).is_dir()
}

/// One listed entry: its path, whether it's a folder (following symlinks) and whether Finder
/// descends into it (a real folder, not a symlink).
struct Listed {
    path: String,
    is_directory: bool,
    descend: bool,
}

/// Whether a library folder can be scanned, noting one that is missing or has nothing in it.
fn scannable(path: &str, unlisted: &Unlisted) -> bool {
    if path.is_empty() {
        return false;
    }
    if !is_directory(path) {
        unlisted.note_if_held(path, "it's missing");
        return false;
    }
    if fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_none()) {
        unlisted.note_if_held(path, "it's empty");
    }
    true
}

/// A folder's entries as Finder sees them (unsorted).
fn list(directory: &str, unlisted: &Unlisted) -> Vec<Listed> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => {
            unlisted.note_if_held(directory, error.to_string());
            return Vec::new();
        }
    };
    let mut listed = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                unlisted.note_if_held(directory, error.to_string());
                break;
            }
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        // IGNORE_DOT_FILES: `#(^|/)\..+(/|$)#` on the relative path
        if name.starts_with('.') && name.len() > 1 {
            continue;
        }
        let path = join(directory, &name);
        let is_symlink = entry.file_type().is_ok_and(|kind| kind.is_symlink());
        let is_directory = Path::new(&path).is_dir();
        if is_directory && VCS_FOLDERS.contains(&name.as_str()) {
            continue;
        }
        listed.push(Listed {
            path,
            is_directory,
            descend: is_directory && !is_symlink,
        });
    }
    listed
}

/// `sortByName()`: `strcmp()` of the real path (else the path).
fn sort_by_name(paths: &mut [String]) {
    paths.sort_by_cached_key(|path| {
        fs::canonicalize(path)
            .map(|real| real.to_string_lossy().into_owned())
            .unwrap_or_else(|_| path.clone())
            .into_bytes()
    });
}

/// `File::directories()`: the folders directly in `directory`, sorted.
fn directories(directory: &str, unlisted: &Unlisted) -> Vec<String> {
    let mut found: Vec<String> = list(&normalize(directory), unlisted)
        .into_iter()
        .filter(|entry| entry.is_directory)
        .map(|entry| entry.path)
        .collect();
    sort_by_name(&mut found);
    found
}

/// `File::files()` (`recursive` false) or `File::allFiles()`: the files, sorted.
fn files(directory: &str, recursive: bool, unlisted: &Unlisted) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![normalize(directory)];
    while let Some(folder) = pending.pop() {
        for entry in list(&folder, unlisted) {
            if entry.is_directory {
                if recursive && entry.descend {
                    pending.push(entry.path);
                }
            } else if Path::new(&entry.path).is_file() {
                found.push(entry.path);
            }
        }
    }
    sort_by_name(&mut found);
    found
}

fn file_size(path: &str) -> Option<i64> {
    fs::metadata(path).ok().map(|metadata| metadata.len() as i64)
}

/// `scanDirectoryForVideoFiles()`.
pub(super) fn video_files(options: &LibraryOptions, path: &str, recursive: bool, unlisted: &Unlisted) -> Vec<String> {
    if !exists(path) || !is_directory(path) {
        return Vec::new();
    }
    files(path, recursive, unlisted)
        .into_iter()
        .filter(|file| options.is_video(&library::extension(file).to_lowercase()))
        .collect()
}

/// `getSeriesPathWarnings()`: each TV path whose video files sit directly in it, without the
/// series and season folders (`detectFlatStructure()`).
pub fn series_path_warnings(options: &LibraryOptions) -> Vec<String> {
    let mut warnings = Vec::new();
    let unlisted = &Unlisted::default();
    for config in options.paths_for("tvshows") {
        let path = config.path.as_str();
        if path.is_empty()
            || path == "0"
            || !exists(path)
            || !is_directory(path)
            || !directories(path, unlisted).is_empty()
        {
            continue;
        }
        let videos = video_files(options, path, false, unlisted);
        if videos.is_empty() {
            continue;
        }
        let samples: Vec<&str> = videos.iter().take(3).map(|file| library::basename(file)).collect();
        warnings.push(format!(
            "Path '{path}' contains {} video file(s) directly (e.g., {}) but no series folders. Please organize files into: Series Name/Season X/episode.mkv",
            videos.len(),
            samples.join(", ")
        ));
    }
    warnings
}

/// `fetchMovies()`.
pub(super) fn movies(options: &LibraryOptions, unlisted: &Unlisted) -> Vec<Value> {
    let mut movies = Vec::new();
    for config in options.paths_for("movies") {
        let path = &config.path;
        if !scannable(path, unlisted) {
            continue;
        }
        let genre = config.genre();
        for file in video_files(options, path, options.scan_recursive, unlisted) {
            movies.push(library::parse_movie(
                library::basename(&file),
                &file,
                file_size(&file),
                &genre,
            ));
        }
    }
    movies
}

/// `fetchSeries()`: every folder of the TV show paths, first path first.
pub(super) fn series(options: &LibraryOptions, unlisted: &Unlisted) -> Vec<Value> {
    let mut series: Vec<Value> = Vec::new();
    for config in options.paths_for("tvshows") {
        let path = &config.path;
        if !scannable(path, unlisted) {
            continue;
        }
        let genre = config.genre();
        for folder in directories(path, unlisted) {
            let id = hash::md5(&folder);
            if series.iter().any(|known| known["Id"] == id.as_str()) {
                continue;
            }
            series.push(library::series_from_folder(library::basename(&folder), &folder, &genre));
        }
        if series.is_empty() {
            let flat = video_files(options, path, false, unlisted);
            if !flat.is_empty() {
                tracing::warn!(
                    path,
                    file_count = flat.len(),
                    "LocalMediaService: Series path contains flat video files without series folders"
                );
            }
        }
    }
    series
}

/// The series folder `series_id` (an md5 of its path) names, under the TV show paths.
fn series_folder(options: &LibraryOptions, series_id: &str, unlisted: &Unlisted) -> Option<String> {
    options
        .paths_for("tvshows")
        .into_iter()
        .filter(|config| scannable(&config.path, unlisted))
        .find_map(|config| {
            directories(&config.path, unlisted)
                .into_iter()
                .find(|folder| hash::md5(folder) == series_id)
        })
}

/// `scanSeasonsInSeries()`.
fn seasons_in(options: &LibraryOptions, series_path: &str, unlisted: &Unlisted) -> Vec<Value> {
    if !exists(series_path) {
        return Vec::new();
    }
    let mut seasons = Vec::new();
    for folder in directories(series_path, unlisted) {
        if let Some(number) = library::SEASON_FOLDER.first_group(library::basename(&folder)) {
            let episodes = video_files(options, &folder, false, unlisted).len();
            seasons.push(library::season_item(
                &hash::md5(&folder),
                library::php_int(&number),
                &folder,
                episodes,
            ));
        }
    }
    let direct = video_files(options, series_path, false, unlisted);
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

/// `fetchSeasons()`.
pub(super) fn seasons(options: &LibraryOptions, series_id: &str, unlisted: &Unlisted) -> Vec<Value> {
    series_folder(options, series_id, unlisted)
        .map(|folder| seasons_in(options, &folder, unlisted))
        .unwrap_or_default()
}

/// `fetchEpisodes()`: the season folder's episodes, or the whole series folder's when the
/// season isn't one of its folders.
pub(super) fn episodes(options: &LibraryOptions, series_id: &str, season_id: &str, unlisted: &Unlisted) -> Vec<Value> {
    let mut episodes = Vec::new();
    for config in options.paths_for("tvshows") {
        if !scannable(&config.path, unlisted) {
            continue;
        }
        for folder in directories(&config.path, unlisted) {
            if hash::md5(&folder) != series_id {
                continue;
            }
            let season_path = seasons_in(options, &folder, unlisted)
                .into_iter()
                .find(|season| season["Id"] == season_id)
                .and_then(|season| season["Path"].as_str().map(str::to_string));
            let files = match season_path {
                Some(season_path) => video_files(options, &season_path, false, unlisted),
                None => video_files(options, &folder, true, unlisted),
            };
            let show = library::basename(&folder).to_string();
            for file in files {
                if let Some(episode) = library::parse_episode(library::basename(&file), &file, file_size(&file), &show)
                {
                    episodes.push(episode);
                }
            }
        }
    }
    episodes
}
