use std::fmt::{self, Write};

pub(super) fn paths(uri: &str) -> Result<Vec<String>, String> {
    if let Some(segment) = uri.split('/').find(|segment| segment.starts_with([':', '*'])) {
        return Err(format!(
            "`{segment}` isn't a parameter: parameters are written in braces, such as `{{id}}` or `{{*path}}`"
        ));
    }
    for segment in uri.split('/') {
        validate_segment(segment)?;
        if let Some(problem) = Segment::parse(segment)
            .placeholder
            .and_then(|placeholder| placeholder.field_problem())
        {
            return Err(problem);
        }
    }
    if !uri.contains('?') {
        return Ok(vec![encode(uri)]);
    }
    let mut segments = Vec::new();
    let mut first_optional = None;
    for segment in uri.trim_start_matches('/').split('/') {
        if segment.contains('?') {
            let name = match Segment::parse(segment) {
                Segment {
                    text,
                    placeholder: Some(placeholder),
                } if text.is_empty()
                    && placeholder.optional
                    && !placeholder.wildcard
                    && !placeholder.name.is_empty()
                    && !placeholder.name.contains(['{', '}', '*', '?']) =>
                {
                    placeholder.name
                }
                _ => return Err("optional parameters must occupy a whole trailing segment: `{name?}`".to_owned()),
            };
            first_optional.get_or_insert(segments.len());
            segments.push(format!("{{{name}}}"));
        } else {
            if first_optional.is_some() {
                return Err("only trailing parameters may be optional".to_owned());
            }
            segments.push(segment.to_owned());
        }
    }
    let minimum = first_optional.unwrap_or(segments.len());
    Ok((minimum..=segments.len())
        .rev()
        .map(|length| encode(&format!("/{}", segments[..length].join("/"))))
        .collect())
}

fn encode(uri: &str) -> String {
    uri.split('/')
        .map(|segment| Segment::parse(segment).encoded())
        .collect::<Vec<_>>()
        .join("/")
}

fn validate_segment(segment: &str) -> Result<(), String> {
    let mut characters = segment.char_indices().peekable();

    while let Some((index, character)) = characters.next() {
        let end = match character {
            '{' | '}' if characters.next_if(|(_, next)| *next == character).is_some() => continue,
            '{' => segment[index..].find('}'),
            '}' => None,
            _ => continue,
        };
        let Some(end) = end else {
            return Err(format!(
                "`{segment}` has an unmatched brace: write `{{{{` or `}}}}` for a literal brace"
            ));
        };
        if index + end + 1 < segment.len() {
            return Err(format!(
                "`{segment}` has text after a parameter: a parameter must end its segment, \
                 though text may come before it, as in `post-{{id}}`"
            ));
        }

        return Ok(());
    }

    Ok(())
}

/// The paths under a fallback's prefix, or no paths for the root fallback, which handles every
/// path. The caller has already checked the URI with [`paths`].
pub(super) fn fallback_paths(uri: &str) -> Vec<String> {
    let prefix = uri.trim_end_matches("{fallback}").trim_end_matches('/');
    if prefix.is_empty() {
        Vec::new()
    } else {
        let prefix = encode(prefix);
        vec![prefix.clone(), format!("{prefix}/{{*fallback}}")]
    }
}

/// A segment of a route's URI: static text, optionally followed by a placeholder, as in
/// `post-{id}`.
pub(super) struct Segment<'a> {
    pub(super) text: String,
    pub(super) placeholder: Option<Placeholder<'a>>,
}

impl<'a> Segment<'a> {
    pub(crate) fn parse(segment: &'a str) -> Self {
        let mut text = String::new();
        let mut characters = segment.char_indices().peekable();

        while let Some((index, character)) = characters.next() {
            match character {
                '{' | '}' if characters.next_if(|(_, next)| *next == character).is_some() => text.push(character),
                '{' => {
                    let placeholder = segment[index + 1..].strip_suffix('}').map(Placeholder::parse);
                    return Self { text, placeholder };
                }
                _ => text.push(character),
            }
        }

        Self {
            text,
            placeholder: None,
        }
    }

    fn encoded(&self) -> String {
        let mut encoded = encode_text(&self.text);
        if let Some(placeholder) = &self.placeholder {
            let _ = write!(encoded, "{placeholder}");
        }
        encoded
    }
}

/// A placeholder between braces: `{name}`, the wildcard `{*name}` that spans segments, or the
/// optional `{name?}`. `{post:slug}` names the field that route model binding uses to find the
/// post.
pub(super) struct Placeholder<'a> {
    pub(super) name: &'a str,
    pub(super) field: Option<&'a str>,
    pub(super) wildcard: bool,
    pub(super) optional: bool,
}

impl<'a> Placeholder<'a> {
    /// Parse the placeholder written between braces. The caller checks whether its name is valid.
    pub(crate) fn parse(placeholder: &'a str) -> Self {
        let (name, optional) = placeholder
            .strip_suffix('?')
            .map_or((placeholder, false), |name| (name, true));
        let (name, wildcard) = name.strip_prefix('*').map_or((name, false), |name| (name, true));
        let (name, field) = name
            .split_once(':')
            .map_or((name, None), |(name, field)| (name, Some(field)));

        Self {
            name,
            field,
            wildcard,
            optional,
        }
    }

    /// Why the placeholder's field can't name a model's field, if it can't.
    fn field_problem(&self) -> Option<String> {
        let field = self.field?;
        if self.wildcard {
            return Some(format!(
                "`{{*{}:{field}}}` can't name a field: a wildcard parameter can't bind a model",
                self.name
            ));
        }
        let identifier = field.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_')
            && field.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');

        (!identifier).then(|| {
            format!(
                "`{field}` in `{{{}:{field}}}` isn't a field name: name the field to find the model by, as in `{{post:slug}}`",
                self.name
            )
        })
    }
}

/// The fields that a URI's parameters name, as `{post:slug}` names `slug` for `post`.
pub(super) fn fields(uri: &str) -> Vec<(String, String)> {
    uri.split('/')
        .filter_map(|segment| {
            let placeholder = Segment::parse(segment).placeholder?;
            Some((placeholder.name.to_owned(), placeholder.field?.to_owned()))
        })
        .collect()
}

impl fmt::Display for Placeholder<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let wildcard = if self.wildcard { "*" } else { "" };
        let optional = if self.optional { "?" } else { "" };
        write!(f, "{{{wildcard}{}{optional}}}", self.name)
    }
}

/// Percent-encode a route's static text as browsers do in a path, with uppercase hex digits. Other
/// characters, including `%`, stay as written.
pub(super) fn encode_text(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());

    for byte in text.bytes() {
        if needs_encoding(byte) {
            let _ = write!(encoded, "%{byte:02X}");
        } else {
            encoded.push(byte as char);
        }
    }

    encoded
}

/// Whether [`encode_text`] percent-encodes a byte.
pub(super) const fn needs_encoding(byte: u8) -> bool {
    byte <= b' ' || byte >= 0x7F || matches!(byte, b'"' | b'#' | b'<' | b'>' | b'?' | b'^' | b'`' | b'{' | b'}')
}
