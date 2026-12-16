//! Strings as the editor's PHP handles them: `trim()`'s character set, PHP falsiness,
//! `str_ireplace()`, `Str::limit()` (measured with mbstring's display widths), `Str::slug()` and `Str::orderedUuid()`.

/// PHP's default `trim()` character set: space, `\t`, `\n`, `\r`, `\0` and `\x0B`.
pub fn trim(value: &str) -> &str {
    value.trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
}

/// PHP truthiness of a string: `""` and `"0"` are false.
pub fn falsy(value: &str) -> bool {
    value.is_empty() || value == "0"
}

/// `strip_tags($value)`: PHP's tag-stripping state machine without allowed tags. A `<`
/// followed by whitespace is text; inside a tag, quoted `>`s and nested `<...>`s don't end it;
/// `<!-- ... -->` comments, `<!...>` declarations and `<? ... ?>` blocks are dropped whole.
pub fn strip_tags(value: &str) -> String {
    #[derive(PartialEq)]
    enum State {
        Text,
        Tag,
        Processing,
        Declaration,
        Comment,
    }

    let chars: Vec<char> = value.chars().collect();
    let mut result = String::with_capacity(value.len());
    let mut state = State::Text;
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let previous = |at: usize, back: usize| at.checked_sub(back).map(|at| chars[at]);

    for (at, &character) in chars.iter().enumerate() {
        match state {
            State::Text => {
                if character == '<' && !chars.get(at + 1).is_some_and(|next| next.is_ascii_whitespace()) {
                    state = State::Tag;
                } else {
                    result.push(character);
                }
            }
            State::Tag => match character {
                '<' if quote.is_none() && !chars.get(at + 1).is_some_and(|next| next.is_ascii_whitespace()) => {
                    depth += 1
                }
                '>' if depth > 0 => depth -= 1,
                '>' if quote.is_none() => state = State::Text,
                '"' | '\'' if quote.is_none_or(|open| open == character) => {
                    quote = if quote.is_some() { None } else { Some(character) }
                }
                '!' if previous(at, 1) == Some('<') => state = State::Declaration,
                '?' if previous(at, 1) == Some('<') => state = State::Processing,
                _ => {}
            },
            State::Processing => {
                if character == '>' && previous(at, 1) == Some('?') {
                    state = State::Text;
                    quote = None;
                }
            }
            State::Declaration => match character {
                '-' if previous(at, 1) == Some('-') && previous(at, 2) == Some('!') => state = State::Comment,
                '>' if depth > 0 => depth -= 1,
                '>' => {
                    state = State::Text;
                    quote = None;
                }
                _ => {}
            },
            State::Comment => {
                if character == '>' && previous(at, 1) == Some('-') && previous(at, 2) == Some('-') {
                    state = State::Text;
                }
            }
        }
    }
    result
}

/// `Str::headline()` for a snake, kebab or spaced value: its words capitalized.
pub fn headline(value: &str) -> String {
    value
        .split(['_', '-', ' '])
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut characters = word.chars();
            characters
                .next()
                .map(|first| first.to_uppercase().chain(characters).collect::<String>())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `$value ?: ''` for a string that may be falsy.
pub fn or_empty(value: &str) -> &str {
    if falsy(value) { "" } else { value }
}

/// `str_ireplace($find, $replace, $subject)`: ASCII-only case folding, left to right.
pub fn str_ireplace(find: &str, replace: &str, subject: &str) -> String {
    if find.is_empty() {
        return subject.to_string();
    }
    let haystack = subject.to_ascii_lowercase();
    let needle = find.to_ascii_lowercase();
    let mut result = String::with_capacity(subject.len());
    let mut last = 0;
    for (at, _) in haystack.match_indices(&needle) {
        result.push_str(&subject[last..at]);
        result.push_str(replace);
        last = at + find.len();
    }
    result.push_str(&subject[last..]);
    result
}

/// The code points `mb_strwidth()` counts as two columns (East Asian Wide and Fullwidth), as
/// PHP 8.4's mbstring table has them (generated from `mb_strwidth()` over every code point).
const WIDE: &[(u32, u32)] = &[
    (0x1100, 0x115F),
    (0x231A, 0x231B),
    (0x2329, 0x232A),
    (0x23E9, 0x23EC),
    (0x23F0, 0x23F0),
    (0x23F3, 0x23F3),
    (0x25FD, 0x25FE),
    (0x2614, 0x2615),
    (0x2630, 0x2637),
    (0x2648, 0x2653),
    (0x267F, 0x267F),
    (0x268A, 0x268F),
    (0x2693, 0x2693),
    (0x26A1, 0x26A1),
    (0x26AA, 0x26AB),
    (0x26BD, 0x26BE),
    (0x26C4, 0x26C5),
    (0x26CE, 0x26CE),
    (0x26D4, 0x26D4),
    (0x26EA, 0x26EA),
    (0x26F2, 0x26F3),
    (0x26F5, 0x26F5),
    (0x26FA, 0x26FA),
    (0x26FD, 0x26FD),
    (0x2705, 0x2705),
    (0x270A, 0x270B),
    (0x2728, 0x2728),
    (0x274C, 0x274C),
    (0x274E, 0x274E),
    (0x2753, 0x2755),
    (0x2757, 0x2757),
    (0x2795, 0x2797),
    (0x27B0, 0x27B0),
    (0x27BF, 0x27BF),
    (0x2B1B, 0x2B1C),
    (0x2B50, 0x2B50),
    (0x2B55, 0x2B55),
    (0x2E80, 0x2E99),
    (0x2E9B, 0x2EF3),
    (0x2F00, 0x2FD5),
    (0x2FF0, 0x303E),
    (0x3041, 0x3096),
    (0x3099, 0x30FF),
    (0x3105, 0x312F),
    (0x3131, 0x318E),
    (0x3190, 0x31E5),
    (0x31EF, 0x321E),
    (0x3220, 0x3247),
    (0x3250, 0xA48C),
    (0xA490, 0xA4C6),
    (0xA960, 0xA97C),
    (0xAC00, 0xD7A3),
    (0xF900, 0xFAFF),
    (0xFE10, 0xFE19),
    (0xFE30, 0xFE52),
    (0xFE54, 0xFE66),
    (0xFE68, 0xFE6B),
    (0xFF01, 0xFF60),
    (0xFFE0, 0xFFE6),
    (0x16FE0, 0x16FE4),
    (0x16FF0, 0x16FF1),
    (0x17000, 0x187F7),
    (0x18800, 0x18CD5),
    (0x18CFF, 0x18D08),
    (0x1AFF0, 0x1AFF3),
    (0x1AFF5, 0x1AFFB),
    (0x1AFFD, 0x1AFFE),
    (0x1B000, 0x1B122),
    (0x1B132, 0x1B132),
    (0x1B150, 0x1B152),
    (0x1B155, 0x1B155),
    (0x1B164, 0x1B167),
    (0x1B170, 0x1B2FB),
    (0x1D300, 0x1D356),
    (0x1D360, 0x1D376),
    (0x1F004, 0x1F004),
    (0x1F0CF, 0x1F0CF),
    (0x1F18E, 0x1F18E),
    (0x1F191, 0x1F19A),
    (0x1F200, 0x1F202),
    (0x1F210, 0x1F23B),
    (0x1F240, 0x1F248),
    (0x1F250, 0x1F251),
    (0x1F260, 0x1F265),
    (0x1F300, 0x1F320),
    (0x1F32D, 0x1F335),
    (0x1F337, 0x1F37C),
    (0x1F37E, 0x1F393),
    (0x1F3A0, 0x1F3CA),
    (0x1F3CF, 0x1F3D3),
    (0x1F3E0, 0x1F3F0),
    (0x1F3F4, 0x1F3F4),
    (0x1F3F8, 0x1F43E),
    (0x1F440, 0x1F440),
    (0x1F442, 0x1F4FC),
    (0x1F4FF, 0x1F53D),
    (0x1F54B, 0x1F54E),
    (0x1F550, 0x1F567),
    (0x1F57A, 0x1F57A),
    (0x1F595, 0x1F596),
    (0x1F5A4, 0x1F5A4),
    (0x1F5FB, 0x1F64F),
    (0x1F680, 0x1F6C5),
    (0x1F6CC, 0x1F6CC),
    (0x1F6D0, 0x1F6D2),
    (0x1F6D5, 0x1F6D7),
    (0x1F6DC, 0x1F6DF),
    (0x1F6EB, 0x1F6EC),
    (0x1F6F4, 0x1F6FC),
    (0x1F7E0, 0x1F7EB),
    (0x1F7F0, 0x1F7F0),
    (0x1F90C, 0x1F93A),
    (0x1F93C, 0x1F945),
    (0x1F947, 0x1F9FF),
    (0x1FA70, 0x1FA7C),
    (0x1FA80, 0x1FA89),
    (0x1FA8F, 0x1FAC6),
    (0x1FACE, 0x1FADC),
    (0x1FADF, 0x1FAE9),
    (0x1FAF0, 0x1FAF8),
    (0x20000, 0x2FFFD),
    (0x30000, 0x3FFFD),
];

/// `mb_strwidth()` of one character.
fn char_width(character: char) -> usize {
    let code = character as u32;
    let wide = WIDE
        .binary_search_by(|&(start, end)| {
            if end < code {
                std::cmp::Ordering::Less
            } else if start > code {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok();
    if wide { 2 } else { 1 }
}

/// `Str::limit($value, $limit, '')`: the value when its `mb_strwidth()` fits, otherwise the
/// longest prefix that fits (`mb_strimwidth()`), right-trimmed.
pub fn str_limit(value: &str, limit: usize) -> String {
    if value.chars().map(char_width).sum::<usize>() <= limit {
        return value.to_string();
    }
    let mut width = 0;
    let mut end = 0;
    for (at, character) in value.char_indices() {
        width += char_width(character);
        if width > limit {
            break;
        }
        end = at + character.len_utf8();
    }
    value[..end]
        .trim_end_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
        .to_string()
}

/// `Str::slug($title)`: ASCII, lowercase, words joined by `-`. Laravel transliterates with
/// voku's tables; this decomposes accented letters and drops what isn't ASCII, which agrees
/// for Latin text.
pub fn slug(title: &str) -> String {
    use unicode_normalization::UnicodeNormalization;

    let ascii: String = title.nfkd().filter(char::is_ascii).collect();
    let mut slug = String::with_capacity(ascii.len());
    let mut separator = false;
    for character in ascii.replace('_', "-").replace('@', "-at-").to_lowercase().chars() {
        if character.is_ascii_alphanumeric() {
            if separator && !slug.is_empty() {
                slug.push('-');
            }
            separator = false;
            slug.push(character);
        } else if character == '-' || character.is_ascii_whitespace() || character == '\x0B' {
            separator = true;
        }
    }
    slug
}

/// PHP's `strtr($text, $pairs)`: at each position the longest matching key is replaced, and
/// replaced text is never scanned again. Empty keys are ignored.
pub fn strtr(text: &str, pairs: &[(String, String)]) -> String {
    let mut pairs: Vec<&(String, String)> = pairs.iter().filter(|(key, _)| !key.is_empty()).collect();
    pairs.sort_by_key(|pair| std::cmp::Reverse(pair.0.len()));
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    'outer: while !rest.is_empty() {
        for (key, value) in &pairs {
            if let Some(after) = rest.strip_prefix(key.as_str()) {
                out.push_str(value);
                rest = after;
                continue 'outer;
            }
        }
        let mut chars = rest.chars();
        if let Some(next) = chars.next() {
            out.push(next);
        }
        rest = chars.as_str();
    }
    out
}

/// `Str::orderedUuid()`: a time-ordered UUID (the first 48 bits are the milliseconds).
pub fn ordered_uuid(at: laravel::time::Timestamp) -> String {
    let millis = at.as_millisecond() as u64;
    let random = &laravel::str::uuid().into_bytes()[..10];
    let hex: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let time = format!("{:012x}", millis & 0xFFFF_FFFF_FFFF);
    format!(
        "{}-{}-4{}-{}{}-{}",
        &time[..8],
        &time[8..12],
        &hex[..3],
        ["8", "9", "a", "b"][(random[2] & 3) as usize],
        &hex[3..6],
        &hex[6..18]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_tags_follows_php() {
        // Each expected value is PHP 8.4's strip_tags() of the input
        let cases = [
            ("<p>Maze <i>summary</i> &amp; more</p>", "Maze summary &amp; more"),
            ("a < b and c > d", "a < b and c > d"),
            ("x<br/>y", "xy"),
            ("<a href=\"x>y\">link</a>", "link"),
            ("before<!-- a > b -->after", "beforeafter"),
            ("<!DOCTYPE html>doc", "doc"),
            ("<?php echo 1; ?>code", "code"),
            ("<b>bold <i>nested</b> tail", "bold nested tail"),
            ("unterminated <b", "unterminated "),
            ("1 <2 and <3", "1 "),
            ("<a title='it>s'>q</a>", "q"),
            ("<<b>>x", "x"),
            ("tab<\tb>", "tab<\tb>"),
        ];
        for (input, expected) in cases {
            assert_eq!(strip_tags(input), expected, "{input}");
        }
    }

    #[test]
    fn str_limit_measures_width_like_mbstring() {
        assert_eq!(str_limit("abc", 3), "abc");
        assert_eq!(str_limit("abcd", 3), "abc");
        // Wide characters count two columns, and a trailing space is trimmed
        assert_eq!(str_limit("日本語テレビ", 5), "日本");
        assert_eq!(str_limit("ab cd", 3), "ab");
        assert_eq!(str_limit("✓✓✓", 2), "✓✓");
    }

    #[test]
    fn replaces_case_insensitively_like_php() {
        assert_eq!(
            str_ireplace("HTTP://", "https://", "http://a/HTTP://b"),
            "https://a/https://b"
        );
        assert_eq!(str_ireplace("É", "x", "éÉ"), "éx");
    }

    #[test]
    fn slugs_like_laravel() {
        assert_eq!(slug("  My Playlist_2 (HD) @ Home! "), "my-playlist-2-hd-at-home");
        assert_eq!(slug("Télé--Québec"), "tele-quebec");
        assert_eq!(slug("a.b"), "ab");
    }

    #[test]
    fn ordered_uuids_look_like_uuids() {
        let uuid = ordered_uuid("2026-12-04T12:00:00Z".parse().unwrap());
        assert_eq!(uuid.len(), 36);
        assert_eq!(&uuid[14..15], "4");
        assert!(uuid.starts_with("01a240ec-f200-4"));
    }
}
