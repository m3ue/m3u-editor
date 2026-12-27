//! The room the large file uploads get: playlists, EPGs and backups. The framework's own limits
//! (16 MB, 30 seconds) suit every other form.

use laravel::config::Config;
use laravel::http::middleware::{LimitUploads, Timeout};
use laravel::time::ToSpan;

use crate::config::editor::Editor;

/// Files up to `UPLOAD_MAX_MB`, with a megabyte over for the form around them. The routes are
/// registered before `laravel::config()` can be read, so they're handed this.
pub fn limit(config: &Config) -> LimitUploads {
    LimitUploads::megabytes(config.section::<Editor>().upload_max_megabytes() + 1)
}

/// How long one may take, on a slow connection.
pub(super) fn timeout() -> Timeout {
    Timeout::after(60.minutes())
}
