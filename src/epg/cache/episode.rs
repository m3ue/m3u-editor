//! `App\Services\EpisodeNumberNormalizer::normalize()` for one `<episode-num>`.

use crate::support::strings;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EpisodeNumber {
    pub system: Option<String>,
    pub value: String,
}

pub fn normalize(system: Option<&str>, value: &str) -> Option<EpisodeNumber> {
    let value = strings::trim(value);
    if value.is_empty() || (system == Some("xmltv_ns") && !is_valid_xmltv_namespace(value)) {
        return None;
    }

    Some(EpisodeNumber {
        system: system.map(str::to_string),
        value: value.to_string(),
    })
}

/// `^(?:\d+(?:/0*[1-9]\d*)?)?\.(...)?\.(...)?$` after removing whitespace, and not just `..`.
fn is_valid_xmltv_namespace(value: &str) -> bool {
    let compact: String = value
        .chars()
        .filter(|ch| !matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0B' | '\x0C'))
        .collect();
    let parts: Vec<&str> = compact.split('.').collect();

    compact != ".." && parts.len() == 3 && parts.iter().all(|part| is_valid_part(part))
}

/// Empty, or `\d+` optionally followed by `/` and a total with a nonzero leading digit.
fn is_valid_part(part: &str) -> bool {
    if part.is_empty() {
        return true;
    }

    let (number, total) = match part.split_once('/') {
        Some((number, total)) => (number, Some(total)),
        None => (part, None),
    };
    let is_digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());

    is_digits(number)
        && total.is_none_or(|total| is_digits(total) && total.trim_start_matches('0').starts_with(|ch: char| ch != '0'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_valid_xmltv_ns_and_other_systems() {
        assert!(normalize(Some("xmltv_ns"), " 1 . 2 . 0/1 ").is_some());
        assert!(normalize(Some("xmltv_ns"), "0.4/10.").is_some());
        assert!(normalize(Some("xmltv_ns"), ".1.").is_some());
        assert_eq!(
            normalize(Some("onscreen"), " S01E02 "),
            Some(EpisodeNumber {
                system: Some("onscreen".into()),
                value: "S01E02".into()
            })
        );
        assert_eq!(normalize(None, "E5").unwrap().system, None);
    }

    #[test]
    fn drops_empty_and_invalid_xmltv_ns() {
        assert!(normalize(Some("xmltv_ns"), "..").is_none());
        assert!(normalize(Some("xmltv_ns"), " . . ").is_none());
        assert!(normalize(Some("xmltv_ns"), "1.2").is_none());
        assert!(normalize(Some("xmltv_ns"), "1.2/0.3").is_none());
        assert!(normalize(Some("xmltv_ns"), "1.2/00.3").is_none());
        assert!(normalize(Some("xmltv_ns"), "a.b.c").is_none());
        assert!(normalize(Some("onscreen"), "   ").is_none());
    }
}
