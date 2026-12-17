use super::pattern::Placeholder;
use super::url::{encode_path, encode_segment};

pub(super) fn destination(destination: &str, params: &[(String, String)]) -> String {
    if !destination.contains(['{', '}']) {
        return destination.to_owned();
    }

    Template::parse(destination)
        .ok()
        .and_then(|template| template.fill(params))
        .unwrap_or_else(|| destination.to_owned())
}

pub(super) fn check(destination: &str, parameters: &[(&str, bool)]) -> Result<(), String> {
    let template = Template::parse(destination)?;
    let parameter_index = |placeholder: &Placeholder| {
        let index = parameters
            .iter()
            .position(|(name, _)| *name == placeholder.name)
            .ok_or_else(|| {
                format!(
                    "the route has no `{}` parameter (write `{{{{` and `}}}}` for literal braces)",
                    placeholder.name
                )
            })?;
        if parameters[index].1 && !placeholder.optional {
            return Err(format!(
                "`{0}` is optional in the route, so write `{{{0}?}}`",
                placeholder.name
            ));
        }
        Ok(index)
    };

    let mut last_omittable: Option<(usize, &str)> = None;
    for parts in &template.segments {
        let is_omittable = matches!(parts.as_slice(), [Part::Placeholder(placeholder)] if placeholder.optional);
        for placeholder in placeholders(parts) {
            let index = parameter_index(placeholder)?;
            if let Some((omittable, name)) = last_omittable
                && (!parameters[index].1 || index < omittable)
            {
                return Err(format!(
                    "`{{{name}?}}` can be left out, but not while `{{{}}}` after it is filled in",
                    placeholder.name
                ));
            }
            if is_omittable && parameters[index].1 {
                last_omittable = Some((index, placeholder.name));
            }
        }
    }

    for placeholder in placeholders(&template.suffix) {
        parameter_index(placeholder)?;
    }

    Ok(())
}

struct Template<'a> {
    origin: &'a str,
    segments: Vec<Vec<Part<'a>>>,
    suffix: Vec<Part<'a>>,
}

enum Part<'a> {
    Text(String),
    Placeholder(Placeholder<'a>),
}

impl<'a> Template<'a> {
    fn parse(destination: &'a str) -> Result<Self, String> {
        let (origin, rest) = destination.split_at(path_start(destination));
        if origin.contains(['{', '}']) {
            return Err("the destination's scheme and host can't use parameters".to_owned());
        }

        let mut template = Self {
            origin,
            segments: vec![Vec::new()],
            suffix: Vec::new(),
        };
        let mut in_suffix = false;
        let mut characters = rest.char_indices().peekable();

        while let Some((index, character)) = characters.next() {
            let part = match character {
                '{' | '}' if characters.next_if(|(_, next)| *next == character).is_some() => {
                    Part::Text(character.into())
                }
                '{' => {
                    let end = rest[index..]
                        .find('}')
                        .map(|end| index + end)
                        .ok_or("a `{` is never closed (write `{{` for a literal brace)")?;
                    while characters.next_if(|(next, _)| *next <= end).is_some() {}
                    Part::Placeholder(placeholder(&rest[index + 1..end])?)
                }
                '}' => return Err("a `}` closes no placeholder (write `}}` for a literal brace)".to_owned()),
                '/' if !in_suffix => {
                    template.segments.push(Vec::new());
                    continue;
                }
                _ => {
                    in_suffix |= matches!(character, '?' | '#');
                    Part::Text(character.into())
                }
            };

            let parts = if in_suffix {
                &mut template.suffix
            } else {
                template.segments.last_mut().expect("a template has a segment")
            };
            match (parts.last_mut(), part) {
                (Some(Part::Text(text)), Part::Text(more)) => text.push_str(&more),
                (_, part) => parts.push(part),
            }
        }

        Ok(template)
    }

    fn fill(&self, params: &[(String, String)]) -> Option<String> {
        let value = |name: &str| {
            params
                .iter()
                .find(|(key, value)| key == name && !value.is_empty())
                .map(|(_, value)| value.as_str())
        };

        let mut segments = Vec::with_capacity(self.segments.len());
        let mut omitted = false;
        for parts in &self.segments {
            if let [Part::Placeholder(placeholder)] = parts.as_slice()
                && placeholder.optional
                && value(placeholder.name).is_none()
            {
                omitted = true;
                continue;
            }

            let mut segment = String::new();
            for part in parts {
                match part {
                    Part::Text(text) => segment.push_str(text),
                    Part::Placeholder(placeholder) => match value(placeholder.name) {
                        Some(_) if omitted => return None,
                        Some(value) if placeholder.wildcard => segment.push_str(&encode_path(value)),
                        Some(value) => segment.push_str(&encode_segment(value)),
                        None if placeholder.optional => {}
                        None => return None,
                    },
                }
            }
            segments.push(segment);
        }

        let mut path = segments.join("/");
        if path.is_empty() && self.segments.len() > 1 {
            path.push('/');
        }
        // A wildcard value may start with slashes, and `//host` would leave the site...
        if self.origin.is_empty() && path.starts_with("//") {
            path = format!("/{}", path.trim_start_matches('/'));
        }

        let mut suffix = String::new();
        for part in &self.suffix {
            match part {
                Part::Text(text) => suffix.push_str(text),
                Part::Placeholder(placeholder) => match value(placeholder.name) {
                    Some(value) => suffix.push_str(&encode_segment(value)),
                    None if placeholder.optional => {}
                    None => return None,
                },
            }
        }

        Some(format!("{}{path}{suffix}", self.origin))
    }
}

fn placeholder(placeholder: &str) -> Result<Placeholder<'_>, String> {
    let parsed = Placeholder::parse(placeholder);
    if parsed.name.is_empty() || parsed.name.contains(['{', '*', '?', '/']) {
        return Err(format!(
            "`{{{placeholder}}}` isn't a placeholder: write `{{name}}`, `{{*name}}` or `{{name?}}`"
        ));
    }

    Ok(parsed)
}

fn placeholders<'p, 'a>(parts: &'p [Part<'a>]) -> impl Iterator<Item = &'p Placeholder<'a>> {
    parts.iter().filter_map(|part| match part {
        Part::Placeholder(placeholder) => Some(placeholder),
        Part::Text(_) => None,
    })
}

fn path_start(destination: &str) -> usize {
    let Some(scheme) = destination
        .find("://")
        .filter(|scheme| !destination[..*scheme].contains(['/', '?', '#', '{']))
    else {
        return 0;
    };
    let authority = scheme + "://".len();

    destination[authority..]
        .find(['/', '?', '#'])
        .map_or(destination.len(), |end| authority + end)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn params(params: &[(&str, &str)]) -> Vec<(String, String)> {
        params
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[rstest]
    #[case::text_after("/posts/{post}.html", &[("post", "hello")], "/posts/hello.html")]
    #[case::several_in_a_segment("/files/{name}-{size}.png", &[("name", "a b"), ("size", "2x")], "/files/a%20b-2x.png")]
    #[case::text_before("/v{version}/docs", &[("version", "2")], "/v2/docs")]
    #[case::wildcard_with_text("/docs/{*page}.html", &[("page", "a/b c")], "/docs/a/b%20c.html")]
    #[case::omitted_segment("/posts/{page?}", &[], "/posts")]
    #[case::omitted_root("/{page?}", &[], "/")]
    #[case::omitted_within_a_segment("/posts{format?}/list", &[], "/posts/list")]
    #[case::filled_within_a_segment("/posts{format?}/list", &[("format", ".json")], "/posts.json/list")]
    #[case::trailing_slash("/docs/{page}/", &[("page", "intro")], "/docs/intro/")]
    #[case::escaped_braces("/{{x}}/{id}.txt", &[("id", "1")], "/{x}/1.txt")]
    #[case::absolute("https://blog.example.com/{*slug}", &[("slug", "2026/hi")], "https://blog.example.com/2026/hi")]
    #[case::absolute_without_path("https://example.com?tag={tag}", &[("tag", "a")], "https://example.com?tag=a")]
    #[case::scheme_in_the_query("/go/{id}?to=https://example.com/{id}", &[("id", "1")], "/go/1?to=https://example.com/1")]
    #[case::query_and_fragment("/a/{id}?ref={ref?}#{id}", &[("id", "1")], "/a/1?ref=#1")]
    fn fills_destinations(#[case] template: &str, #[case] values: &[(&str, &str)], #[case] expected: &str) {
        assert_eq!(destination(template, &params(values)), expected);
    }

    #[test]
    fn an_omitted_segment_cannot_be_skipped() {
        assert_eq!(destination("/a/{b?}/{c?}", &params(&[("c", "1")])), "/a/{b?}/{c?}");
    }

    #[rstest]
    #[case::unknown("/new/{nothing}", &[("post", false)], "no `nothing` parameter")]
    #[case::unknown_in_the_query("/new?from={missing}", &[], "no `missing` parameter")]
    #[case::required_but_optional("/new/{page}", &[("page", true)], "write `{page?}`")]
    #[case::skips_a_segment("/new/{page?}/{post}", &[("post", false), ("page", true)], "can be left out")]
    #[case::skips_in_order("/new/{b?}/{a?}", &[("a", true), ("b", true)], "can be left out")]
    #[case::returns_to_an_earlier_one("/new/{a?}/{b?}/{a?}", &[("a", true), ("b", true)], "can be left out")]
    #[case::unclosed("/new/{post", &[("post", false)], "never closed")]
    #[case::unopened("/new/post}", &[], "closes no placeholder")]
    #[case::empty("/new/{}", &[], "isn't a placeholder")]
    #[case::host("https://{account}.example.com/", &[("account", false)], "scheme and host")]
    fn rejects_destinations(#[case] template: &str, #[case] parameters: &[(&str, bool)], #[case] message: &str) {
        let error = check(template, parameters).unwrap_err();
        assert!(error.contains(message), "{error}");
    }

    #[rstest]
    #[case::trailing_optionals_in_order("/new/{a?}/{b?}", &[("a", true), ("b", true)])]
    #[case::required_before_optional("/new/{post}/{page?}", &[("post", false), ("page", true)])]
    #[case::required_optional_placeholder("/new/{post?}", &[("post", false)])]
    #[case::text_after_an_omitted_segment("/new/{page?}/edit", &[("page", true)])]
    #[case::optional_within_a_segment("/new/{a?}/v{b?}", &[("a", true), ("b", true)])]
    fn accepts_destinations(#[case] template: &str, #[case] parameters: &[(&str, bool)]) {
        assert_eq!(check(template, parameters), Ok(()));
    }
}
