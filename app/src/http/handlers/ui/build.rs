use std::path::PathBuf;

use laravel::prelude::*;

use crate::http::handlers::files::web_content_type;

/// A file of the UI's Vite build (`public/build`). Served by a route since the public file
/// fallback runs after the routes, and the Xtream stream route (`/{username}/{password}/{id}`)
/// would take `/build/assets/{file}`.
pub async fn show(Params(path): Params<String>) -> laravel::Result<Response> {
    let root: PathBuf = laravel::config().app.public_path("build");
    let file = std::fs::canonicalize(&root)
        .ok()
        .zip(std::fs::canonicalize(root.join(&path)).ok())
        .filter(|(root, file)| file.is_file() && file.starts_with(root))
        .map(|(_, file)| file)
        .or_abort(404)?;
    let extension = file
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_lowercase();
    let body = laravel::task::spawn_blocking(move || std::fs::read(file)).await??;
    // Vite names each asset by its content's hash
    let cache = if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    Ok(Response::new(body)
        .with_header(
            "content-type",
            web_content_type(&extension).unwrap_or("application/octet-stream"),
        )
        .with_header("cache-control", cache))
}
