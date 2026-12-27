//! A port of `sparkison/m3u-parser` (`M3uParser::parseFile()` with `addDefaultTags()`), byte
//! for byte: `fgets()` line chunking, the BOM, comments, multi-line entries, its regexes
//! (PCRE2 without UTF mode, like the PHP library's patterns) and its error behavior.

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::sync::LazyLock;

use pcre2::bytes::{Regex, RegexBuilder};

/// One parsed tag of an entry, in file order.
#[derive(Debug, Clone, PartialEq)]
pub enum Tag {
    ExtInf {
        title: Vec<u8>,
        attributes: Vec<(Vec<u8>, Vec<u8>)>,
    },
    ExtGrp(Vec<u8>),
    ExtVlcOpt(Vec<u8>, Vec<u8>),
    KodiDrop(Vec<u8>, Vec<u8>),
    /// `#EXTTV`, `#EXTLOGO`, `#PLAYLIST`, `#EXTTITLE`, `#EXTALBUMARTURL`: matched, unused here.
    Other,
}

impl Tag {
    /// `ExtInf::getAttribute()`
    pub fn attribute(&self, name: &[u8]) -> Option<&[u8]> {
        match self {
            Tag::ExtInf { attributes, .. } => attributes
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_slice()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub tags: Vec<Tag>,
    /// `null` when the file ended before the entry's path; PHP's `getPath()` then throws.
    pub path: Option<Vec<u8>>,
}

/// Parsing outcome: the entries, the per-line errors the library collects, or the error that
/// stops PHP's import (a warning turned `ErrorException`).
pub struct Parsed {
    pub entries: Vec<Entry>,
    pub errors: Vec<String>,
}

const PREFIXES: [(&[u8], TagKind); 9] = [
    (b"#EXTINF:", TagKind::ExtInf),
    (b"#EXTTV:", TagKind::ExtTv),
    (b"#EXTLOGO:", TagKind::Other),
    (b"#EXTVLCOPT:", TagKind::ExtVlcOpt),
    (b"#KODIPROP:", TagKind::KodiDrop),
    (b"#EXTGRP:", TagKind::ExtGrp),
    (b"#PLAYLIST:", TagKind::Other),
    (b"#EXTTITLE:", TagKind::Other),
    (b"#EXTALBUMARTURL:", TagKind::Other),
];

#[derive(Clone, Copy)]
enum TagKind {
    ExtInf,
    ExtTv,
    ExtVlcOpt,
    KodiDrop,
    ExtGrp,
    Other,
}

fn byte_regex(pattern: &str) -> Regex {
    RegexBuilder::new()
        .jit_if_available(true)
        .build(pattern)
        .expect("valid pattern")
}

static COMMA_SPACES: LazyLock<Regex> = LazyLock::new(|| byte_regex(r"\s*,\s*"));
static EXTINF: LazyLock<Regex> =
    LazyLock::new(|| byte_regex(r#"^(-?[\d\.]+)\s*(?:\s*(?:[^=\s]+=["][^"]*["]|[^=\s]+=[^ ]*|[^=\s,]+))*,(.*)$"#));
static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| byte_regex(r#"([^=" ]+)=("(?:\\"|[^"])*"|(?:\\"|[^=" ])+)"#));

/// `stripos($line, $prefix) === 0`
fn starts_with_ignore_case(line: &[u8], prefix: &[u8]) -> bool {
    line.len() >= prefix.len() && line[..prefix.len()].eq_ignore_ascii_case(prefix)
}

fn tag_kind(line: &[u8]) -> Option<(TagKind, usize)> {
    PREFIXES
        .iter()
        .find(|(prefix, _)| starts_with_ignore_case(line, prefix))
        .map(|(prefix, kind)| (*kind, prefix.len()))
}

fn is_ext_m3u(line: &[u8]) -> bool {
    starts_with_ignore_case(line, b"#EXTM3U")
}

fn is_comment(line: &[u8]) -> bool {
    tag_kind(line).is_none() && line.first() == Some(&b'#') && !is_ext_m3u(line)
}

/// PHP's `trim()` default characters.
pub fn trim(value: &[u8]) -> &[u8] {
    let is_trimmed = |byte: &u8| matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | b'\0' | b'\x0B');
    let start = value.iter().position(|byte| !is_trimmed(byte)).unwrap_or(value.len());
    let end = value
        .iter()
        .rposition(|byte| !is_trimmed(byte))
        .map_or(start, |end| end + 1);
    &value[start..end.max(start)]
}

/// `rtrim($line, "\r\n")`
fn rtrim_newlines(value: &[u8]) -> &[u8] {
    let end = value
        .iter()
        .rposition(|byte| !matches!(byte, b'\r' | b'\n'))
        .map_or(0, |end| end + 1);
    &value[..end]
}

/// `stripslashes()`
fn stripslashes(value: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(value.len());
    let mut index = 0;
    while index < value.len() {
        if value[index] == b'\\' {
            match value.get(index + 1) {
                Some(b'0') => out.push(0),
                Some(&byte) => out.push(byte),
                None => {}
            }
            index += 2;
        } else {
            out.push(value[index]);
            index += 1;
        }
    }
    out
}

/// `fgets($handle, $maxLength)`: through the next `\n`, or `$maxLength - 1` bytes.
struct Lines {
    reader: BufReader<File>,
    max: usize,
}

impl Lines {
    fn next(&mut self) -> std::io::Result<Option<Vec<u8>>> {
        let mut line = Vec::new();
        while line.len() < self.max {
            let available = self.reader.fill_buf()?;
            if available.is_empty() {
                break;
            }
            let room = self.max - line.len();
            let window = &available[..available.len().min(room)];
            match window.iter().position(|byte| *byte == b'\n') {
                Some(at) => {
                    line.extend_from_slice(&window[..=at]);
                    self.reader.consume(at + 1);
                    return Ok(Some(line));
                }
                None => {
                    let taken = window.len();
                    line.extend_from_slice(window);
                    self.reader.consume(taken);
                }
            }
        }
        Ok((!line.is_empty()).then_some(line))
    }
}

/// Whether a downloaded or local file could be a playlist. The parser takes any line that isn't a tag for
/// a channel's path, so a provider's error page or a wrong upload would replace every channel with
/// its lines (#1984, #1988). Refused: markup and JSON, and text with neither a tag nor a URL. An empty file passes,
/// as the import then leaves the channels alone.
pub fn is_playlist(path: &Path) -> std::io::Result<bool> {
    let mut lines = Lines {
        reader: BufReader::with_capacity(1 << 16, File::open(path)?),
        max: 65535,
    };
    let mut empty = true;
    while let Some(line) = lines.next()? {
        let line = trim(line.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&line));
        if line.is_empty() {
            continue;
        }
        if empty && matches!(line[0], b'<' | b'{' | b'[') {
            return Ok(false);
        }
        empty = false;
        if starts_with_ignore_case(line, b"#EXT") || line.windows(3).any(|window| window == b"://") {
            return Ok(true);
        }
    }
    Ok(empty)
}

/// `$parser->parseFile($path, max_length: $maxLength)`, fully consumed.
pub fn parse_file(path: &Path, max_length: usize) -> Result<Parsed, String> {
    let file = File::open(path).map_err(|error| {
        format!(
            "fopen({}): Failed to open stream: {}",
            path.display(),
            match error.kind() {
                std::io::ErrorKind::NotFound => "No such file or directory".to_string(),
                std::io::ErrorKind::PermissionDenied => "Permission denied".to_string(),
                _ => error.to_string(),
            }
        )
    })?;
    let mut lines = Lines {
        reader: BufReader::with_capacity(1 << 20, file),
        max: max_length.saturating_sub(1).max(1),
    };
    let io = |error: std::io::Error| error.to_string();

    let mut parsed = Parsed {
        entries: Vec::new(),
        errors: Vec::new(),
    };
    let mut index = 0;
    while let Some(mut line) = lines.next().map_err(io)? {
        if index == 0 && line.starts_with(b"\xEF\xBB\xBF") {
            line.drain(..3);
        }
        index += 1;

        // A partial line (too long, or the file's unterminated last line) is skipped
        if !(line.ends_with(b"\n") || line.ends_with(b"\r")) {
            continue;
        }
        let line_str = rtrim_newlines(&line);
        if line_str.is_empty() || is_comment(line_str) || is_ext_m3u(line_str) {
            continue;
        }

        match parse_entry(line, &mut lines)? {
            Ok(entry) => parsed.entries.push(entry),
            Err(error) => parsed.errors.push(format!("Line {index}: {error}")),
        }
    }

    Ok(parsed)
}

/// `parseLine()`: tags until the first line that isn't one, which is the entry's path. The
/// outer error is fatal for the import; the inner one is a parse error for this line.
fn parse_entry(first: Vec<u8>, lines: &mut Lines) -> Result<Result<Entry, String>, String> {
    let mut entry = Entry {
        tags: Vec::new(),
        path: None,
    };
    let mut next = Some(first);
    while let Some(raw) = next {
        let line = rtrim_newlines(&raw);
        if !(line.is_empty() || is_comment(line) || is_ext_m3u(line)) {
            match tag_kind(line) {
                Some((kind, prefix)) => match make_tag(kind, line, prefix)? {
                    Ok(tag) => entry.tags.push(tag),
                    Err(error) => return Ok(Err(error)),
                },
                None => {
                    entry.path = Some(line.to_vec());
                    break;
                }
            }
        }
        next = lines.next().map_err(|error| error.to_string())?;
    }
    Ok(Ok(entry))
}

/// A tag's constructor. `Err` is a PHP warning (fatal); the inner `Err` is the library's
/// `InvalidArgumentException` for a malformed `#EXTINF`.
fn make_tag(kind: TagKind, line: &[u8], prefix: usize) -> Result<Result<Tag, String>, String> {
    let data = &line[prefix..];
    let key_value = |data: &[u8]| -> Result<(Vec<u8>, Vec<u8>), String> {
        let data = trim(data);
        let at = data
            .iter()
            .position(|byte| *byte == b'=')
            .ok_or_else(|| "Undefined array key 1".to_string())?;
        Ok((data[..at].to_vec(), data[at + 1..].to_vec()))
    };

    Ok(Ok(match kind {
        TagKind::ExtInf => match ext_inf(line, data) {
            Ok(tag) => tag,
            Err(error) => return Ok(Err(error)),
        },
        TagKind::ExtTv => {
            let parts = data.splitn(4, |byte| *byte == b';').count();
            if parts < 3 {
                return Err(format!("Undefined array key {parts}"));
            }
            Tag::Other
        }
        TagKind::ExtVlcOpt => {
            let (key, value) = key_value(data)?;
            Tag::ExtVlcOpt(key, value)
        }
        TagKind::KodiDrop => {
            let (key, value) = key_value(data)?;
            Tag::KodiDrop(key, value)
        }
        TagKind::ExtGrp => Tag::ExtGrp(trim(data).to_vec()),
        TagKind::Other => Tag::Other,
    }))
}

/// `ExtInf::make()`
fn ext_inf(line: &[u8], data: &[u8]) -> Result<Tag, String> {
    let invalid = || {
        format!(
            "[[ Invalid EXTINF format ]] Check for additional, missing or invalid characters, spaces around commas, unclosed commas, etc. The invalid line was: `{}`",
            String::from_utf8_lossy(line)
        )
    };

    // Remove additional spaces around commas
    let mut normalized = Vec::with_capacity(data.len());
    let mut last = 0;
    for found in COMMA_SPACES.find_iter(data) {
        let found = found.map_err(|_| invalid())?;
        normalized.extend_from_slice(&data[last..found.start()]);
        normalized.push(b',');
        last = found.end();
    }
    normalized.extend_from_slice(&data[last..]);

    let captures = match EXTINF.captures(&normalized) {
        Ok(Some(captures)) => captures,
        _ => return Err(invalid()),
    };
    let duration = captures.get(1).map_or(0, |found| found.as_bytes().len());
    let raw_title = captures.get(2).map_or(&[][..], |found| found.as_bytes());
    let title = trim(raw_title).to_vec();

    // The attributes sit between the duration and the title, after the first space
    let middle = &normalized[duration..normalized.len() - raw_title.len()];
    let mut attributes: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    if let Some(space) = middle.iter().position(|byte| *byte == b' ') {
        let rest = trim(&middle[space + 1..]);
        if !(rest.is_empty() || rest == b"0") {
            for found in ATTRIBUTE.captures_iter(rest) {
                let Ok(found) = found else { break };
                let key = found.get(1).map_or(&[][..], |key| key.as_bytes()).to_vec();
                let value = found.get(2).map_or(&[][..], |value| value.as_bytes());
                let value = stripslashes(trim_quotes(value));
                match attributes.iter_mut().find(|(existing, _)| *existing == key) {
                    Some((_, existing)) => *existing = value,
                    None => attributes.push((key, value)),
                }
            }
        }
    }

    Ok(Tag::ExtInf { title, attributes })
}

/// `trim($value, '"')`
fn trim_quotes(value: &[u8]) -> &[u8] {
    let start = value.iter().position(|byte| *byte != b'"').unwrap_or(value.len());
    let end = value
        .iter()
        .rposition(|byte| *byte != b'"')
        .map_or(start, |end| end + 1);
    &value[start..end.max(start)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(contents: &[u8]) -> Parsed {
        let dir = std::env::temp_dir().join(format!("m3ue-m3u-{}-{}", std::process::id(), contents.len()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("playlist.m3u");
        std::fs::write(&path, contents).unwrap();
        parse_file(&path, 65536).unwrap()
    }

    #[test]
    fn parses_entries_like_the_php_library() {
        let parsed = parse(
            b"\xEF\xBB\xBF#EXTM3U x-tvg-url=\"a\"\n# a comment\n#EXTINF:-1 tvg-id=\"cnn.us\" tvg-name=\"CNN\" group-title=\"News\" , CNN HD\n#EXTVLCOPT:http-user-agent=UA=1\nhttp://x/1.ts\n\n#extinf:0,Plain\n#EXTGRP:  Movies \nhttp://x/2.ts\n",
        );
        assert!(parsed.errors.is_empty());
        assert_eq!(parsed.entries.len(), 2);

        let first = &parsed.entries[0];
        assert_eq!(first.path.as_deref(), Some(&b"http://x/1.ts"[..]));
        match &first.tags[0] {
            Tag::ExtInf { title, attributes } => {
                assert_eq!(title, b"CNN HD");
                assert_eq!(attributes[0], (b"tvg-id".to_vec(), b"cnn.us".to_vec()));
                assert_eq!(first.tags[0].attribute(b"group-title"), Some(&b"News"[..]));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            first.tags[1],
            Tag::ExtVlcOpt(b"http-user-agent".to_vec(), b"UA=1".to_vec())
        );
        assert_eq!(parsed.entries[1].tags[1], Tag::ExtGrp(b"Movies".to_vec()));
    }

    #[test]
    fn records_invalid_extinf_and_keeps_its_url_as_an_entry() {
        let parsed = parse(b"#EXTM3U\n#EXTINF:abc,Broken\nhttp://x/1.ts\n");
        assert_eq!(parsed.errors.len(), 1);
        assert!(parsed.errors[0].starts_with("Line 2: [[ Invalid EXTINF format ]]"));
        assert_eq!(parsed.entries.len(), 1);
        assert!(parsed.entries[0].tags.is_empty());
    }

    #[test]
    fn skips_partial_lines_and_ends_without_a_path() {
        // The last line has no newline, so the outer loop skips it
        assert_eq!(parse(b"#EXTM3U\nhttp://x/1.ts").entries.len(), 0);
        // A tag line read inside an entry at the end of the file leaves no path
        let parsed = parse(b"#EXTINF:-1,A\n");
        assert_eq!(parsed.entries[0].path, None);
    }

    #[test]
    fn strips_slashes_and_quotes_from_attributes() {
        let parsed = parse(b"#EXTINF:-1 tvg-name=\"A \\\"B\\\"\" tvg-logo=x\\\\y,T\nu\n");
        // PHP 8.4 + sparkison/m3u-parser: the unquoted value keeps the comma before the title,
        // and a closing `\"` loses its quote to trim() and its backslash to stripslashes()
        let tag = &parsed.entries[0].tags[0];
        assert_eq!(tag.attribute(b"tvg-logo"), Some(&b"x\\y,"[..]));
        assert_eq!(tag.attribute(b"tvg-name"), Some(&b"A \"B"[..]));
    }
}
