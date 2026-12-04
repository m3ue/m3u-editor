//! PHP's `htmlspecialchars()` for XML output.

/// `htmlspecialchars($value, ENT_XML1 | ENT_QUOTES, 'UTF-8')`.
pub fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// `htmlspecialchars($value, ENT_XML1)`: quotes stay as they are.
pub fn escape_text(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_like_htmlspecialchars() {
        assert_eq!(
            escape(r#"A & B <"c"> 'd'"#),
            "A &amp; B &lt;&quot;c&quot;&gt; &apos;d&apos;"
        );
        assert_eq!(escape_text(r#"A & B <"c"> 'd'"#), r#"A &amp; B &lt;"c"&gt; 'd'"#);
    }
}
