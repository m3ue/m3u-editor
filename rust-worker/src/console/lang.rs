//! `lang:merge-conflicts`: the `lang/*.json` files' git merge conflicts resolved by taking both
//! sides, and every file sorted by key, so concurrent branches adding strings merge cleanly.

use std::path::Path;

use laravel::console::{Console, command};
use serde::Serialize;
use serde_json::{Map, Value};

/// Resolve git merge conflicts in the JSON language files by taking both sides (the current
/// branch's value wins a key both changed), and sort every file by key (also when nothing
/// conflicts).
#[command("lang:merge-conflicts")]
pub async fn merge_conflicts(console: &mut Console) -> laravel::Result<()> {
    let directory = crate::support::version::base_path().join("lang");
    let mut files: Vec<_> = std::fs::read_dir(&directory)?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .collect();
    files.sort();
    if files.is_empty() {
        return Err(laravel::Error::msg(format!(
            "No JSON files found in {}",
            directory.display()
        )));
    }

    let (mut resolved, mut sorted) = (0, 0);
    for file in &files {
        let name = file_name(file);
        let content = std::fs::read_to_string(file)?;
        let conflicted = content.contains("<<<<<<<");
        let normalized = if conflicted {
            resolve_conflicts(&content)
        } else {
            serde_json::from_str::<Map<String, Value>>(&content).ok()
        }
        .ok_or_else(|| laravel::Error::msg(format!("Could not parse JSON in {name} - resolve manually.")))
        .and_then(encode)?;

        if normalized == content {
            continue;
        }
        std::fs::write(file, &normalized)?;
        if conflicted {
            console.line(format!("Resolved: {name}"));
            resolved += 1;
        } else {
            console.line(format!("Sorted: {name}"));
            sorted += 1;
        }
    }

    if resolved > 0 {
        console.info(format!("Resolved conflicts in {resolved} file(s)."));
    }
    if sorted > 0 {
        console.info(format!("Re-sorted {sorted} conflict-free file(s)."));
    }
    if resolved == 0 && sorted == 0 {
        console.info(format!(
            "No conflicts found and all {} lang JSON file(s) are already sorted. Nothing to do.",
            files.len()
        ));
    }
    Ok(())
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The translations sorted by key, byte for byte (a total order, so the output is the same
/// however often it runs), pretty printed with 4 spaces, unicode and slashes unescaped.
fn encode(translations: Map<String, Value>) -> laravel::Result<String> {
    let mut entries: Vec<(String, Value)> = translations.into_iter().collect();
    entries.sort_by(|(left, _), (right, _)| left.as_bytes().cmp(right.as_bytes()));
    let ordered: serde_json::Map<String, Value> = entries.into_iter().collect();

    let mut output = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b"    ");
    let mut serializer = serde_json::Serializer::with_formatter(&mut output, formatter);
    ordered.serialize(&mut serializer)?;
    let mut text = String::from_utf8(output).map_err(|error| laravel::Error::msg(error.to_string()))?;
    text.push('\n');
    Ok(text)
}

/// Both sides of each conflict as complete files, unioned (the current branch, `HEAD`, wins a
/// key both have).
fn resolve_conflicts(content: &str) -> Option<Map<String, Value>> {
    let (mut head, mut theirs) = (Vec::new(), Vec::new());
    let (mut in_conflict, mut in_head) = (false, false);
    for line in content.split('\n') {
        if line.starts_with("<<<<<<<") {
            (in_conflict, in_head) = (true, true);
        } else if line == "=======" && in_conflict {
            in_head = false;
        } else if line.starts_with(">>>>>>>") && in_conflict {
            in_conflict = false;
        } else if !in_conflict {
            head.push(line);
            theirs.push(line);
        } else if in_head {
            head.push(line);
        } else {
            theirs.push(line);
        }
    }
    let mut merged: Map<String, Value> = serde_json::from_str(&head.join("\n")).ok()?;
    let theirs: Map<String, Value> = serde_json::from_str(&theirs.join("\n")).ok()?;
    for (key, value) in theirs {
        merged.entry(key).or_insert(value);
    }
    Some(merged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unions_both_sides_and_sorts_by_bytes() {
        let content = "{\n<<<<<<< HEAD\n    \"b\": \"ours\",\n    \"10\": \"ten\",\n=======\n    \"b\": \"theirs\",\n    \"9\": \"nine\",\n>>>>>>> branch\n    \"a/é\": \"x\"\n}\n";
        let merged = resolve_conflicts(content).expect("both sides parse");
        assert_eq!(
            encode(merged).unwrap(),
            "{\n    \"10\": \"ten\",\n    \"9\": \"nine\",\n    \"a/é\": \"x\",\n    \"b\": \"ours\"\n}\n"
        );
    }
}
