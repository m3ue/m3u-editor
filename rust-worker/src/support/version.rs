//! The editor's version (`VersionServiceProvider::getVersion()`): `config/dev.php`'s version
//! for the branch the build came from (`GitInfoService`).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The version clients are told: `dev_version` on `dev`, `experimental_version` on
/// `experimental`, else `version`.
pub fn version() -> String {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION
        .get_or_init(|| {
            let base = base_path();
            let key = match branch(&base).as_deref() {
                Some("dev") => "dev_version",
                Some("experimental") => "experimental_version",
                _ => "version",
            };
            std::fs::read_to_string(base.join("config").join("dev.php"))
                .ok()
                .and_then(|config| config_string(&config, key))
                .unwrap_or_default()
        })
        .clone()
}

/// `config('dev.' . $key)`: a string from `config/dev.php`.
pub fn dev_config(key: &str) -> Option<String> {
    std::fs::read_to_string(base_path().join("config").join("dev.php"))
        .ok()
        .and_then(|config| config_string(&config, key))
}

/// The editor's `base_path()`: `EDITOR_BASE_PATH`, else the directory above its `storage`
/// directory.
pub fn base_path() -> PathBuf {
    if let Some(base) = crate::config::editor().editor_base_path {
        return PathBuf::from(base);
    }
    let disk = super::storage::local_disk();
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

/// A `'key' => 'value'` string from a PHP config array.
pub(crate) fn config_string(config: &str, key: &str) -> Option<String> {
    let needle = format!("'{key}'");
    let start = config.find(&needle)? + needle.len();
    let rest = config[start..].trim_start().strip_prefix("=>")?.trim_start();
    let quote = rest.chars().next().filter(|quote| *quote == '\'' || *quote == '"')?;
    let value = &rest[1..];
    Some(value[..value.find(quote)?].to_owned())
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_config_strings() {
        let config = "return [\n    'version' => '1.2.3',\n    'dev_version' => \"1.2.3-dev\",\n];";
        assert_eq!(super::config_string(config, "version").as_deref(), Some("1.2.3"));
        assert_eq!(
            super::config_string(config, "dev_version").as_deref(),
            Some("1.2.3-dev")
        );
        assert_eq!(super::config_string(config, "missing"), None);
    }
}
