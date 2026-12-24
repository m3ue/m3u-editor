//! The editor's `AioStreamsQualityParser`: AIOStreams stream objects normalized into a
//! consistent shape (resolution, source, languages, ...), filtered by a match profile's rules
//! and ranked to pick failover candidates. Display text varies by addon and formatter, so this
//! mostly keyword-matches the name, title and description, with the patterns PHP uses (run
//! through PCRE2, byte-mode unless they carry `u`, as in PHP).

use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use serde::Serialize;
use serde_json::{Map, Value};

use crate::support::json as php;
use crate::support::pcre::Pattern;

/// `VALID_CONTAINERS`: VOD container extensions (never the live `ts`/`m3u8`).
const VALID_CONTAINERS: [&str; 7] = ["mp4", "mkv", "avi", "webm", "mov", "m4v", "flv"];

/// `LANGUAGE_TOKENS`: filename tokens per language, matched whole-word and caselessly.
const LANGUAGE_TOKENS: [(&str, &str); 25] = [
    ("multi", "MULTI|MULTi|DUAL|DUAL[-. ]AUDIO|DUBLADO"),
    ("en", "ENG|ENGLISH"),
    ("fr", "FRENCH|TRUEFRENCH|VFF|VFQ|VFI|VF2|VF|VOF|FRA|FRE"),
    ("de", "GERMAN|GER|DEU"),
    ("es", "SPANISH|SPA|ESP|ESPANOL|CASTELLANO|LATINO|LAT"),
    ("it", "ITALIAN|ITA"),
    ("pt", "PORTUGUESE|POR|PT-BR|PTBR"),
    ("ru", "RUSSIAN|RUS"),
    ("uk", "UKRAINIAN|UKR"),
    ("pl", "POLISH|POL|PL|LEKTOR"),
    ("nl", "DUTCH|NLD"),
    ("sv", "SWEDISH|SWE"),
    ("da", "DANISH|DAN"),
    ("no", "NORWEGIAN|NOR"),
    ("fi", "FINNISH|FIN"),
    ("ja", "JAPANESE|JPN|JAP"),
    ("ko", "KOREAN|KOR"),
    ("zh", "CHINESE|CHI|MANDARIN|CANTONESE"),
    ("hi", "HINDI|HIN"),
    ("ar", "ARABIC|ARA"),
    ("tr", "TURKISH|TUR"),
    ("he", "HEBREW|HEB"),
    ("cs", "CZECH|CZE"),
    ("hu", "HUNGARIAN|HUN"),
    ("el", "GREEK|GRE"),
];

const LANGUAGE_FLAGS: [(&str, &str); 27] = [
    ("🇬🇧", "en"),
    ("🇺🇸", "en"),
    ("🇫🇷", "fr"),
    ("🇩🇪", "de"),
    ("🇪🇸", "es"),
    ("🇲🇽", "es"),
    ("🇮🇹", "it"),
    ("🇵🇹", "pt"),
    ("🇧🇷", "pt"),
    ("🇷🇺", "ru"),
    ("🇺🇦", "uk"),
    ("🇵🇱", "pl"),
    ("🇳🇱", "nl"),
    ("🇸🇪", "sv"),
    ("🇩🇰", "da"),
    ("🇳🇴", "no"),
    ("🇫🇮", "fi"),
    ("🇯🇵", "ja"),
    ("🇰🇷", "ko"),
    ("🇨🇳", "zh"),
    ("🇮🇳", "hi"),
    ("🇸🇦", "ar"),
    ("🇹🇷", "tr"),
    ("🇮🇱", "he"),
    ("🇨🇿", "cs"),
    ("🇭🇺", "hu"),
    ("🇬🇷", "el"),
];

/// `SOURCE_PATTERNS`: release sources, worst first.
const SOURCE_PATTERNS: [(&str, &str); 10] = [
    ("cam", r"/\b(HD-?)?CAM(-?RIP)?\b/i"),
    ("telesync", r"/\b(HD-?TS|TELESYNC|TS)\b/i"),
    ("telecine", r"/\b(HD-?TC|TELECINE)\b/i"),
    ("screener", r"/\b(DVD-?SCR|SCREENER|SCR)\b/i"),
    ("remux", r"/REMUX/i"),
    ("bluray", r"/\b(BLU-?RAY|BD-?RIP|BR-?RIP|BD25|BD50)\b/i"),
    ("webrip", r"/\bWEB-?RIP\b/i"),
    ("web-dl", r"/\bWEB([-. ]?DL)?\b/i"),
    ("hdtv", r"/\b(HDTV|PDTV)\b/i"),
    ("dvd", r"/\bDVD(-?RIP|5|9|R)?\b/i"),
];

/// The compiled patterns, by their PHP pattern string.
fn pattern(source: &str) -> Arc<Pattern> {
    static CACHE: LazyLock<Mutex<HashMap<String, Arc<Pattern>>>> = LazyLock::new(Default::default);
    let mut cache = CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    cache
        .entry(source.to_owned())
        .or_insert_with(|| Arc::new(Pattern::compile(source).expect("a valid built-in pattern")))
        .clone()
}

fn matches(source: &str, subject: &str) -> bool {
    pattern(source).is_match(subject)
}

/// `preg_match($pattern, $subject, $match, PREG_OFFSET_CAPTURE)`: the whole match's byte range.
fn find(source: &str, subject: &str) -> Option<(usize, usize)> {
    let pattern = pattern(source);
    let found = pattern.regex().find(subject.as_bytes()).ok()??;
    Some((found.start(), found.end()))
}

/// `preg_match_all()`'s whole matches.
fn find_all(source: &str, subject: &str) -> Vec<String> {
    let pattern = pattern(source);
    pattern
        .regex()
        .find_iter(subject.as_bytes())
        .filter_map(Result::ok)
        .map(|found| String::from_utf8_lossy(found.as_bytes()).into_owned())
        .collect()
}

/// `preg_quote($text, '/')`.
fn preg_quote(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len());
    for char in text.chars() {
        match char {
            '.' | '\\' | '+' | '*' | '?' | '[' | '^' | ']' | '$' | '(' | ')' | '{' | '}' | '=' | '!' | '<' | '>'
            | '|' | ':' | '-' | '#' | '/' => {
                quoted.push('\\');
                quoted.push(char);
            }
            '\0' => quoted.push_str("\\000"),
            other => quoted.push(other),
        }
    }
    quoted
}

/// `$stream[$key]` when it's there and not null.
fn field<'a>(stream: &'a Value, key: &str) -> Option<&'a Value> {
    stream.get(key).filter(|value| !value.is_null())
}

/// `(string) ($value ?? '')`.
fn text(value: Option<&Value>) -> String {
    value.map(php::to_string).unwrap_or_default()
}

/// A stream's normalized qualities (`parse()`), stored with each candidate.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Parsed {
    pub resolution: Option<i64>,
    pub hdr: bool,
    pub dv: bool,
    pub codec: Option<&'static str>,
    pub container: Option<String>,
    pub audio_channels: Option<&'static str>,
    pub audio_format: Option<&'static str>,
    /// `behaviorHints.videoSize` as the addon sent it, else the size the text names.
    pub size_bytes: Value,
    /// `seeders` as the addon sent it, else the count the text names.
    pub seeders: Value,
    pub cached: bool,
    pub source_addon: Value,
    pub source: Option<&'static str>,
    pub languages: Vec<String>,
    pub release_group: Option<String>,
}

impl Parsed {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    fn size(&self) -> Option<f64> {
        (!self.size_bytes.is_null()).then(|| php::float(&self.size_bytes))
    }

    fn seeders(&self) -> f64 {
        if self.seeders.is_null() {
            0.0
        } else {
            php::float(&self.seeders)
        }
    }
}

/// `parse()`.
pub fn parse(stream: &Value) -> Parsed {
    let haystack = ["name", "title", "description"]
        .iter()
        .filter_map(|key| stream.get(*key).filter(|value| php::truthy(value)))
        .map(php::to_string)
        .collect::<Vec<_>>()
        .join(" ");
    let hints = stream.get("behaviorHints").cloned().unwrap_or(Value::Null);
    let release_name = release_name(stream);
    let binge_group: Vec<String> = text(field(&hints, "bingeGroup"))
        .split('|')
        .map(str::to_owned)
        .collect();
    let binge = |index: usize| binge_group.get(index).cloned().unwrap_or_default();

    Parsed {
        // The filename/bingeGroup fallback only fills a resolution the display text didn't state
        resolution: parse_resolution(&haystack).or_else(|| parse_resolution(&format!("{release_name} {}", binge(1)))),
        hdr: matches(r"/\bHDR(10\+?)?\b/i", &haystack),
        dv: matches(r"/\bDV\b|Dolby[\s._-]?Vision/i", &haystack),
        codec: parse_codec(&haystack),
        container: parse_container(stream, &hints, &haystack),
        audio_channels: parse_audio_channels(&haystack),
        audio_format: parse_audio_format(&haystack),
        size_bytes: field(&hints, "videoSize")
            .cloned()
            .unwrap_or_else(|| parse_size_bytes(&haystack).map_or(Value::Null, Value::from)),
        seeders: field(stream, "seeders")
            .cloned()
            .unwrap_or_else(|| parse_seeders(&haystack).map_or(Value::Null, Value::from)),
        cached: match field(&hints, "cached") {
            Some(cached) => php::truthy(cached),
            None => matches(r"/\b(cached|instant)\b/i", &haystack),
        },
        source_addon: field(stream, "name").cloned().unwrap_or(Value::Null),
        source: parse_source(&binge(2), &release_name),
        languages: parse_languages(&release_name, &text(field(stream, "description"))),
        release_group: parse_release_group(&release_name, &binge_group),
    }
}

/// `releaseName()`: the release or file name, without its video extension.
fn release_name(stream: &Value) -> String {
    let name = text(
        stream
            .get("behaviorHints")
            .and_then(|hints| field(hints, "filename"))
            .or_else(|| field(stream, "title")),
    );
    pattern(r"/\.(mkv|mp4|avi|webm|mov|m4v|flv|ts)$/i")
        .replace_all(crate::support::strings::trim(&name), "")
        .unwrap_or_default()
}

/// `normalizeText()`: small capitals and zero-width characters folded to plain text.
pub fn normalize_text(text: &str) -> String {
    let text = pattern(r"/[\x{200B}-\x{200D}\x{2060}\x{FEFF}]/u")
        .replace_all(text, "")
        .unwrap_or_default();
    text.chars()
        .map(|char| match char {
            'ᴀ' => 'a',
            'ʙ' => 'b',
            'ᴄ' => 'c',
            'ᴅ' => 'd',
            'ᴇ' => 'e',
            'ꜰ' => 'f',
            'ɢ' => 'g',
            'ʜ' => 'h',
            'ɪ' => 'i',
            'ᴊ' => 'j',
            'ᴋ' => 'k',
            'ʟ' => 'l',
            'ᴍ' => 'm',
            'ɴ' => 'n',
            'ᴏ' => 'o',
            'ᴘ' => 'p',
            'ǫ' => 'q',
            'ʀ' => 'r',
            'ꜱ' => 's',
            'ᴛ' => 't',
            'ᴜ' => 'u',
            'ᴠ' => 'v',
            'ᴡ' => 'w',
            'ʏ' => 'y',
            'ᴢ' => 'z',
            other => other,
        })
        .collect()
}

/// `parseSource()`: the bingeGroup quality first (it's structured), then the release name's
/// tag part.
fn parse_source(binge_group_quality: &str, release_name: &str) -> Option<&'static str> {
    let (tags, title_gap) = release_tag_parts(release_name);
    for (text, gap) in [(binge_group_quality, ""), (tags.as_str(), title_gap.as_str())] {
        for (source, pattern) in SOURCE_PATTERNS {
            if has_release_tag(pattern, text, gap) {
                return Some(source);
            }
        }
    }
    None
}

/// `parseLanguages()`: audio language codes (ISO 639-1, plus `multi`).
fn parse_languages(release_name: &str, description: &str) -> Vec<String> {
    let (tags, title_gap) = release_tag_parts(release_name);
    let mut languages: Vec<String> = Vec::new();
    for (code, tokens) in LANGUAGE_TOKENS {
        if has_release_tag(&format!("/(?<![a-z0-9])({tokens})(?![a-z0-9])/i"), &tags, &title_gap) {
            languages.push(code.to_owned());
        }
    }
    if matches(r"/\p{Cyrillic}/u", release_name) {
        languages.push("ru".to_owned());
    }
    for (flag, code) in LANGUAGE_FLAGS {
        if description.contains(flag) {
            languages.push(code.to_owned());
        }
    }
    // `array_values(array_unique())`
    let mut unique: Vec<String> = Vec::new();
    for language in languages {
        if !unique.contains(&language) {
            unique.push(language);
        }
    }
    unique
}

/// `releaseTagParts()`: the part of a release name that carries its tags, and for episodes
/// the gap after SxxEyy that may hold the episode title.
fn release_tag_parts(release_name: &str) -> (String, String) {
    const RESOLUTION: &str = r"/\b\d{3,4}p\b|\b(4K|UHD)\b/i";

    if let Some((_, end)) = find(r"/\bS\d{1,2}E\d{1,3}\b/i", release_name) {
        let after_episode = &release_name[end..];
        let (tags, title_gap) = match find(RESOLUTION, after_episode) {
            Some((start, _)) => (&after_episode[start..], &after_episode[..start]),
            None => ("", after_episode),
        };
        // Capitalization tells scene tags from title words, so an all-lowercase name gets no gap
        let gap = if matches(r"/\p{Lu}/u", release_name) {
            title_gap
        } else {
            ""
        };
        return (tags.to_owned(), gap.to_owned());
    }

    if let Some((start, _)) =
        find(r"/(?<!\d)(19|20)\d{2}(?!\d)/", release_name).or_else(|| find(RESOLUTION, release_name))
    {
        return (release_name[start..].to_owned(), String::new());
    }
    (release_name.to_owned(), String::new())
}

/// `hasReleaseTag()`: anywhere in the tag part, or in an episode's title gap only when written
/// the way scene tags are rather than as a capitalized title word.
fn has_release_tag(pattern: &str, tags: &str, title_gap: &str) -> bool {
    if !tags.is_empty() && matches(pattern, tags) {
        return true;
    }
    if title_gap.is_empty() {
        return false;
    }
    find_all(pattern, title_gap)
        .iter()
        .any(|token| !matches(r"/^[A-Z][a-z]+$/", token))
}

/// `parseReleaseGroup()`.
fn parse_release_group(release_name: &str, binge_group: &[String]) -> Option<String> {
    // `! empty($bingeGroup[3])`
    if let Some(group) = binge_group.get(3).filter(|group| !group.is_empty() && *group != "0") {
        return Some(group.clone());
    }
    pattern(r"/-([A-Za-z0-9]+)$/").first_group(release_name)
}

fn parse_resolution(haystack: &str) -> Option<i64> {
    if matches(r"/\b(2160p|4k|uhd)\b/i", haystack) {
        Some(2160)
    } else if matches(r"/\b1080p\b/i", haystack) {
        Some(1080)
    } else if matches(r"/\b720p\b/i", haystack) {
        Some(720)
    } else if matches(r"/\b(480p|sd)\b/i", haystack) {
        Some(480)
    } else {
        None
    }
}

fn parse_codec(haystack: &str) -> Option<&'static str> {
    if matches(r"/\bAV1\b/i", haystack) {
        Some("av1")
    } else if matches(r"/\b(HEVC|x265|h\.?265)\b/i", haystack) {
        Some("hevc")
    } else if matches(r"/\b(x264|h\.?264|AVC)\b/i", haystack) {
        Some("avc")
    } else {
        None
    }
}

/// `parseContainer()`: the release filename's extension, the URL's, then a keyword in the text.
fn parse_container(stream: &Value, hints: &Value, haystack: &str) -> Option<String> {
    if let Some(extension) = extension_from_path(field(hints, "filename")) {
        return Some(extension);
    }
    if let Some(extension) = extension_from_path(field(stream, "url")) {
        return Some(extension);
    }
    pattern(&format!(r"/\.?\b({})\b/i", VALID_CONTAINERS.join("|")))
        .first_group(haystack)
        .map(|extension| extension.to_lowercase())
}

/// `extensionFromPath()`.
fn extension_from_path(path: Option<&Value>) -> Option<String> {
    let path = path.filter(|path| php::truthy(path)).map(php::to_string)?;
    let extension = crate::xtream::aiostreams::path_extension(&path).to_lowercase();
    VALID_CONTAINERS.contains(&extension.as_str()).then_some(extension)
}

fn parse_audio_channels(haystack: &str) -> Option<&'static str> {
    if matches(r"/\b7\.1\b/", haystack) {
        Some("7.1")
    } else if matches(r"/\b5\.1\b/", haystack) {
        Some("5.1")
    } else if matches(r"/\b2\.0\b|\bstereo\b/i", haystack) {
        Some("2.0")
    } else {
        None
    }
}

fn parse_audio_format(haystack: &str) -> Option<&'static str> {
    if matches(r"/\bATMOS\b/i", haystack) {
        Some("atmos")
    } else if matches(r"/\bTrueHD\b/i", haystack) {
        Some("truehd")
    } else if matches(r"/\bDTS[\s._-]?(HD|X)?\b/i", haystack) {
        Some("dts")
    } else if matches(r"/\bAC3|DD5\.1|Dolby[\s._-]?Digital\b/i", haystack) {
        Some("dd")
    } else if matches(r"/\bAAC\b/i", haystack) {
        Some("aac")
    } else {
        None
    }
}

/// `(float) $text`: the leading number, as PHP casts a string.
fn leading_float(text: &str) -> f64 {
    let mut end = 0;
    let mut seen_dot = false;
    for (index, char) in text.char_indices() {
        match char {
            '0'..='9' => end = index + 1,
            '.' if !seen_dot => seen_dot = true,
            _ => break,
        }
    }
    text[..end].parse().unwrap_or(0.0)
}

fn parse_size_bytes(haystack: &str) -> Option<i64> {
    let groups = pattern(r"/([\d.]+)\s?(GB|MB)\b/i").groups(haystack)?;
    let value = leading_float(&groups[1]);
    let bytes = if groups[2].eq_ignore_ascii_case("GB") {
        value * 1_073_741_824.0
    } else {
        value * 1_048_576.0
    };
    Some(bytes as i64)
}

fn parse_seeders(haystack: &str) -> Option<i64> {
    let groups = pattern(r"/👤\s?(\d+)|seeders?[:\s]+(\d+)/i").groups(haystack)?;
    // A matched "0" is a count, not a missing one
    let count = match groups.get(1).filter(|count| !count.is_empty()) {
        Some(count) => count.clone(),
        None => groups.get(2).cloned().unwrap_or_default(),
    };
    Some(crate::support::numbers::int(&count))
}

/// A match profile's rules (`normalizeRules()`), cast into a predictable shape.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Rules {
    pub avoid_hdr: bool,
    pub avoid_dv: bool,
    pub avoid_lossless_audio: bool,
    pub avoid_codecs: Vec<String>,
    pub max_audio_channels: Option<f64>,
    pub resolutions: Vec<i64>,
    pub only_listed_resolutions: bool,
    pub languages: Vec<String>,
    pub require_language: bool,
    pub excluded_sources: Vec<String>,
    pub excluded_keywords: Vec<String>,
    pub preferred_keywords: Vec<String>,
    pub min_size_bytes: Option<i64>,
    pub max_size_bytes: Option<i64>,
    pub prefer_cached: bool,
    pub prefer_smaller: bool,
}

/// `!empty($value)`.
fn filled(value: Option<&Value>) -> bool {
    value.is_some_and(php::truthy)
}

impl Rules {
    /// `normalizeRules()`: rules from a profile (or form state, where numbers arrive as strings
    /// and lists may hold blanks).
    pub fn normalize(preference: &Value) -> Self {
        let list = |key: &str| -> Vec<String> {
            let items: Vec<Value> = match preference.get(key) {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(items)) => items.clone(),
                Some(Value::Object(map)) => map.values().cloned().collect(),
                Some(other) => vec![other.clone()],
            };
            let mut values: Vec<String> = Vec::new();
            for item in items {
                // `is_array($value) ? reset($value) : $value`
                let item = match item {
                    Value::Array(items) => items.first().cloned().unwrap_or(Value::Bool(false)),
                    Value::Object(map) => map.values().next().cloned().unwrap_or(Value::Bool(false)),
                    other => other,
                };
                if matches!(item, Value::Null | Value::Bool(false)) || item == Value::String(String::new()) {
                    continue;
                }
                let value = crate::support::strings::trim(&php::to_string(&item)).to_owned();
                if !values.contains(&value) {
                    values.push(value);
                }
            }
            values
        };
        let flag = |key: &str, default: bool| {
            preference
                .get(key)
                .filter(|value| !value.is_null())
                .map_or(default, php::truthy)
        };
        let gigabytes = |key: &str| {
            preference
                .get(key)
                .filter(|value| php::is_numeric(value) && php::float(value) > 0.0)
                .map(|value| (php::float(value) * 1_073_741_824.0) as i64)
        };

        Self {
            avoid_hdr: flag("avoid_hdr", false),
            avoid_dv: flag("avoid_dv", false),
            avoid_lossless_audio: flag("avoid_lossless_audio", false),
            avoid_codecs: list("avoid_codecs").iter().map(|codec| codec.to_lowercase()).collect(),
            max_audio_channels: filled(preference.get("max_audio_channels"))
                .then(|| php::float(&preference["max_audio_channels"])),
            resolutions: list("resolutions")
                .iter()
                .map(|resolution| crate::support::numbers::int(resolution))
                .filter(|resolution| *resolution != 0)
                .collect(),
            only_listed_resolutions: flag("only_listed_resolutions", false),
            languages: list("languages")
                .iter()
                .map(|language| language.to_lowercase())
                .collect(),
            require_language: flag("require_language", false),
            excluded_sources: list("excluded_sources"),
            excluded_keywords: list("excluded_keywords"),
            preferred_keywords: list("preferred_keywords"),
            min_size_bytes: gigabytes("min_size_gb"),
            max_size_bytes: gigabytes("max_size_gb"),
            prefer_cached: flag("prefer_cached", true),
            prefer_smaller: flag("prefer_smaller", false),
        }
    }

    /// `orderingOnly()`: the same rules with every hard filter dropped, for a profile's "fall
    /// back to the best available stream".
    pub fn ordering_only(&self) -> Self {
        Self {
            resolutions: self.resolutions.clone(),
            languages: self.languages.clone(),
            preferred_keywords: self.preferred_keywords.clone(),
            prefer_cached: self.prefer_cached,
            prefer_smaller: self.prefer_smaller,
            ..Self::default()
        }
    }

    /// Whether the rules rule a stream out (`exclusionReason() !== null`).
    fn excludes(&self, parsed: &Parsed, stream: &Value) -> bool {
        self.exclusion_reason(parsed, stream).is_some()
    }

    /// `exclusionReason()`: why the rules skip a stream, or `None` when they allow it.
    fn exclusion_reason(&self, parsed: &Parsed, stream: &Value) -> Option<String> {
        let reason = |text: &str| Some(laravel::lang::get!(text));
        if self.avoid_hdr && parsed.hdr {
            return reason("HDR");
        }
        if self.avoid_dv && parsed.dv {
            return reason("Dolby Vision");
        }
        if self.avoid_lossless_audio && matches!(parsed.audio_format, Some("truehd" | "dts")) {
            return reason("Lossless audio");
        }
        if parsed
            .codec
            .is_some_and(|codec| self.avoid_codecs.iter().any(|avoided| avoided == codec))
        {
            return reason("Codec");
        }
        if self.max_audio_channels.is_some_and(|max| {
            max != 0.0
                && parsed
                    .audio_channels
                    .is_some_and(|channels| leading_float(channels) > max)
        }) {
            return reason("Audio channels");
        }
        if self.only_listed_resolutions
            && !self.resolutions.is_empty()
            && !parsed
                .resolution
                .is_some_and(|resolution| self.resolutions.contains(&resolution))
        {
            return reason("Resolution");
        }
        if self.require_language
            && !self.languages.is_empty()
            && language_rank(&parsed.languages, &self.languages).is_none()
        {
            return reason("Language");
        }
        if parsed
            .source
            .is_some_and(|source| self.excluded_sources.iter().any(|excluded| excluded == source))
        {
            return reason("Source");
        }
        if let Some(keyword) = first_matching_keyword(stream, &self.excluded_keywords) {
            return Some(laravel::lang::get!("Keyword: :keyword", keyword = keyword));
        }
        if parsed
            .size()
            .is_some_and(|size| size != 0.0 && self.min_size_bytes.is_some_and(|min| min != 0 && size < min as f64))
        {
            return reason("Too small");
        }
        if parsed
            .size()
            .is_some_and(|size| size != 0.0 && self.max_size_bytes.is_some_and(|max| max != 0 && size > max as f64))
        {
            return reason("Too large");
        }
        None
    }

    /// `comparators()`: most significant first. With no rules set: cached, resolution desc,
    /// seeders, size desc.
    fn compare(&self, a: &Candidate, b: &Candidate) -> Ordering {
        let (pa, pb) = (&a.parsed, &b.parsed);
        let mut order = Ordering::Equal;
        if self.prefer_cached {
            order = order.then(pb.cached.cmp(&pa.cached));
        }
        if !self.languages.is_empty() {
            let rank = |parsed: &Parsed| language_rank(&parsed.languages, &self.languages).unwrap_or(usize::MAX);
            order = order.then_with(|| rank(pa).cmp(&rank(pb)));
        }
        if self.resolutions.is_empty() {
            order = order.then_with(|| pb.resolution.unwrap_or(0).cmp(&pa.resolution.unwrap_or(0)));
        } else {
            // Listed resolutions in the profile's order, then anything else highest first
            let rank = |parsed: &Parsed| {
                parsed
                    .resolution
                    .and_then(|resolution| self.resolutions.iter().position(|listed| *listed == resolution))
            };
            order = order.then_with(|| match (rank(pa), rank(pb)) {
                (None, None) => pb.resolution.unwrap_or(0).cmp(&pa.resolution.unwrap_or(0)),
                (ra, rb) => ra.unwrap_or(usize::MAX).cmp(&rb.unwrap_or(usize::MAX)),
            });
        }
        if !self.preferred_keywords.is_empty() {
            order = order.then_with(|| {
                keyword_hits(&b.stream, &self.preferred_keywords)
                    .cmp(&keyword_hits(&a.stream, &self.preferred_keywords))
            });
        }
        order = order.then_with(|| spaceship(pb.seeders(), pa.seeders()));
        order.then_with(|| {
            if self.prefer_smaller {
                spaceship(
                    pa.size().unwrap_or(i64::MAX as f64),
                    pb.size().unwrap_or(i64::MAX as f64),
                )
            } else {
                spaceship(pb.size().unwrap_or(0.0), pa.size().unwrap_or(0.0))
            }
        })
    }
}

/// PHP's `<=>` on numbers.
fn spaceship(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b).unwrap_or(Ordering::Equal)
}

/// `languageRank()`: the position of the stream's best audio language in the preferred list.
/// An untagged release counts as `original`; a multi-audio one carries the original track too.
pub fn language_rank(stream_languages: &[String], preferred: &[String]) -> Option<usize> {
    let original = stream_languages.is_empty() || stream_languages.iter().any(|language| language == "multi");
    preferred
        .iter()
        .position(|language| stream_languages.contains(language) || (original && language == "original"))
}

/// `keywordHaystack()`: display text plus the release name and bingeGroup.
fn keyword_haystack(stream: &Value) -> String {
    let hints = stream.get("behaviorHints");
    let parts: Vec<&str> = [
        stream.get("name"),
        stream.get("title"),
        stream.get("description"),
        hints.and_then(|hints| hints.get("filename")),
        hints.and_then(|hints| hints.get("bingeGroup")),
    ]
    .into_iter()
    .filter_map(|value| value.and_then(Value::as_str))
    // `array_filter()` drops "" and "0"
    .filter(|value| !value.is_empty() && *value != "0")
    .collect();
    normalize_text(&parts.join(" "))
}

/// Keywords match caselessly as whole words, so "TS" doesn't match inside "DTS".
fn contains_keyword(haystack: &str, keyword: &str) -> bool {
    Pattern::compile(&format!(
        r"/(?<![\p{{L}}\p{{N}}]){}(?![\p{{L}}\p{{N}}])/iu",
        preg_quote(keyword)
    ))
    .is_ok_and(|pattern| pattern.is_match(haystack))
}

fn first_matching_keyword<'a>(stream: &Value, keywords: &'a [String]) -> Option<&'a String> {
    if keywords.is_empty() {
        return None;
    }
    let haystack = keyword_haystack(stream);
    keywords.iter().find(|keyword| contains_keyword(&haystack, keyword))
}

fn keyword_hits(stream: &Value, keywords: &[String]) -> usize {
    let haystack = keyword_haystack(stream);
    keywords
        .iter()
        .filter(|keyword| contains_keyword(&haystack, keyword))
        .count()
}

/// A stream and its qualities.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub parsed: Parsed,
    pub stream: Value,
}

/// `rank()`: the streams the rules allow, best first.
pub fn rank(streams: &[Value], rules: &Rules) -> Vec<Candidate> {
    let mut candidates: Vec<Candidate> = streams
        .iter()
        .filter(|stream| stream.is_object())
        .map(|stream| Candidate {
            parsed: parse(stream),
            stream: stream.clone(),
        })
        .filter(|candidate| !rules.excludes(&candidate.parsed, &candidate.stream))
        .collect();
    // `sortBy([...comparators])`: a stable multi-key sort
    candidates.sort_by(|a, b| rules.compare(a, b));
    candidates
}

/// A stream, its qualities, and why the rules skip it (`None` when they allow it).
#[derive(Debug, Clone, PartialEq)]
pub struct Explained {
    pub candidate: Candidate,
    pub excluded: Option<String>,
}

/// `explain()`: every stream, ranked: the ones the rules allow first (in `rank()` order), then
/// the excluded ones with the reason, for the manual picker and the profile tester.
pub fn explain(streams: &[Value], rules: &Rules) -> Vec<Explained> {
    let mut explained: Vec<Explained> = streams
        .iter()
        .filter(|stream| stream.is_object())
        .map(|stream| {
            let parsed = parse(stream);
            let excluded = rules.exclusion_reason(&parsed, stream);
            Explained {
                candidate: Candidate {
                    parsed,
                    stream: stream.clone(),
                },
                excluded,
            }
        })
        .collect();
    explained.sort_by(|a, b| rules.compare(&a.candidate, &b.candidate));
    let (allowed, excluded): (Vec<_>, Vec<_>) = explained.into_iter().partition(|item| item.excluded.is_none());
    allowed.into_iter().chain(excluded).collect()
}

/// `describe()`: a stream's tags in a line ("2160p · WEB-DL · HDR · HEVC · Audio: en · 12.3 GB").
pub fn describe(parsed: &Parsed) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(resolution) = parsed.resolution.filter(|resolution| *resolution != 0) {
        parts.push(format!("{resolution}p"));
    }
    if let Some(source) = parsed.source {
        parts.push(match source {
            "web-dl" => "WEB-DL".to_owned(),
            "webrip" => "WEBRip".to_owned(),
            "bluray" => "BluRay".to_owned(),
            "hdtv" | "dvd" | "cam" => source.to_uppercase(),
            other => {
                let mut chars = other.chars();
                chars
                    .next()
                    .map(|first| first.to_uppercase().chain(chars).collect())
                    .unwrap_or_default()
            }
        });
    }
    if parsed.dv {
        parts.push("DV".to_owned());
    }
    if parsed.hdr {
        parts.push("HDR".to_owned());
    }
    if let Some(codec) = parsed.codec.filter(|codec| !codec.is_empty()) {
        parts.push(codec.to_uppercase());
    }
    if let Some(audio) = parsed.audio_format.filter(|audio| !audio.is_empty()) {
        parts.push(audio.to_uppercase());
    }
    if let Some(channels) = parsed.audio_channels.filter(|channels| !channels.is_empty()) {
        parts.push(channels.to_owned());
    }
    let languages = if parsed.languages.is_empty() {
        laravel::lang::get!("untagged")
    } else {
        parsed.languages.join(", ")
    };
    parts.push(laravel::lang::get!("Audio: :languages", languages = languages));
    if let Some(size) = parsed.size().filter(|size| *size != 0.0) {
        let gigabytes = (size / 1_073_741_824.0 * 10.0).round() / 10.0;
        parts.push(format!("{} GB", crate::support::numbers::float_to_string(gigabytes)));
    }
    if parsed.cached {
        parts.push(laravel::lang::get!("Cached"));
    }
    if let Some(group) = parsed
        .release_group
        .as_deref()
        .filter(|group| !group.is_empty() && *group != "0")
    {
        parts.push(group.to_owned());
    }
    parts.join(" · ")
}

/// The streams in an AIOStreams `/stream` answer (`$result['streams'] ?? []`).
pub fn streams_of(result: &Value) -> Vec<Value> {
    match result.get("streams") {
        Some(Value::Array(streams)) => streams.clone(),
        Some(Value::Object(streams)) => streams.values().cloned().collect(),
        _ => Vec::new(),
    }
}

/// An empty JSON object, for rules a profile doesn't set.
pub fn no_rules() -> Value {
    Value::Object(Map::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_a_release() {
        let parsed = parse(&json!({
            "name": "[RD+] AIOStreams 4K",
            "description": "Movie.2026.MULTi.VFQ.2160p.BluRay.REMUX.HDR.DV.HEVC.TrueHD.7.1.Atmos-GROUP 🇫🇷\n👤 42 💾 58.3 GB",
            "url": "https://debrid.example.com/dl/abc",
            "behaviorHints": {"filename": "Movie.2026.MULTi.VFQ.2160p.BluRay.REMUX.HDR.DV.HEVC.TrueHD.7.1.Atmos-GROUP.mkv"},
        }));
        assert_eq!(parsed.resolution, Some(2160));
        assert!(parsed.hdr && parsed.dv);
        assert_eq!(parsed.codec, Some("hevc"));
        assert_eq!(parsed.container.as_deref(), Some("mkv"));
        assert_eq!(parsed.audio_channels, Some("7.1"));
        assert_eq!(parsed.audio_format, Some("atmos"));
        assert_eq!(parsed.seeders, json!(42));
        assert_eq!(parsed.size_bytes, json!((58.3_f64 * 1_073_741_824.0) as i64));
        assert_eq!(parsed.source, Some("remux"));
        assert_eq!(parsed.languages, vec!["multi", "fr"]);
        assert_eq!(parsed.release_group.as_deref(), Some("GROUP"));
    }

    #[test]
    fn reads_episode_title_words_as_titles_not_tags() {
        let finnish = parse(&json!({"title": "Show.S02E05.The.Finnish.Line.1080p.WEB-DL-GRP"}));
        assert!(finnish.languages.is_empty());
        assert_eq!(finnish.source, Some("web-dl"));
        let french = parse(&json!({"title": "Show.S01E01.FRENCH.1080p.WEB-DL-GRP"}));
        assert_eq!(french.languages, vec!["fr"]);
        let cam = parse(&json!({"title": "Cam.2018.1080p.WEBRip-GRP"}));
        assert_eq!(cam.source, Some("webrip"));
    }

    #[test]
    fn ranks_cached_then_resolution_then_seeders() {
        let streams = vec![
            json!({"name": "A 720p", "seeders": 900}),
            json!({"name": "B 1080p cached", "seeders": 1}),
            json!({"name": "C 2160p", "seeders": 5}),
            json!({"name": "D 2160p", "seeders": 50}),
        ];
        let names: Vec<String> = rank(&streams, &Rules::normalize(&no_rules()))
            .iter()
            .map(|candidate| candidate.stream["name"].as_str().unwrap_or_default().to_owned())
            .collect();
        assert_eq!(names, vec!["B 1080p cached", "D 2160p", "C 2160p", "A 720p"]);
    }

    // The labels are translated, which needs the application
    #[tokio::test]
    async fn applies_a_profiles_filters_and_preferences() {
        let app = crate::app::configure()
            .replace_env(laravel::config::Env::default())
            .create();
        app.scope(async || {
            let streams = vec![
                json!({"name": "4K HDR", "description": "Movie.2026.2160p.HDR.x265-A"}),
                json!({"name": "1080p", "description": "Movie.2026.1080p.WEB-DL.x264-B"}),
                json!({"name": "720p", "description": "Movie.2026.720p.CAM-C"}),
            ];
            let rules = Rules::normalize(&json!({
                "avoid_hdr": true,
                "excluded_sources": ["cam"],
                "resolutions": ["720", "1080"],
                "prefer_cached": false,
            }));
            // The source is read from the name and filename, not the description, so the CAM stays
            let names: Vec<Value> = rank(&streams, &rules)
                .into_iter()
                .map(|candidate| candidate.stream["name"].clone())
                .collect();
            assert_eq!(names, vec![json!("720p"), json!("1080p")]);

            // Nothing passes: the ordering preferences alone still apply
            let strict = Rules::normalize(&json!({"excluded_keywords": ["Movie"], "resolutions": ["720"]}));
            assert!(rank(&streams, &strict).is_empty());
            let fallback: Vec<Value> = rank(&streams, &strict.ordering_only())
                .into_iter()
                .map(|candidate| candidate.stream["name"].clone())
                .collect();
            assert_eq!(fallback, vec![json!("720p"), json!("4K HDR"), json!("1080p")]);
        })
        .await;
    }

    #[test]
    fn matches_keywords_as_whole_words() {
        let stream = json!({"name": "Movie DTS-HD"});
        assert!(first_matching_keyword(&stream, &["TS".to_owned()]).is_none());
        assert!(first_matching_keyword(&stream, &["dts".to_owned()]).is_some());
        assert_eq!(preg_quote("a.b/c"), r"a\.b\/c");
    }

    #[test]
    fn ranks_languages_with_original_for_untagged_releases() {
        let preferred = vec!["fr".to_owned(), "original".to_owned()];
        assert_eq!(language_rank(&["fr".to_owned()], &preferred), Some(0));
        assert_eq!(language_rank(&[], &preferred), Some(1));
        assert_eq!(language_rank(&["multi".to_owned()], &preferred), Some(1));
        assert_eq!(language_rank(&["de".to_owned()], &preferred), None);
    }
}
