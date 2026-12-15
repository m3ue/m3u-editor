use super::table::Unfilled;
use super::url::Params;
use crate::error::{Error, Result};

#[derive(Clone)]
pub(super) struct Domain {
    labels: Vec<Label>,
}

#[derive(Clone)]
enum Label {
    Literal(String),
    Parameter(String),
}

impl Domain {
    pub(crate) fn parse(pattern: &str) -> std::result::Result<Self, String> {
        let mut labels = Vec::new();
        let mut names = Vec::new();
        for label in pattern.split('.') {
            if let Some(name) = label.strip_prefix('{').and_then(|name| name.strip_suffix('}')) {
                if name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') {
                    return Err(format!("invalid domain parameter `{name}`"));
                }
                if names.contains(&name) {
                    return Err(format!("duplicate domain parameter `{name}`"));
                }
                names.push(name);
                labels.push(Label::Parameter(name.to_owned()));
            } else if is_label(label) {
                labels.push(Label::Literal(label.to_ascii_lowercase()));
            } else {
                return Err("domains must contain host labels or `{parameters}`, without a scheme or port".to_owned());
            }
        }
        Ok(Self { labels })
    }

    pub(super) fn parameters(&self) -> impl Iterator<Item = &str> {
        self.labels.iter().filter_map(|label| match label {
            Label::Parameter(name) => Some(name.as_str()),
            Label::Literal(_) => None,
        })
    }

    pub(super) fn captures(&self, host: &str) -> Option<Vec<(String, String)>> {
        let host: Vec<_> = host.split('.').collect();
        if host.len() != self.labels.len() {
            return None;
        }
        let mut params = Vec::new();
        for (label, value) in self.labels.iter().zip(host) {
            match label {
                Label::Literal(label) if label.eq_ignore_ascii_case(value) => {}
                Label::Parameter(name) if is_label(value) => params.push((name.clone(), value.to_ascii_lowercase())),
                _ => return None,
            }
        }
        Some(params)
    }

    /// The host with the parameters filled in.
    pub(super) fn host(&self, params: &mut Params<'_>) -> std::result::Result<String, Unfilled<'_>> {
        let mut labels = Vec::new();
        for label in &self.labels {
            let value = match label {
                Label::Literal(value) => value.clone(),
                Label::Parameter(name) => {
                    let value = params.take(name).ok_or(Unfilled::Missing(name))?.to_route_param();
                    if !is_label(&value) {
                        return Err(Unfilled::Invalid {
                            param: name,
                            problem: format!("`{value}` isn't a single host label"),
                        });
                    }
                    value.to_ascii_lowercase()
                }
            };
            labels.push(value);
        }
        Ok(labels.join("."))
    }
}

/// The origin of a URL on `host`, with the scheme and port of `origin`.
pub(super) fn origin_on(host: &str, origin: &str) -> Result<String> {
    let uri: http::Uri = origin.parse().map_err(|error| Error::new(500, error))?;
    let scheme = uri.scheme_str().unwrap_or("http");
    let port = uri.port_u16().map_or_else(String::new, |port| format!(":{port}"));

    Ok(format!("{scheme}://{host}{port}"))
}

fn is_label(label: &str) -> bool {
    !label.is_empty()
        && label
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}
