use std::path::PathBuf;

use laravel::prelude::*;

/// A locale's translations for the UI's `__()`, cached by the browser: the URL carries the
/// asset version, which changes with each release.
pub async fn show(Params(file): Params<String>) -> laravel::Result<Response> {
    let locale = file.strip_suffix(".json").unwrap_or_default();
    let path = self::file(locale).or_abort(404)?;
    let body = laravel::task::spawn_blocking(move || std::fs::read(path)).await??;
    Ok(Response::new(body)
        .with_header("content-type", "application/json")
        .with_header("cache-control", "public, max-age=31536000, immutable"))
}

/// A locale's translation file, when the editor has one, in the `lang` directory the framework
/// loads its translations from. Locale names are letters and `_` (`de`, `zh_CN`), so a name
/// can't reach outside it.
pub fn file(locale: &str) -> Option<PathBuf> {
    let plain = !locale.is_empty() && locale.chars().all(|c| c.is_ascii_alphabetic() || c == '_');
    let path = laravel::config()
        .app
        .base_path
        .join("lang")
        .join(format!("{locale}.json"));
    (plain && path.is_file()).then_some(path)
}
