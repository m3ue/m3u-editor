use std::cell::Cell;

use email_address::EmailAddress;
use url::{SyntaxViolation, Url};

pub fn valid_email(value: &str) -> bool {
    if value.chars().any(char::is_control) {
        return false;
    }
    let Some((local, domain)) = value.rsplit_once('@') else {
        return false;
    };
    let quoted = local.starts_with('"') && local.ends_with('"');
    if local.len() > 64 || (!quoted && local.chars().any(|c| c.is_whitespace() || matches!(c, '(' | ')'))) {
        return false;
    }
    let Ok(domain) = idna::domain_to_ascii_strict(domain) else {
        return false;
    };
    if local.len() + 1 + domain.len() > 254 || domain.ends_with('.') {
        return false;
    }

    let local: String = local.chars().map(|c| if c.is_ascii() { c } else { 'a' }).collect();
    EmailAddress::is_valid_local_part(&local)
}

pub(super) fn valid_url(value: &str, schemes: &[impl AsRef<str>]) -> bool {
    if value.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\') {
        return false;
    }
    let Some((scheme, rest)) = value.split_once("://") else {
        return false;
    };
    if !schemes
        .iter()
        .any(|allowed| scheme.eq_ignore_ascii_case(allowed.as_ref()))
        || rest.split(['/', '?', '#']).next().is_none_or(str::is_empty)
    {
        return false;
    }

    let fragment = value.find('#').unwrap_or(value.len());
    let query = value[..fragment].find('?').unwrap_or(fragment);
    let value = format!(
        "{}{}{}",
        &value[..query],
        value[query..fragment].replace('[', "%5B").replace(']', "%5D"),
        &value[fragment..],
    );

    let violation = Cell::new(false);
    let on_violation = |kind| {
        if kind != SyntaxViolation::EmbeddedCredentials {
            violation.set(true);
        }
    };
    Url::options()
        .syntax_violation_callback(Some(&on_violation))
        .parse(&value)
        .is_ok_and(|url| {
            url.has_host()
                && !violation.get()
                && url
                    .domain()
                    .is_none_or(|domain| !domain.strip_suffix('.').unwrap_or(domain).split('.').any(str::is_empty))
        })
}
