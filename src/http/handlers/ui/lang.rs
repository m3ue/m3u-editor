use laravel::prelude::*;

use crate::support::lang;

/// A locale's translations for the UI's `__()`, cached by the browser: the URL carries the
/// asset version, which changes with each release.
pub async fn show(Params(file): Params<String>) -> laravel::Result<Response> {
    let locale = file.strip_suffix(".json").unwrap_or_default();
    let path = lang::file(locale).or_abort(404)?;
    let body = laravel::task::spawn_blocking(move || std::fs::read(path)).await??;
    Ok(Response::new(body)
        .with_header("content-type", "application/json")
        .with_header("cache-control", "public, max-age=31536000, immutable"))
}
