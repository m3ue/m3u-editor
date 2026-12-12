//! Ports of `App\Support\EpgProgrammeNormalizer` (titles and descriptions) and
//! `App\Support\EpisodeNumberParser::fromProgramme()`. PHP patterns without `/u` are ASCII
//! only, so they spell out `[0-9]`, `[Ss]` and PCRE's ASCII whitespace instead of relying on
//! Rust's Unicode-aware `\d`, `\s` and case folding.

use std::sync::LazyLock;

use crate::support::pcre::Pattern;
use crate::support::strings;
use regex::Regex;

/// One `<episode-num>` from the stored programme.
pub struct EpisodeNum<'a> {
    pub system: Option<&'a str>,
    pub value: &'a str,
}

const SEASON_EPISODE_LIMIT: i64 = 32767;

static SUPERSCRIPTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\x{02B0}-\x{02FF}\x{1D00}-\x{1DBF}]+").unwrap());
// `/\s+/u`: PHP's UTF mode makes \s Unicode-aware, like Rust's
static UNICODE_WHITESPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
static DESCRIPTION_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[ \t\n\x0B\x0C\r]*[Ss]([0-9]{1,4})[ \t\n\x0B\x0C\r]?[Ee]([0-9]{1,6})(?:[ \t\n\x0B\x0C\r]+|$)")
        .unwrap()
});
pub(crate) static ONSCREEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[Ss]([0-9]+)[Ee]([0-9]+)").unwrap());
static NS_SEGMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[ \t\n\x0B\x0C\r]*([0-9]*)(?:[ \t\n\x0B\x0C\r]*/[ \t\n\x0B\x0C\r]*[0-9]+)?[ \t\n\x0B\x0C\r]*$")
        .unwrap()
});

/// `EpgProgrammeNormalizer::normalizeTitle()`: the title without superscript markers, and
/// whether a ᴺᵉʷ or ᴸ (live) marker flagged it as new.
pub fn normalize_title(title: &str) -> (String, bool) {
    let title = strings::trim(title);
    if title.is_empty() {
        return (String::new(), false);
    }

    let is_new = title.contains("ᴺᵉʷ") || title.contains('\u{1D38}');
    (clean_for_search(title), is_new)
}

/// `EpgProgrammeNormalizer::cleanForSearch()`
pub(crate) fn clean_for_search(title: &str) -> String {
    let title = strings::trim(title);
    if title.is_empty() {
        return String::new();
    }

    let cleaned = SUPERSCRIPTS.replace_all(title, " ");
    strings::trim(&UNICODE_WHITESPACE.replace_all(&cleaned, " ")).to_string()
}

pub struct DescriptionPrefix {
    pub season: i64,
    pub episode: i64,
    pub subtitle: Option<String>,
    pub description: Option<String>,
}

/// `EpgProgrammeNormalizer::extractSeasonEpisodeFromDescription()`, for a description that
/// starts with "S## E###"; `None` when it doesn't (the description stays unchanged).
pub fn description_prefix(description: &str) -> Option<DescriptionPrefix> {
    let captures = DESCRIPTION_PREFIX.captures(description)?;
    let remainder = description[captures.get(0)?.end()..].trim_start_matches([' ', '\t', '\n', '\r', '\0', '\x0B']);

    let (subtitle, description) = match remainder.split_once('\n') {
        Some((head, tail)) => {
            let (head, tail) = (strings::trim(head), strings::trim(tail));
            (
                (!head.is_empty()).then(|| head.to_string()),
                (!tail.is_empty()).then(|| tail.to_string()),
            )
        }
        None => (None, (!remainder.is_empty()).then(|| remainder.to_string())),
    };

    Some(DescriptionPrefix {
        season: capped(&captures[1], 0),
        episode: capped(&captures[2], 0),
        subtitle,
        description,
    })
}

/// `EpisodeNumberParser::fromProgramme()`: explicit xmltv_ns (0-indexed), then explicit
/// onscreen, then a guess from the raw `episode_num`.
pub fn season_episode(episode_nums: &[EpisodeNum<'_>], episode_num: &str) -> (Option<i64>, Option<i64>) {
    let system = |number: &EpisodeNum<'_>| number.system.unwrap_or("").to_ascii_lowercase();

    for number in episode_nums.iter().filter(|number| system(number) == "xmltv_ns") {
        // The first valid entry wins, even when both of its numbers are blank
        if let Some(parsed) = xmltv_ns(strings::trim(number.value)) {
            if parsed != (None, None) {
                return parsed;
            }
            break;
        }
    }

    for number in episode_nums.iter().filter(|number| system(number) == "onscreen") {
        if let Some(captures) = ONSCREEN.captures(number.value) {
            return (Some(capped(&captures[1], 0)), Some(capped(&captures[2], 0)));
        }
    }

    from_raw(episode_num)
}

/// `EpisodeNumberParser::fromDescription()`: a leading "S01 E06 Title", "1x06 Title",
/// "Season 1 Episode 6 Title" or "Episode 6 Title" in a description, as the season, the
/// episode and a title that doesn't read as the synopsis going on.
pub fn from_description(description: &str) -> (Option<i64>, Option<i64>, Option<String>) {
    static PATTERNS: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
        [
            r"/^S(?<s>\d{1,3})\s*E(?<e>\d{1,3})\b\s*[:.\-\x{2013}\x{2014}]?\s*(?<title>[^\r\n.\x{2013}\x{2014}]*)/iu",
            r"/^(?<s>\d{1,3})x(?<e>\d{1,3})\b\s*[:.\-\x{2013}\x{2014}]?\s*(?<title>[^\r\n.\x{2013}\x{2014}]*)/iu",
            r"/^Season\s+(?<s>\d{1,3})\s*[,:]?\s+Episode\s+(?<e>\d{1,3})\b\s*[:.\-\x{2013}\x{2014}]?\s*(?<title>[^\r\n.\x{2013}\x{2014}]*)/iu",
            r"/^Ep(?:isode)?\.?\s+(?<e>\d{1,3})\b\s*[:.\-\x{2013}\x{2014}]?\s*(?<title>[^\r\n.\x{2013}\x{2014}]*)/iu",
        ]
        .into_iter()
        .map(|pattern| Pattern::compile(pattern).expect("valid pattern"))
        .collect()
    });
    let description = description.trim_start_matches([' ', '\t', '\n', '\r', '\0', '\x0B']);
    if description.is_empty() {
        return (None, None, None);
    }
    for pattern in PATTERNS.iter() {
        if let Some(captures) = pattern.captures(description) {
            let number = |name: &str| {
                captures
                    .get(name)
                    .filter(|digits| !digits.is_empty())
                    // PCRE's Unicode \d also takes other scripts' digits, where PHP's (int) stops
                    .map(|digits| {
                        let leading = &digits[..digits
                            .find(|digit: char| !digit.is_ascii_digit())
                            .unwrap_or(digits.len())];
                        if leading.is_empty() { 0 } else { capped(leading, 0) }
                    })
            };
            let title = captures.get("title").map(|title| strings::trim(title).to_string());
            return (number("s"), number("e"), title.and_then(episode_title));
        }
    }
    (None, None, None)
}

/// `sanitiseEpisodeTitle()`: 2 to 120 characters, not starting lowercase unless with a digit,
/// quote or parenthesis.
fn episode_title(title: String) -> Option<String> {
    let length = title.chars().count();
    if !(2..=120).contains(&length) {
        return None;
    }
    let first: String = title.chars().take(1).collect();
    if first.to_lowercase() == first
        && !first.starts_with(|first: char| first.is_ascii_digit() || "\"'(".contains(first))
    {
        return None;
    }
    Some(title)
}

/// `EpisodeNumberParser::fromRaw()`
pub(crate) fn from_raw(raw: &str) -> (Option<i64>, Option<i64>) {
    let raw = strings::trim(raw);
    if raw.is_empty() {
        return (None, None);
    }
    if let Some(captures) = ONSCREEN.captures(raw) {
        return (Some(capped(&captures[1], 0)), Some(capped(&captures[2], 0)));
    }

    xmltv_ns(raw).unwrap_or((None, None))
}

/// Strict xmltv_ns "S.E[.P]", each part empty or a number with an optional "/total".
/// `None` when the value isn't in that shape.
pub(crate) fn xmltv_ns(value: &str) -> Option<(Option<i64>, Option<i64>)> {
    if !value.contains('.') {
        return None;
    }

    let parts: Vec<&str> = value.split('.').collect();
    let season = NS_SEGMENT.captures(parts[0])?;
    let episode = NS_SEGMENT.captures(parts[1])?;
    if parts.len() > 2 && !NS_SEGMENT.is_match(parts[2]) {
        return None;
    }

    let number = |digits: &str| (!digits.is_empty()).then(|| capped(digits, 1));
    Some((number(&season[1]), number(&episode[1])))
}

/// `min(32767, (int) $digits + $offset)`, saturating like PHP's int cast.
fn capped(digits: &str, offset: i64) -> i64 {
    digits
        .parse::<i64>()
        .unwrap_or(i64::MAX)
        .saturating_add(offset)
        .min(SEASON_EPISODE_LIMIT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ns(value: &str) -> EpisodeNum<'_> {
        EpisodeNum {
            system: Some("xmltv_ns"),
            value,
        }
    }

    #[test]
    fn strips_title_markers() {
        assert_eq!(
            normalize_title("  Jimmy Kimmel Live!  ᴺᵉʷ "),
            ("Jimmy Kimmel Live!".into(), true)
        );
        assert_eq!(normalize_title("Match ᴸᴵᵛᴱ ᴴᴰ"), ("Match".into(), true));
        assert_eq!(
            normalize_title("News\u{00A0}\u{2003}Hour ᴴᴰ"),
            ("News Hour".into(), false)
        );
        assert_eq!(normalize_title("ᴴᴰ"), (String::new(), false));
        assert_eq!(normalize_title("   "), (String::new(), false));
    }

    #[test]
    fn extracts_description_prefixes() {
        let prefix = description_prefix("S24 E110 Goldie Hawn\nActual description here.").unwrap();
        assert_eq!((prefix.season, prefix.episode), (24, 110));
        assert_eq!(prefix.subtitle.as_deref(), Some("Goldie Hawn"));
        assert_eq!(prefix.description.as_deref(), Some("Actual description here."));

        let prefix = description_prefix("s1e3 Synopsis only").unwrap();
        assert_eq!((prefix.season, prefix.episode, prefix.subtitle), (1, 3, None));
        assert_eq!(prefix.description.as_deref(), Some("Synopsis only"));

        assert!(description_prefix("S1E3").unwrap().description.is_none());
        assert!(description_prefix("S12345E1 too many digits").is_none());
        assert!(description_prefix("The S1E3 mid-sentence").is_none());
        assert!(description_prefix("S1E3x no space").is_none());
    }

    #[test]
    fn parses_season_and_episode_by_priority() {
        assert_eq!(season_episode(&[ns("1.2.")], ""), (Some(2), Some(3)));
        assert_eq!(season_episode(&[ns(" 0 / 4 . 9 / 10 . 0/1 ")], ""), (Some(1), Some(10)));
        // dd_progid-style values mistagged as xmltv_ns are skipped, then onscreen is used
        let numbers = [
            ns("EP012345.0001"),
            EpisodeNum {
                system: Some("onscreen"),
                value: "S02E05",
            },
        ];
        assert_eq!(season_episode(&numbers, ""), (Some(2), Some(5)));
        // The first valid xmltv_ns entry wins even when blank, so the raw guess runs
        assert_eq!(season_episode(&[ns("..")], "S03E04"), (Some(3), Some(4)));
        assert_eq!(season_episode(&[], "2.0."), (Some(3), Some(1)));
        assert_eq!(season_episode(&[], "EP012345.0001"), (None, None));
        assert_eq!(season_episode(&[], "S99999999999999999999E1"), (Some(32767), Some(1)));
    }
}
