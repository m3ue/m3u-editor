//! The validation rules the forms share: the URL rules (`App\Rules\UrlIsAllowed`,
//! `CheckIfUrlOrLocalPath`), `Cron`, and a file, URL or path record's `url_or_upload`.

use laravel::http::client::reqwest::Url;
use laravel::time::tz::TimeZone;
use laravel::validation::{Field as InputField, Rule, RuleError, Rules, ValidationRule};

use crate::support::cron::{self, NextRun};
use crate::support::settings::GeneralSettings;

/// A file, URL or path record without a stored file (a source, an EPG) needs a URL unless a file
/// is sent (`requiredWithout('uploads')`), which `rules` gets for its `url`, checked even when the
/// request leaves `url` out (it's a `Sometimes` field, which otherwise skips its rules).
pub fn url_or_upload(rules: Rules) -> Rules {
    rules
        .field("url", [Rule::required_without(["uploads"])])
        .checked_when_missing("url")
}

/// The `Cron` rule: a cron expression with a date that matches it.
pub struct Cron;

impl ValidationRule for Cron {
    async fn validate(&self, field: &InputField<'_>) -> Result<(), RuleError> {
        let Some(expression) = field.value.and_then(|value| value.as_str()) else {
            return Ok(());
        };
        match cron::next_run(expression, &TimeZone::UTC) {
            NextRun::At(_) => Ok(()),
            NextRun::Invalid => Err(field.reject("The :attribute must be a valid CRON expression.")),
            NextRun::Never => {
                Err(field.reject("The :attribute is syntactically valid but never occurs on a calendar."))
            }
        }
    }
}

/// `UrlIsAllowed`: an `http` URL must match one of the allowed URLs (`*` is a wildcard), when
/// there's a list.
pub struct UrlIsAllowed;

impl ValidationRule for UrlIsAllowed {
    async fn validate(&self, field: &InputField<'_>) -> Result<(), RuleError> {
        let Some(url) = field.value.and_then(|value| value.as_str()) else {
            return Ok(());
        };
        if url_is_allowed(url).await? {
            return Ok(());
        }
        Err(field.reject(NOT_ALLOWED))
    }
}

pub const NOT_ALLOWED: &str = "URL is not an allowed domain. Please enter a URL from an allowed domains list.";

/// Whether an `http` URL is on the allowed list, when there is one.
pub async fn url_is_allowed(url: &str) -> laravel::Result<bool> {
    // As the client reads it too, which takes a scheme in any case and skips blanks before it
    let requested = Url::parse(url).is_ok_and(|url| matches!(url.scheme(), "http" | "https"));
    if !requested && !url.starts_with("http") {
        return Ok(true);
    }
    let Some(allowed) = GeneralSettings::load().await?.allowed_urls() else {
        return Ok(true);
    };
    Ok(allowed.iter().any(|pattern| matches_pattern(pattern, url)))
}

/// `preg_match('/^'.str_replace('\*', '.*', preg_quote($validUrl, '/')).'$/i', $value)`.
fn matches_pattern(pattern: &str, url: &str) -> bool {
    let expression = format!("(?i)^{}$", regex::escape(pattern).replace(r"\*", ".*"));
    regex::Regex::new(&expression).is_ok_and(|regex| regex.is_match(url))
}

/// `CheckIfUrlOrLocalPath` (a URL or a file path): an `http` value must be a URL, anything
/// else a file that exists.
pub struct UrlOrLocalPath;

impl ValidationRule for UrlOrLocalPath {
    async fn validate(&self, field: &InputField<'_>) -> Result<(), RuleError> {
        // An empty field is null (`ConvertEmptyStringsToNull`), which the rule doesn't check
        let Some(value) = field
            .value
            .and_then(|value| value.as_str())
            .filter(|value| !value.is_empty())
        else {
            return Ok(());
        };
        if value.starts_with("http") {
            // `Str::isUrl()`: a scheme, `://` and a host
            let valid = value.contains("://") && Url::parse(value).is_ok_and(|url| url.host_str().is_some());
            if !valid {
                return Err(field.reject("Must be a valid url"));
            }
        } else if !std::path::Path::new(value).exists() {
            return Err(field.reject("Must be a valid file path, unable to locate file at the provided path."));
        }
        Ok(())
    }
}

/// `CheckIfUrlOrLocalPath(localOnly: true, isDirectory: true)`: a directory that exists, not a
/// URL.
pub struct LocalDirectory;

impl ValidationRule for LocalDirectory {
    async fn validate(&self, field: &InputField<'_>) -> Result<(), RuleError> {
        let Some(value) = field
            .value
            .and_then(|value| value.as_str())
            .filter(|value| !value.is_empty())
        else {
            return Ok(());
        };
        if value.starts_with("http") {
            return Err(field.reject("Must be a valid local file path"));
        }
        if !std::path::Path::new(value).is_dir() {
            return Err(
                field.reject("Must be a valid directory path, unable to locate directory at the provided path.")
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::matches_pattern;

    #[test]
    fn matches_allowed_urls_as_the_rule_does() {
        assert!(matches_pattern(
            "http://provider.example.test*",
            "HTTP://provider.example.test:8080/get.php"
        ));
        assert!(matches_pattern("https://*.example.test", "https://cdn.example.test"));
        assert!(!matches_pattern(
            "https://*.example.test",
            "https://example.test.evil.test/x"
        ));
        assert!(!matches_pattern(
            "http://provider.example.test",
            "http://provider.example.test/list"
        ));
        // Regex characters in the pattern are literal
        assert!(!matches_pattern("http://a.b", "http://axb"));
    }
}
