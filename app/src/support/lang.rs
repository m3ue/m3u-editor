//! `__()` for the editor's JSON translations (`lang/{locale}.json`).
//!
//! A UI request translates in the signed-in user's locale (`scope`, which the UI's routes run
//! in), and everything else in the app locale (`APP_LOCALE`, `en` by default), as a queued PHP
//! job did: the worker has no session to take the user's locale from. A key the locale's file
//! doesn't have is its own text, as the English keys are the English strings.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};

tokio::task_local! {
    /// The signed-in user's locale, for the request being answered.
    static REQUEST_LOCALE: String;
}

/// Runs `future` (a UI request) translating in `locale`, the user's, which has a file.
pub async fn scope<F: Future>(locale: String, future: F) -> F::Output {
    REQUEST_LOCALE.scope(locale, future).await
}

/// The locale translations use now: the request's user's, else the app locale.
fn current() -> String {
    REQUEST_LOCALE
        .try_with(|locale| locale.clone())
        .unwrap_or_else(|_| locale())
}

/// The current locale's lines, each locale's file read once.
fn lines() -> &'static HashMap<String, String> {
    static LINES: OnceLock<RwLock<HashMap<String, &'static HashMap<String, String>>>> = OnceLock::new();
    let cache = LINES.get_or_init(Default::default);
    let locale = current();
    if let Some(lines) = cache.read().ok().and_then(|cache| cache.get(&locale).copied()) {
        return lines;
    }
    let lines: HashMap<String, String> = std::fs::read_to_string(lang_path().join(format!("{locale}.json")))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let mut cache = cache.write().unwrap_or_else(std::sync::PoisonError::into_inner);
    // A handful of locales at most (only those with a file), each kept for the process's life
    cache.entry(locale).or_insert_with(|| Box::leak(Box::new(lines)))
}

/// `app()->getLocale()`: `APP_LOCALE`, else `en`.
pub fn locale() -> String {
    std::env::var("APP_LOCALE")
        .ok()
        .filter(|locale| !locale.is_empty())
        .unwrap_or_else(|| "en".into())
}

/// The editor's `lang_path()`: beside its `storage_path()`, as the application configured it
/// (the tests' storage is in their configuration, not the process's environment), else as
/// `STORAGE_PATH` names it.
fn lang_path() -> PathBuf {
    if laravel::context::Context::current().is_some() {
        return crate::support::version::base_path().join("lang");
    }
    let storage = std::env::var("STORAGE_PATH")
        .ok()
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| crate::config::filesystems::DEFAULT_STORAGE_PATH.into());
    PathBuf::from(storage)
        .parent()
        .map(|base| base.join("lang"))
        .unwrap_or_default()
}

/// A locale's translation file, when the editor has one. Locale names are letters and `_`
/// (`de`, `zh_CN`), so a name can't reach outside the lang directory.
pub fn file(locale: &str) -> Option<PathBuf> {
    let plain = !locale.is_empty() && locale.chars().all(|c| c.is_ascii_alphabetic() || c == '_');
    let path = lang_path().join(format!("{locale}.json"));
    (plain && path.is_file()).then_some(path)
}

/// `__($key)`.
pub fn get(key: &str) -> String {
    lines().get(key).cloned().unwrap_or_else(|| key.to_string())
}

/// `__($key, $replace)`.
pub fn trans(key: &str, replace: &[(&str, &(dyn ToString + Sync))]) -> String {
    let replace: Vec<(&str, String)> = replace.iter().map(|(name, value)| (*name, value.to_string())).collect();
    make_replacements(&get(key), &replace)
}

/// `trans_choice($key, $count, $replace)`: the line's `|`-separated form for `count` in the
/// app locale (`MessageSelector`: an explicit `{n}` or `[a,b]` range first, then the locale's
/// plural rule), with `:count` added to the replacements.
pub fn choice(key: &str, count: i64, replace: &[(&str, &(dyn ToString + Sync))]) -> String {
    let line = get(key);
    let segments: Vec<&str> = line.split('|').collect();
    let form = explicit_form(&segments, count).unwrap_or_else(|| {
        let stripped: Vec<String> = segments.iter().map(|segment| strip_condition(segment)).collect();
        let index = plural_index(count).min(stripped.len().saturating_sub(1));
        stripped.get(index).cloned().unwrap_or_default()
    });
    let mut pairs: Vec<(&str, String)> = vec![("count", count.to_string())];
    pairs.extend(replace.iter().map(|(name, value)| (*name, value.to_string())));
    make_replacements(&form, &pairs)
}

/// A segment whose `{n,m}` or `[n,*]` condition matches `count`.
fn explicit_form(segments: &[&str], count: i64) -> Option<String> {
    segments.iter().find_map(|segment| {
        let segment = segment.trim();
        let open = segment.chars().next().filter(|first| matches!(first, '{' | '['))?;
        let close = if open == '{' { '}' } else { ']' };
        let end = segment.find(close)?;
        let condition = &segment[1..end];
        let value = segment[end + 1..].trim().to_string();
        let matches = if open == '{' {
            condition
                .split(',')
                .any(|number| number.trim().parse::<i64>().ok() == Some(count))
        } else {
            let (from, to) = condition.split_once(',')?;
            let bound = |text: &str| (text.trim() != "*").then(|| text.trim().parse::<i64>().ok()).flatten();
            bound(from).is_none_or(|from| count >= from) && bound(to).is_none_or(|to| count <= to)
        };
        matches.then_some(value)
    })
}

/// A segment without its leading `{..}` or `[..]` condition.
fn strip_condition(segment: &str) -> String {
    let trimmed = segment.trim();
    for (open, close) in [('{', '}'), ('[', ']')] {
        if trimmed.starts_with(open)
            && let Some(end) = trimmed.find(close)
        {
            return trimmed[end + 1..].trim().to_string();
        }
    }
    trimmed.to_string()
}

/// `MessageSelector::getPluralIndex()` for the editor's locales.
fn plural_index(count: i64) -> usize {
    match current().as_str() {
        "zh_CN" | "zh" => 0,
        "fr" => usize::from(!(count == 0 || count == 1)),
        _ => usize::from(count != 1),
    }
}

/// `Translator::makeReplacements()`: each `:name`, `:Name` and `:NAME`, replaced as `strtr()`
/// does (the longest placeholder at each position wins, and a replacement is never rescanned).
pub fn make_replacements(line: &str, replace: &[(&str, String)]) -> String {
    if replace.is_empty() {
        return line.to_string();
    }
    let mut pairs: Vec<(String, String)> = Vec::new();
    for (name, value) in replace {
        pairs.push((format!(":{}", ucfirst(name)), ucfirst(value)));
        pairs.push((format!(":{}", name.to_uppercase()), value.to_uppercase()));
        pairs.push((format!(":{name}"), value.clone()));
    }
    // Later keys overwrite earlier ones in PHP's array, as a map does here
    let mut table: Vec<(String, String)> = Vec::new();
    for (from, to) in pairs {
        if let Some(existing) = table.iter_mut().find(|(key, _)| *key == from) {
            existing.1 = to;
        } else {
            table.push((from, to));
        }
    }
    table.sort_by_key(|(from, _)| std::cmp::Reverse(from.len()));

    let mut output = String::with_capacity(line.len());
    let mut rest = line;
    'scan: while !rest.is_empty() {
        for (from, to) in &table {
            if !from.is_empty() && rest.starts_with(from.as_str()) {
                output.push_str(to);
                rest = &rest[from.len()..];
                continue 'scan;
            }
        }
        let next = rest.chars().next().map_or(1, char::len_utf8);
        output.push_str(&rest[..next]);
        rest = &rest[next..];
    }

    output
}

/// `Str::ucfirst()`.
fn ucfirst(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_like_laravel() {
        let replace = [("playlist", "my list".to_string()), ("count", "3".to_string())];
        assert_eq!(
            make_replacements("Synced :count items for \":playlist\" (:Playlist, :PLAYLIST)", &replace),
            "Synced 3 items for \"my list\" (My list, MY LIST)"
        );
    }

    #[test]
    fn prefers_the_longest_placeholder() {
        let replace = [("s", "1".to_string()), ("show", "Lost".to_string())];
        assert_eq!(make_replacements(":show S:s", &replace), "Lost S1");
    }

    #[test]
    fn chooses_the_plural_form() {
        let line = ":count candidate built.|:count candidates built.";
        assert_eq!(choice(line, 1, &[]), "1 candidate built.");
        assert_eq!(choice(line, 3, &[]), "3 candidates built.");
        assert_eq!(choice("{0} None|[1,*] :count found", 0, &[]), "None");
        assert_eq!(choice("{0} None|[1,*] :count found", 4, &[]), "4 found");
    }

    #[test]
    fn does_not_rescan_replacements() {
        let replace = [("name", ":count".to_string()), ("count", "2".to_string())];
        assert_eq!(make_replacements(":name and :count", &replace), ":count and 2");
    }
}
