//! Debug Logs (`App\Filament\Pages\LogViewer`, admins only): the editor's daily log files
//! (`laravel-*.log` under `config('app.log.dir')`), parsed into entries, filtered by level and
//! text and paged, with Download and Clear log.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::SystemTime;

use laravel::auth::Authenticated;
use laravel::http::File;
use laravel::prelude::*;
use laravel_rust_wayfinder::{Page, typescript};
use regex::Regex;
use serde::Serialize;

use crate::http::handlers::ui::resource::{Action, Icon, Variant, toast};
use crate::models::User;
use crate::support::url::rawurlencode;

pub(super) fn routes(route: &mut Router) {
    route.get("/log-viewer", index);
    route.get("/log-viewer/download", download);
    route.delete("/log-viewer", clear);
}

/// The page sizes offered.
const PER_PAGE: [usize; 4] = [25, 50, 100, 250];

/// How much of a log's end is read (`parseLogFile()`'s 2 MB), to keep huge files cheap.
const MAX_BYTES: u64 = 2 * 1024 * 1024;

/// A log entry's header: `[YYYY-MM-DD HH:MM:SS] env.LEVEL: `.
static HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^\[(\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2})\] (\S+?)\.(\w+): ").expect("valid pattern")
});

/// A JSON context at the end of an entry's message line.
static CONTEXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)^(.*?)(\{.*\}|\[.*\])$").expect("valid pattern"));

/// An entry of a log file.
#[typescript]
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LogEntry {
    date: String,
    env: String,
    level: String,
    message: String,
    context: String,
    stack: String,
}

#[derive(Page)]
#[page("log-viewer/Index")]
pub struct LogViewer {
    actions: Vec<Action>,
    /// The log files' names, newest first.
    files: Vec<String>,
    file: String,
    level: String,
    search: String,
    per_page: usize,
    page: usize,
    entries: Vec<LogEntry>,
    total: usize,
    pages: usize,
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct LogQuery {
    file: Option<String>,
    level: Option<String>,
    search: Option<String>,
    per_page: Option<usize>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct FileQuery {
    file: Option<String>,
}

fn access(user: &User) -> laravel::Result<()> {
    laravel::abort_if(!user.is_admin, 403)
}

/// `getLogFiles()`: every `laravel-*.log` under the log directory (its subdirectories too), as
/// name and path, newest first.
fn log_files(dir: &Path) -> Vec<(String, PathBuf)> {
    fn walk(dir: &Path, found: &mut Vec<(String, PathBuf, SystemTime)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.is_dir() {
                walk(&path, found);
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("laravel-") && name.ends_with(".log") {
                let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                found.push((name, path, modified));
            }
        }
    }
    let mut found = Vec::new();
    walk(dir, &mut found);
    found.sort_by_key(|file| std::cmp::Reverse(file.2));
    // Keyed by name, as `mapWithKeys()` keeps the last of a repeated one
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for (name, path, _) in found {
        match files.iter_mut().find(|(existing, _)| *existing == name) {
            Some(existing) => existing.1 = path,
            None => files.push((name, path)),
        }
    }
    files
}

/// The picked file's path, if it's one of the log files.
fn picked(file: Option<&str>) -> Option<(String, PathBuf)> {
    let files = log_files(&crate::config::editor().log_dir());
    let file = file?;
    files.into_iter().find(|(name, _)| name == file)
}

/// `parseLogFile()`'s read: the file, or its last 2 MB without the first (partial) line.
fn read_tail(path: &Path) -> std::io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut handle = std::fs::File::open(path)?;
    let size = handle.metadata()?.len();
    let mut bytes = Vec::new();
    if size <= MAX_BYTES {
        handle.read_to_end(&mut bytes)?;
        return Ok(String::from_utf8_lossy(&bytes).into_owned());
    }
    handle.seek(SeekFrom::End(-(MAX_BYTES as i64)))?;
    handle.take(MAX_BYTES).read_to_end(&mut bytes)?;
    // `strpos() + 1`: past the first newline, or past the first byte when there's none
    let start = bytes.iter().position(|byte| *byte == b'\n').map_or(1, |at| at + 1);
    Ok(String::from_utf8_lossy(&bytes[start.min(bytes.len())..]).into_owned())
}

/// `parseLogFile()`: the entries of a log's content, newest first.
fn parse(content: &str) -> Vec<LogEntry> {
    let headers: Vec<_> = HEADER.captures_iter(content).collect();
    let mut entries = Vec::with_capacity(headers.len());
    for (index, header) in headers.iter().enumerate() {
        let whole = header.get(0).expect("the match");
        let end = headers
            .get(index + 1)
            .map_or(content.len(), |next| next.get(0).expect("the match").start());
        let body = content[whole.end()..end].trim();
        let (mut message, stack) = match body.split_once('\n') {
            Some((line, rest)) => (line.to_owned(), rest.trim().to_owned()),
            None => (body.to_owned(), String::new()),
        };
        let mut context = String::new();
        if let Some(parts) = CONTEXT.captures(&message) {
            let (before, json) = (parts[1].trim_end().to_owned(), parts[2].to_owned());
            message = before;
            context = json;
        }
        entries.push(LogEntry {
            date: header[1].to_owned(),
            env: header[2].to_owned(),
            level: header[3].to_uppercase(),
            message,
            context,
            stack,
        });
    }
    entries.reverse();
    entries
}

/// `getParsedEntries()`'s filters: the level (`all` for every one) and the text, matched in the
/// message, context and stack.
fn filter(entries: Vec<LogEntry>, level: &str, search: &str) -> Vec<LogEntry> {
    let needle = search.to_ascii_lowercase();
    entries
        .into_iter()
        .filter(|entry| level == "all" || entry.level.eq_ignore_ascii_case(level))
        .filter(|entry| {
            needle.is_empty()
                || [&entry.message, &entry.context, &entry.stack]
                    .iter()
                    .any(|text| text.to_ascii_lowercase().contains(&needle))
        })
        .collect()
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<LogQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    let dir = crate::config::editor().log_dir();
    let files = laravel::task::spawn_blocking(move || log_files(&dir)).await?;
    // `mount()`: the newest file to start with
    let file = query
        .file
        .clone()
        .or_else(|| files.first().map(|(name, _)| name.clone()))
        .unwrap_or_default();
    let level = query.level.clone().unwrap_or_else(|| "all".to_owned());
    let search = query.search.clone().unwrap_or_default();
    let per_page = query.per_page.filter(|size| PER_PAGE.contains(size)).unwrap_or(50);
    let path = files
        .iter()
        .find(|(name, _)| *name == file)
        .map(|(_, path)| path.clone());
    let entries = match path {
        Some(path) => {
            let (level, search) = (level.clone(), search.clone());
            laravel::task::spawn_blocking(move || {
                read_tail(&path).map(|content| filter(parse(&content), &level, &search))
            })
            .await?
            .unwrap_or_default()
        }
        None => Vec::new(),
    };
    let total = entries.len();
    let pages = total.div_ceil(per_page);
    let entries = entries
        .into_iter()
        .skip((query.page - 1) * per_page)
        .take(per_page)
        .collect();
    let encoded = rawurlencode(&file);
    let mut actions = Vec::new();
    if !file.is_empty() {
        actions.push(
            Action::link("download", "Download", format!("/log-viewer/download?file={encoded}"))
                .icon(Icon::Download)
                .variant(Variant::Outline),
        );
        actions.push(
            Action::delete("clear", "Clear log", format!("/log-viewer?file={encoded}")).confirm(
                "Clear log file?",
                Some("This will permanently delete all entries in the selected log file. This cannot be undone."),
                "Clear",
            ),
        );
    }
    Ok(LogViewer {
        actions,
        files: files.into_iter().map(|(name, _)| name).collect(),
        file,
        level,
        search,
        per_page,
        page: query.page,
        entries,
        total,
        pages,
    }
    .render())
}

/// `downloadLog()`: the picked file, under its own name.
pub async fn download(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<FileQuery>,
) -> laravel::Result<File> {
    access(&user)?;
    let (name, path) = picked(query.file.as_deref()).or_abort(404)?;
    Ok(File::download(path).name(name))
}

/// `clearLog()`: the picked file emptied.
pub async fn clear(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<FileQuery>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    if let Some((_, path)) = picked(query.file.as_deref()) {
        laravel::task::spawn_blocking(move || std::fs::write(path, "")).await??;
        toast("success", "Log cleared", None)?;
    }
    Ok(Redirect::back())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_entries_newest_first_with_context_and_stack() {
        let content = "noise before\n\
            [2026-12-12 10:00:00] local.INFO: Started {\"id\":1}\n\
            [2026-12-12 10:00:05] production.error: Failed hard [stack] here\n\
            #0 /app/a.php(1)\n#1 {main}\n\
            [2026-12-12 10:00:09] local.DEBUG: Plain\n";
        let entries = parse(content);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].message, "Plain");
        assert_eq!(entries[1].level, "ERROR");
        assert_eq!(entries[1].env, "production");
        assert_eq!(entries[1].message, "Failed hard [stack] here");
        assert_eq!(entries[1].stack, "#0 /app/a.php(1)\n#1 {main}");
        assert_eq!(entries[2].message, "Started");
        assert_eq!(entries[2].context, "{\"id\":1}");
        assert_eq!(filter(entries.clone(), "error", "").len(), 1);
        assert_eq!(filter(entries, "all", "MAIN").len(), 1);
    }
}
