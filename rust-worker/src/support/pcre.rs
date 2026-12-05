//! PHP's `preg_match()` / `preg_replace()` on user-supplied patterns, through PCRE2 like PHP,
//! so a rule behaves the same in both workers (look-arounds, back-references and all).
//!
//! The editor wraps user input as `'/'.str_replace('/', '\/', $input).'/'.$flags`; this
//! parses that string the way PHP does, including a pattern that ends early on an
//! already-escaped `\/` and turns the rest into (usually unknown) modifiers.

use pcre2::bytes::{Regex, RegexBuilder};

/// A compiled PHP pattern string like `/abc/ui`.
pub struct Pattern(Regex);

impl Pattern {
    /// Wrap user input the way the editor does: `/` escaped, then `/…/{flags}`.
    pub fn from_user_input(input: &str, flags: &str) -> Result<Self, String> {
        Self::compile(&format!("/{}/{flags}", input.replace('/', "\\/")))
    }

    /// Compile a delimited PHP pattern. The error is the warning PHP would raise.
    pub fn compile(pattern: &str) -> Result<Self, String> {
        let bytes = pattern.as_bytes();
        let delimiter = *bytes.first().ok_or("preg_match(): Empty regular expression")?;

        // Bracket-style delimiters close with their pair and may nest, as in PHP
        let closing = match delimiter {
            b'(' => b')',
            b'[' => b']',
            b'{' => b'}',
            b'<' => b'>',
            other => other,
        };
        let mut end = None;
        let mut depth = 1;
        let mut index = 1;
        while index < bytes.len() {
            match bytes[index] {
                b'\\' if index + 1 < bytes.len() => index += 2,
                byte if byte == closing && closing != delimiter && depth > 1 => {
                    depth -= 1;
                    index += 1;
                }
                byte if byte == closing => {
                    end = Some(index);
                    break;
                }
                byte if byte == delimiter && closing != delimiter => {
                    depth += 1;
                    index += 1;
                }
                _ => index += 1,
            }
        }
        let end = end.ok_or_else(|| format!("No ending delimiter '{}' found", closing as char))?;

        let mut builder = RegexBuilder::new();
        builder.jit_if_available(true);
        for modifier in pattern[end + 1..].chars() {
            match modifier {
                'i' => {
                    builder.caseless(true);
                }
                'm' => {
                    builder.multi_line(true);
                }
                's' => {
                    builder.dotall(true);
                }
                'x' => {
                    builder.extended(true);
                }
                'u' => {
                    builder.utf(true).ucp(true);
                }
                ' ' | '\n' | '\r' => {}
                other => return Err(format!("Unknown modifier '{other}'")),
            }
        }

        builder
            .build(&pattern[1..end])
            .map(Pattern)
            .map_err(|error| format!("Compilation failed: {error}"))
    }

    /// The compiled PCRE2 regex, for byte offsets and matches from a starting offset.
    pub fn regex(&self) -> &Regex {
        &self.0
    }

    /// `preg_match()`: whether the pattern matches anywhere in `subject`.
    pub fn is_match(&self, subject: &str) -> bool {
        self.0.is_match(subject.as_bytes()).unwrap_or(false)
    }

    /// `preg_match($pattern, $subject, $matches)` then `$matches[1]`: the first group of the
    /// first match, when it took part.
    pub fn first_group(&self, subject: &str) -> Option<String> {
        let captures = self.0.captures(subject.as_bytes()).ok()??;
        captures
            .get(1)
            .map(|group| String::from_utf8_lossy(group.as_bytes()).into_owned())
    }

    /// `preg_match($pattern, $subject, $matches)`: the named groups that took part in the
    /// first match, or `None` when it doesn't match.
    pub fn captures(&self, subject: &str) -> Option<std::collections::HashMap<String, String>> {
        let captures = self.0.captures(subject.as_bytes()).ok()??;
        Some(
            self.0
                .capture_names()
                .iter()
                .enumerate()
                .filter_map(|(index, name)| {
                    let name = name.as_ref()?;
                    let matched = captures.get(index)?;
                    Some((name.clone(), String::from_utf8_lossy(matched.as_bytes()).into_owned()))
                })
                .collect(),
        )
    }

    /// `preg_match($pattern, $subject, $matches)`'s numbered groups (the whole match first; a
    /// group that didn't take part is empty), or `None` when it doesn't match.
    pub fn groups(&self, subject: &str) -> Option<Vec<String>> {
        let captures = self.0.captures(subject.as_bytes()).ok()??;
        Some(
            (0..captures.len())
                .map(|index| {
                    captures
                        .get(index)
                        .map(|matched| String::from_utf8_lossy(matched.as_bytes()).into_owned())
                        .unwrap_or_default()
                })
                .collect(),
        )
    }

    /// `preg_replace()` with PHP's replacement syntax (`\1`, `$1`, `${1}`; missing groups are
    /// empty). `None` when matching fails, as `preg_replace()` returns `null`.
    pub fn replace_all(&self, subject: &str, replacement: &str) -> Option<String> {
        let haystack = subject.as_bytes();
        let mut result = Vec::with_capacity(haystack.len());
        let mut last = 0;
        for captures in self.0.captures_iter(haystack) {
            let captures = captures.ok()?;
            let whole = captures.get(0)?;
            result.extend_from_slice(&haystack[last..whole.start()]);
            expand(
                replacement.as_bytes(),
                |group| captures.get(group).map(|found| found.as_bytes()),
                &mut result,
            );
            last = whole.end();
        }
        result.extend_from_slice(&haystack[last..]);
        String::from_utf8(result).ok()
    }
}

/// PHP's `preg_replace()` replacement expansion.
fn expand<'a>(replacement: &[u8], group: impl Fn(usize) -> Option<&'a [u8]>, out: &mut Vec<u8>) {
    let digits_at = |at: usize| -> Option<(usize, usize)> {
        let first = *replacement.get(at)?;
        if !first.is_ascii_digit() {
            return None;
        }
        match replacement.get(at + 1) {
            Some(second) if second.is_ascii_digit() => {
                Some((usize::from(first - b'0') * 10 + usize::from(second - b'0'), 2))
            }
            _ => Some((usize::from(first - b'0'), 1)),
        }
    };

    let mut index = 0;
    while index < replacement.len() {
        let byte = replacement[index];
        if byte == b'\\' || byte == b'$' {
            if byte == b'\\' && replacement.get(index + 1) == Some(&b'\\') {
                out.push(b'\\');
                index += 2;
                continue;
            }
            if let Some((number, length)) = digits_at(index + 1) {
                out.extend_from_slice(group(number).unwrap_or_default());
                index += 1 + length;
                continue;
            }
            if byte == b'$'
                && replacement.get(index + 1) == Some(&b'{')
                && let Some((number, length)) = digits_at(index + 2)
                && replacement.get(index + 2 + length) == Some(&b'}')
            {
                out.extend_from_slice(group(number).unwrap_or_default());
                index += 3 + length;
                continue;
            }
        }
        out.push(byte);
        index += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_like_php_with_unicode_mode() {
        // PHP 8.4: preg_match('/^\w$/u', 'é') === 1 (UTF + UCP)
        assert!(Pattern::compile("/^\\w$/u").unwrap().is_match("é"));
        assert!(
            Pattern::from_user_input("^(?!Adult).*Sports", "u")
                .unwrap()
                .is_match("US Sports")
        );
        assert!(
            !Pattern::from_user_input("^(?!Adult).*Sports", "u")
                .unwrap()
                .is_match("Adult Sports")
        );
        assert!(Pattern::from_user_input("a/b", "u").unwrap().is_match("xa/by"));
    }

    #[test]
    fn rejects_patterns_php_rejects() {
        // '\/' is escaped again, so PHP's pattern ends early and 'b/' become modifiers
        assert!(Pattern::from_user_input("a\\/b", "u").is_err());
        assert!(Pattern::from_user_input("(unclosed", "u").is_err());
        // Bracket delimiters, as saved merge patterns may use
        assert!(Pattern::compile("{^US (\\w+)}i").unwrap().is_match("us news"));
        assert!(Pattern::compile("#^UK#").unwrap().is_match("UK One"));
    }

    #[test]
    fn replaces_with_php_syntax() {
        // PHP 8.4: preg_replace('/(a)/ui', '[$1\1${1}x]', 'bAc') === 'b[AAAx]c'
        let pattern = Pattern::compile("/(a)/ui").unwrap();
        assert_eq!(pattern.replace_all("bAc", "[$1\\1${1}x]").unwrap(), "b[AAAx]c");
        assert_eq!(pattern.replace_all("a", "$2|\\\\|$").unwrap(), "|\\|$");
        assert_eq!(
            Pattern::from_user_input("^http://old", "ui")
                .unwrap()
                .replace_all("HTTP://old/x", "http://new")
                .unwrap(),
            "http://new/x"
        );
    }
}
