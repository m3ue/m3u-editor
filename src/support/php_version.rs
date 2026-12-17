//! PHP's `version_compare()` without an operator (`ext/standard/versioning.c`, PHP 8.4),
//! ported byte for byte: `-`, `_` and `+` and any other non-alphanumeric byte separate
//! parts, as does a switch between digits and letters; numeric parts compare as numbers of
//! any length, named parts by `dev` < `alpha`/`a` < `beta`/`b` < `RC`/`rc` < `#` < `pl`/`p`
//! (anything else lowest), and a number outranks a name other than `pl`/`p`.

use std::cmp::Ordering;

/// `version_compare($version1, $version2)`.
pub fn version_compare(version1: &str, version2: &str) -> Ordering {
    compare(version1.as_bytes(), version2.as_bytes()).cmp(&0)
}

/// `php_version_compare()`: -1, 0 or 1.
fn compare(original1: &[u8], original2: &[u8]) -> i32 {
    if original1.is_empty() || original2.is_empty() {
        return match (original1.is_empty(), original2.is_empty()) {
            (true, true) => 0,
            (false, _) => 1,
            _ => -1,
        };
    }
    let version1 = canonical_unless_marker(original1);
    let version2 = canonical_unless_marker(original2);
    let byte = |version: &[u8], at: usize| version.get(at).copied().unwrap_or(0);
    let (mut part1, mut part2) = (0, 0);
    // The C loop's `n1`/`n2`: where the current part's dot was, `None` once there was none.
    let (mut dot1, mut dot2) = (Some(0), Some(0));
    let mut result = 0;
    while byte(&version1, part1) != 0 && byte(&version2, part2) != 0 && dot1.is_some() && dot2.is_some() {
        dot1 = next_dot(&version1, part1);
        dot2 = next_dot(&version2, part2);
        let form1 = &version1[part1..dot1.unwrap_or(version1.len())];
        let form2 = &version2[part2..dot2.unwrap_or(version2.len())];
        let numeric1 = form1.first().is_some_and(u8::is_ascii_digit);
        let numeric2 = form2.first().is_some_and(u8::is_ascii_digit);
        result = match (numeric1, numeric2) {
            (true, true) => compare_numbers(form1, form2),
            (false, false) => compare_names(form1, form2),
            (true, false) => compare_names(b"#N#", form2),
            (false, true) => compare_names(form1, b"#N#"),
        };
        if result != 0 {
            break;
        }
        if let Some(dot) = dot1 {
            part1 = dot + 1;
        }
        if let Some(dot) = dot2 {
            part2 = dot + 1;
        }
    }
    if result == 0 {
        if dot1.is_some() {
            let rest = &version1[part1..];
            result = if byte(rest, 0).is_ascii_digit() {
                1
            } else {
                compare(rest, b"#N#")
            };
        } else if dot2.is_some() {
            let rest = &version2[part2..];
            result = if byte(rest, 0).is_ascii_digit() {
                -1
            } else {
                compare(b"#N#", rest)
            };
        }
    }
    result
}

fn next_dot(version: &[u8], from: usize) -> Option<usize> {
    version[from..]
        .iter()
        .position(|&byte| byte == b'.')
        .map(|at| from + at)
}

/// A `#`-led version (the `#N#` stand-in for a number) is taken as it is.
fn canonical_unless_marker(version: &[u8]) -> Vec<u8> {
    if version.first() == Some(&b'#') {
        version.to_vec()
    } else {
        canonicalize(version)
    }
}

/// `php_canonicalize_version()`.
fn canonicalize(version: &[u8]) -> Vec<u8> {
    let Some((&first, rest)) = version.split_first() else {
        return Vec::new();
    };
    let digit = |byte: u8| byte.is_ascii_digit();
    let non_digit = |byte: u8| !byte.is_ascii_digit() && byte != b'.';
    let mut canonical = vec![first];
    let mut previous = first;
    for &byte in rest {
        let after_dot = canonical.last() == Some(&b'.');
        if matches!(byte, b'-' | b'_' | b'+') {
            if !after_dot {
                canonical.push(b'.');
            }
        } else if (non_digit(previous) && digit(byte)) || (digit(previous) && non_digit(byte)) {
            if !after_dot {
                canonical.push(b'.');
            }
            canonical.push(byte);
        } else if !byte.is_ascii_alphanumeric() {
            if !after_dot {
                canonical.push(b'.');
            }
        } else {
            canonical.push(byte);
        }
        previous = byte;
    }
    if canonical.last() == Some(&b'.') {
        canonical.pop();
    }
    canonical
}

/// `compare_special_version_forms()`: by the first special form each starts with.
fn compare_names(form1: &[u8], form2: &[u8]) -> i32 {
    const FORMS: [(&[u8], i32); 10] = [
        (b"dev", 0),
        (b"alpha", 1),
        (b"a", 1),
        (b"beta", 2),
        (b"b", 2),
        (b"RC", 3),
        (b"rc", 3),
        (b"#", 4),
        (b"pl", 5),
        (b"p", 5),
    ];
    let order = |form: &[u8]| {
        FORMS
            .iter()
            .find(|(name, _)| form.starts_with(name))
            .map_or(-1, |&(_, order)| order)
    };
    (order(form1) - order(form2)).signum()
}

/// `compare_numeric_version_forms()`: leading zeros dropped, then the longer digit run is
/// larger, else the bytes decide.
fn compare_numbers(number1: &[u8], number2: &[u8]) -> i32 {
    fn digits(number: &[u8]) -> &[u8] {
        let number = &number[number.iter().take_while(|&&byte| byte == b'0').count()..];
        &number[..number.iter().take_while(|byte| byte.is_ascii_digit()).count()]
    }
    let (digits1, digits2) = (digits(number1), digits(number2));
    match digits1.len().cmp(&digits2.len()).then_with(|| digits1.cmp(digits2)) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each pair's `version_compare()` as PHP 8.4 answers it.
    #[test]
    fn matches_php() {
        let cases: [(&str, &str, i32); 24] = [
            ("1.1.2", "1.1.2", 0),
            ("1.1.10", "1.1.2", 1),
            ("1.1", "1.1.2", -1),
            ("1.1.2.0", "1.1.2", 1),
            ("1.1.2-beta", "1.1.2", -1),
            ("1.1.2-beta", "1.1.2-alpha", 1),
            ("1.1.2rc1", "1.1.2", -1),
            ("1.1.2+45", "1.1.2", 1),
            ("1.1.2-dev", "1.1.2", -1),
            ("1.2", "1.1.9", 1),
            ("2", "1.1.2", 1),
            ("", "1.1.2", -1),
            ("v1.2.0", "1.1.2", -1),
            ("1.1.2pl1", "1.1.2", 1),
            ("1.1.2 (45)", "1.1.2", -1),
            ("1.10.0", "1.9.9", 1),
            ("1.1.2.foo", "1.1.2", -1),
            ("1.1.2_1", "1.1.2", 1),
            ("1..2", "1.1.2", 1),
            ("1.1.2#", "1.1.2", 0),
            ("abc", "1.1.2", -1),
            ("1.1.2-RC", "1.1.2-rc", 0),
            ("01.01.02", "1.1.2", 0),
            (".1", "1.1.2", -1),
        ];
        for (version1, version2, expected) in cases {
            assert_eq!(
                version_compare(version1, version2),
                expected.cmp(&0),
                "version_compare({version1:?}, {version2:?})"
            );
        }
    }
}
