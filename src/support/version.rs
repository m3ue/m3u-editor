//! The editor's version and project links: `config/editor.json`, built into the binary. The
//! version clients are told follows the branch the build came from (`GitInfoService`).
//! `config/dev.php` repeats the versions for installs from before the Rust app, whose update
//! check reads it from GitHub.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::Deserialize;

/// `config/editor.json`.
#[derive(Debug, Deserialize)]
pub struct Editor {
    pub version: String,
    pub dev_version: String,
    pub experimental_version: String,
    /// The editor's GitHub repository (`owner/name`).
    pub repo: String,
    /// M3U TV's GitHub repository (`owner/name`).
    pub tv_repo: String,
    pub tv_releases_url: String,
    pub support_url: String,
    /// The docs for this version. Defaulted, since the update check reads other branches' copies,
    /// which may not have it yet.
    #[serde(default)]
    pub docs_url: String,
}

impl Editor {
    /// The version a branch's build has: `dev_version` on `dev`, `experimental_version` on
    /// `experimental`, else `version`.
    pub fn version_for(&self, branch: Option<&str>) -> &str {
        match branch {
            Some("dev") => &self.dev_version,
            Some("experimental") => &self.experimental_version,
            _ => &self.version,
        }
    }
}

/// The editor's `config/editor.json`.
pub fn editor() -> &'static Editor {
    static EDITOR: OnceLock<Editor> = OnceLock::new();
    EDITOR.get_or_init(|| {
        serde_json::from_str(include_str!("../../config/editor.json")).expect("config/editor.json is valid")
    })
}

/// The version clients are told, for the branch the build came from.
pub fn version() -> String {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION
        .get_or_init(|| editor().version_for(branch(&base_path()).as_deref()).to_owned())
        .clone()
}

/// The editor's `base_path()`: `EDITOR_BASE_PATH`, else the directory above its `storage`
/// directory.
pub fn base_path() -> PathBuf {
    base_path_in(&laravel::config())
}

/// [`base_path`] in a configuration (one still being built, in `app.rs`).
pub fn base_path_in(config: &laravel::config::Config) -> PathBuf {
    if let Some(base) = config
        .section::<crate::config::editor::Editor>()
        .editor_base_path
        .clone()
    {
        return PathBuf::from(base);
    }
    let disk = super::storage::local_disk_in(config);
    disk.ancestors()
        .nth(3)
        .map_or_else(|| PathBuf::from("/var/www/html"), Path::to_path_buf)
}

/// `GitInfoService::getBranch()`: the `.git-info` file, else `GIT_BRANCH`, else the checkout's
/// branch, else `master`.
pub(crate) fn branch(base: &Path) -> Option<String> {
    if let Ok(info) = std::fs::read_to_string(base.join(".git-info")) {
        return info.trim().lines().find_map(|line| {
            let (key, value) = line.split_once('=')?;
            (key.eq_ignore_ascii_case("git_branch") && !value.is_empty()).then(|| value.to_owned())
        });
    }
    if let Some(branch) = std::env::var("GIT_BRANCH").ok().filter(|branch| !branch.is_empty()) {
        return Some(branch);
    }
    if base.join(".git").is_dir() {
        return std::fs::read_to_string(base.join(".git").join("HEAD"))
            .ok()
            .and_then(|head| head.trim().strip_prefix("ref: refs/heads/").map(str::to_owned));
    }
    Some("master".into())
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_the_editor_config() {
        let editor = super::editor();
        assert!(!editor.version.is_empty());
        assert_eq!(editor.version_for(Some("dev")), editor.dev_version);
        assert_eq!(editor.version_for(Some("experimental")), editor.experimental_version);
        assert_eq!(editor.version_for(Some("master")), editor.version);
    }
}
