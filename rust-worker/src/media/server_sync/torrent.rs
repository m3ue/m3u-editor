//! `TorrentTitleParser`: torrent/NZB-style file and directory names (`Show.Name.S01E01.1080p`,
//! `Show Name 2019-2025 [S01-S07] [1080p]`, `Movie.Name.2024.2160p.REMUX`) split into a title,
//! year, season and episode. Like the PHP class it works on bytes: its `trim()` of `' -'` and
//! the en dash strips single bytes, and a `/u` pattern that meets invalid UTF-8 doesn't match
//! (or leaves the subject as it was, as `preg_replace() ?? $title` does).

use std::sync::LazyLock;

use crate::support::pcre::Pattern;

/// What `parse()` returns.
#[derive(Debug, Clone, PartialEq)]
pub struct Parsed {
    pub title: String,
    pub year: Option<i64>,
    pub season: Option<i64>,
    pub episode: Option<i64>,
    pub is_episode: bool,
    pub is_pack: bool,
    pub is_multi_season_pack: bool,
}

fn pattern(source: &str) -> Pattern {
    Pattern::compile(source).unwrap_or_else(|error| panic!("invalid pattern {source}: {error}"))
}

static MULTI_SEASON: LazyLock<Pattern> =
    LazyLock::new(|| pattern(r"/[\[(]?[Ss](\d{1,2})\s*[-\x{2013}]\s*[Ss]?(\d{1,2})[\])]?/u"));
static SEASON_EPISODE: LazyLock<Pattern> = LazyLock::new(|| pattern(r"/[Ss](\d{1,2})[.\s]?[Ee](\d{1,3})/u"));
static CROSS_EPISODE: LazyLock<Pattern> = LazyLock::new(|| pattern(r"/\b(\d{1,2})x(\d{2,3})\b/u"));
static SEASON_WORD: LazyLock<Pattern> = LazyLock::new(|| pattern(r"/\b(?:Season|Saison)[\s.]?(\d{1,2})\b/iu"));
static SEASON_TAG: LazyLock<Pattern> = LazyLock::new(|| pattern(r"/\bS(\d{1,2})(?![Ee]\d)(?=[\s._\[(\-]|$)/iu"));
static YEAR_AFTER_DELIMITER: LazyLock<Pattern> =
    LazyLock::new(|| pattern(r"/(?<=[.\s(\[_-])(?:19|20)\d{2}(?=[.\s)\]_\-]|$)/u"));
static YEAR_GROUP_AFTER_DELIMITER: LazyLock<Pattern> =
    LazyLock::new(|| pattern(r"/(?<=[.\s(\[_-])((?:19|20)\d{2})(?=[.\s)\]_\-]|$)/u"));
static OPENING_BRACKET: LazyLock<Pattern> = LazyLock::new(|| pattern(r"/[\[({]/u"));
static TAG_BLOCK: LazyLock<Pattern> = LazyLock::new(|| pattern(r"/[\[({](?:[\w\s.,-]{1,40})[\])}]/u"));
static SITE_BRACKET: LazyLock<Pattern> = LazyLock::new(|| pattern(r"/^\s*\[[^\]]{1,50}\.[A-Za-z]{2,6}\]\s*/u"));
static SITE_WWW: LazyLock<Pattern> = LazyLock::new(|| pattern(r"/^\s*www\.\S+\s*[-\x{2013}]+\s*/iu"));
static LEADING_TAG: LazyLock<Pattern> = LazyLock::new(|| pattern(r"/^\s*\[[^\]]{0,60}\]\s*/u"));
static WORD_DOTS: LazyLock<Pattern> = LazyLock::new(|| pattern(r"/(?<!\d)\.|\.(?!\d)/u"));
static TRAILING_YEAR_RANGE: LazyLock<Pattern> = LazyLock::new(|| pattern(r"/\s+\d{4}\s*[-\x{2013}]\s*\d{4}\s*$/u"));
static TRAILING_YEAR: LazyLock<Pattern> = LazyLock::new(|| pattern(r"/\s+(?:19|20)\d{2}\s*$/u"));
static TRAILING_BRACKETED_YEAR: LazyLock<Pattern> = LazyLock::new(|| pattern(r"/\s*\(\d{4}\)\s*$/u"));
static TRAILING_TAG: LazyLock<Pattern> = LazyLock::new(|| pattern(r"/\s*[\[({][^\])}]{0,60}[\])}]\s*$/u"));
static SPACES: LazyLock<Pattern> = LazyLock::new(|| pattern(r"/\s{2,}/u"));

/// `TITLE_BREAK_PATTERN`: the tokens that end a clean title.
static TITLE_BREAK: LazyLock<Pattern> = LazyLock::new(|| {
    pattern(
        r"/(?:
        # Resolution
        \b(?:4K|UHD|2160p|2160i|1080p|1080i|720p|720i|576p|480p|480i|540p)\b
        # Source
        |\b(?:BluRay|Blu-Ray|BDRip|BRRip|BDRemux|BDREMUX|REMUX|
              WEB-DL|WEBDL|WEBRip|WEB-RIP|
              HDTV|PDTV|DVDRip|DVD-Rip|DVDSCR|VODRip|CAM)\b
        # Codec
        |\b(?:x264|x265|H\.264|H\.265|H264|H265|HEVC|AVC|xvid|divx|AV1)\b
        # Streaming service tags (short uppercase only, unlikely to appear in titles)
        |\b(?:NF|AMZN|ATVP|DSNP|PCOK|STAN)\b
        # Audio
        |\b(?:TrueHD|DTS-HD|DTS-ES|DTS|EAC3|E-AC-3|AC3|AAC|Atmos|DDP)\b
        # HDR and colour volume
        |\b(?:HDR10\+|HDR10|HDR|DoVi|DV)\b
        # Bit depth
        |\b(?:10Bit|10bit|8Bit|8bit|Hi10)\b
        # Release flags
        |\b(?:PROPER|REPACK|INTERNAL|RETAIL|EXTENDED|UNRATED|THEATRICAL|IMAX)\b
        # Multi-language release tags
        |\b(?:MULTi|MULTI|VFI|VFF|VFQ|VF2|VOSTFR|TRUEFRENCH|FRENCH)\b
        # Language release tags
        |\b(?:Lektor|Napisy|Lector|Dubbing)\b
    )/ixu",
    )
});

/// `preg_match()` with `PREG_OFFSET_CAPTURE`: the whole match's start and the groups, from
/// byte `start` on (`$offset`). `None` when it doesn't match, or the subject isn't valid UTF-8.
fn find(pattern: &Pattern, subject: &[u8], start: usize) -> Option<(usize, Vec<Option<Vec<u8>>>)> {
    let regex = pattern.regex();
    let mut locations = regex.capture_locations();
    let found = regex.captures_read_at(&mut locations, subject, start).ok()??;
    let groups = (1..locations.len())
        .map(|group| locations.get(group).map(|(from, to)| subject[from..to].to_vec()))
        .collect();
    Some((found.start(), groups))
}

/// `preg_replace()` with a literal replacement; `None` when matching fails.
fn replace(pattern: &Pattern, subject: &[u8], with: &[u8]) -> Option<Vec<u8>> {
    let mut result = Vec::with_capacity(subject.len());
    let mut last = 0;
    for found in pattern.regex().find_iter(subject) {
        let found = found.ok()?;
        result.extend_from_slice(&subject[last..found.start()]);
        result.extend_from_slice(with);
        last = found.end();
    }
    result.extend_from_slice(&subject[last..]);
    Some(result)
}

/// `$title = preg_replace(...) ?? $title`.
fn replace_or_keep(pattern: &Pattern, subject: Vec<u8>, with: &[u8]) -> Vec<u8> {
    replace(pattern, &subject, with).unwrap_or(subject)
}

/// PHP `trim()` with a character list (byte by byte).
fn trim_bytes<'a>(value: &'a [u8], characters: &[u8]) -> &'a [u8] {
    let start = value
        .iter()
        .position(|byte| !characters.contains(byte))
        .unwrap_or(value.len());
    let end = value
        .iter()
        .rposition(|byte| !characters.contains(byte))
        .map_or(start, |end| end + 1);
    &value[start..end.max(start)]
}

/// PHP's default `trim()` characters.
const WHITESPACE: &[u8] = b" \t\n\r\0\x0B";

fn int_of(group: &Option<Vec<u8>>) -> i64 {
    group
        .as_deref()
        .and_then(|digits| std::str::from_utf8(digits).ok())
        .and_then(|digits| digits.parse().ok())
        .unwrap_or(0)
}

/// `TorrentTitleParser::parse()`; `current_year` is `date('Y')`.
pub fn parse(filename: &str, current_year: i64) -> Parsed {
    let name = filename.as_bytes();
    // Strip an extension only when it looks like one (short, alphanumeric)
    let base = match name.iter().rposition(|byte| *byte == b'.') {
        Some(dot)
            if dot + 1 < name.len()
                && name.len() - dot - 1 <= 5
                && name[dot + 1..].iter().all(u8::is_ascii_alphanumeric) =>
        {
            &name[..dot]
        }
        _ => name,
    };
    let base = strip_site_watermarks(trim_bytes(base, WHITESPACE));
    let base = base.as_slice();

    let title = |end: usize| String::from_utf8_lossy(&clean_title(&base[..end])).into_owned();

    if let Some((start, groups)) = find(&MULTI_SEASON, base, 0) {
        return Parsed {
            title: title(start),
            year: extract_year(base, current_year),
            season: Some(int_of(&groups[0])),
            episode: None,
            is_episode: false,
            is_pack: true,
            is_multi_season_pack: true,
        };
    }

    for episode_pattern in [&*SEASON_EPISODE, &*CROSS_EPISODE] {
        if let Some((start, groups)) = find(episode_pattern, base, 0) {
            return Parsed {
                title: title(start),
                year: None,
                season: Some(int_of(&groups[0])),
                episode: Some(int_of(&groups[1])),
                is_episode: true,
                is_pack: false,
                is_multi_season_pack: false,
            };
        }
    }

    if let Some((start, groups)) = find(&SEASON_WORD, base, 0).or_else(|| find(&SEASON_TAG, base, 0)) {
        return Parsed {
            title: title(start),
            year: extract_year(base, current_year),
            season: Some(int_of(&groups[0])),
            episode: None,
            is_episode: false,
            is_pack: true,
            is_multi_season_pack: false,
        };
    }

    Parsed {
        title: title(find_title_break(base)),
        year: extract_year(base, current_year),
        season: None,
        episode: None,
        is_episode: false,
        is_pack: false,
        is_multi_season_pack: false,
    }
}

/// `stripSiteWatermarks()`.
fn strip_site_watermarks(value: &[u8]) -> Vec<u8> {
    let value = replace_or_keep(&SITE_BRACKET, value.to_vec(), b"");
    let value = replace_or_keep(&SITE_WWW, value, b"");
    trim_bytes(&value, WHITESPACE).to_vec()
}

/// `findTitleBreak()`: the byte where quality, source or codec tokens begin.
fn find_title_break(value: &[u8]) -> usize {
    let length = value.len();
    let mut min = length;

    // The first delimited year after position 2
    if let Some(start) = YEAR_AFTER_DELIMITER
        .regex()
        .find_iter(value)
        .map_while(Result::ok)
        .map(|found| found.start())
        .find(|start| *start > 2)
    {
        min = min.min(start);
    }

    if let Some((start, _)) = find(&TITLE_BREAK, value, 0) {
        min = min.min(start);
    }

    if let Some((bracket, _)) = find(&OPENING_BRACKET, value, 0)
        && bracket > 3
        && let Some((start, _)) = find(&TAG_BLOCK, value, bracket)
    {
        min = min.min(start);
    }

    if min == 0 { length } else { min }
}

/// `extractYear()`: the first delimited year from 1888 to two years ahead.
fn extract_year(value: &[u8], current_year: i64) -> Option<i64> {
    let regex = YEAR_GROUP_AFTER_DELIMITER.regex();
    for captures in regex.captures_iter(value) {
        let Ok(captures) = captures else {
            return None;
        };
        let year = int_of(&captures.get(1).map(|group| group.as_bytes().to_vec()));
        if (1888..=current_year + 2).contains(&year) {
            return Some(year);
        }
    }
    None
}

/// `cleanTitle()`.
fn clean_title(raw: &[u8]) -> Vec<u8> {
    let title = trim_bytes_end(raw, b" .-_([").to_vec();
    let title = replace_or_keep(&LEADING_TAG, title, b"");
    let title = replace_or_keep(&WORD_DOTS, title, b" ");
    let title: Vec<u8> = title
        .into_iter()
        .map(|byte| if byte == b'_' { b' ' } else { byte })
        .collect();
    let title = replace_or_keep(&TRAILING_YEAR_RANGE, title, b"");
    let title = replace_or_keep(&TRAILING_YEAR, title, b"");
    let title = replace_or_keep(&TRAILING_BRACKETED_YEAR, title, b"");
    let title = replace_or_keep(&TRAILING_TAG, title, b"");
    // trim($title, ' -–'): the en dash's three bytes are trimmed one by one
    let title = trim_bytes(&title, b" -\xE2\x80\x93").to_vec();
    let title = replace_or_keep(&SPACES, title, b" ");
    trim_bytes(&title, WHITESPACE).to_vec()
}

/// PHP `rtrim()` with a character list.
fn trim_bytes_end<'a>(value: &'a [u8], characters: &[u8]) -> &'a [u8] {
    let end = value
        .iter()
        .rposition(|byte| !characters.contains(byte))
        .map_or(0, |end| end + 1);
    &value[..end]
}
