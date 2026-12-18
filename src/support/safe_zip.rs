//! `SafeZipExtractor`: unpacking a downloaded zip (an M3U TV web build, a plugin release) with
//! every entry kept under the destination: no absolute or `..` paths and no symlinks, within a
//! file count and extracted size budget.

use std::io::Read;
use std::path::Path;

/// What an archive may hold, and how its errors name it.
pub struct Limits {
    /// The archive's kind in errors ("M3U TV web archive").
    pub label: &'static str,
    /// The error for a file that isn't a zip.
    pub invalid: &'static str,
    pub max_files: usize,
    pub max_bytes: u64,
}

/// Every entry of `archive` under `root`, or the first entry that breaks the rules.
pub fn extract(archive: &Path, root: &Path, limits: &Limits) -> laravel::Result<()> {
    let label = limits.label;
    let name = archive
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("archive.zip");
    let mut zip =
        zip::ZipArchive::new(std::fs::File::open(archive)?).map_err(|_| laravel::Error::msg(limits.invalid))?;
    let (mut files, mut bytes) = (0usize, 0u64);
    for index in 0..zip.len() {
        let mut entry = zip
            .by_index(index)
            .map_err(|_| laravel::Error::msg(format!("{label} [{name}] contains an unreadable zip entry.")))?;
        let raw = entry
            .name()
            .map_err(|_| laravel::Error::msg(format!("{label} [{name}] contains an unreadable zip entry.")))?
            .into_owned();
        let path = normalize_entry_path(&raw)
            .map_err(|problem| laravel::Error::msg(format!("{label} [{name}] contains {problem} [{raw}].")))?;
        if entry.unix_mode().is_some_and(|mode| mode & 0o170000 == 0o120000) {
            return Err(laravel::Error::msg(format!(
                "{label} [{name}] contains a symlink entry [{raw}], which is not allowed."
            )));
        }
        let destination = root.join(&path);
        if raw.ends_with('/') {
            std::fs::create_dir_all(&destination)?;
            continue;
        }
        files += 1;
        bytes += entry.size();
        if files > limits.max_files {
            return Err(laravel::Error::msg(format!(
                "{label} [{name}] contains too many files."
            )));
        }
        if bytes > limits.max_bytes {
            return Err(laravel::Error::msg(format!(
                "{label} [{name}] exceeds the maximum extracted payload size."
            )));
        }
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut output = std::fs::File::create(&destination)?;
        // Never more than the entry claims, whatever the stream holds
        let size = entry.size();
        std::io::copy(&mut (&mut entry).take(size), &mut output)?;
    }
    Ok(())
}

/// `normalizeEntryPath()`: the entry's path, or what's wrong with it.
pub fn normalize_entry_path(entry: &str) -> Result<String, &'static str> {
    let mut normalized = entry.trim().replace('\\', "/");
    while normalized.contains("//") {
        normalized = normalized.replace("//", "/");
    }
    while let Some(rest) = normalized.strip_prefix("./") {
        normalized = rest.to_owned();
    }
    let trimmed = normalized.trim_matches('/');
    if trimmed.is_empty() {
        return Err("an empty entry name");
    }
    let drive = trimmed.len() >= 3 && trimmed.as_bytes()[0].is_ascii_alphabetic() && &trimmed[1..3] == ":/";
    if trimmed.contains('\0') || drive || normalized.starts_with('/') {
        return Err("an absolute path entry");
    }
    if trimmed
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err("an unsafe path entry");
    }
    Ok(trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_paths_stay_under_the_root() {
        assert_eq!(
            normalize_entry_path("./assets//main.js"),
            Ok("assets/main.js".to_owned())
        );
        assert_eq!(normalize_entry_path("dir\\file.txt"), Ok("dir/file.txt".to_owned()));
        assert_eq!(normalize_entry_path("/etc/passwd"), Err("an absolute path entry"));
        assert_eq!(normalize_entry_path("C:/x"), Err("an absolute path entry"));
        assert_eq!(normalize_entry_path("a/../../b"), Err("an unsafe path entry"));
        assert_eq!(normalize_entry_path("/"), Err("an empty entry name"));
    }
}
