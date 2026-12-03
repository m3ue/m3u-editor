//! The import's per-channel rules: which groups to include (`shouldIncludeChannel()` and
//! friends), the playlist's URL find & replace rules (`applyUrlFindReplaceRules()`), and
//! `App\Support\ChannelNumber::toAttributes()`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::support::pcre::Pattern;
use crate::support::{json, numbers, strings};

/// A group selection: exact names (compared like PHP's `in_array()`) or prefixes, which are
/// regular expressions when the playlist's "use regex" option is on.
pub struct GroupFilter {
    pub selected: Vec<Value>,
    prefixes: Vec<Prefix>,
}

enum Prefix {
    Plain(String),
    Regex(Result<Pattern, String>),
}

impl GroupFilter {
    pub fn new(selected: Vec<Value>, prefixes: &[String], use_regex: bool) -> Self {
        let prefixes = prefixes
            .iter()
            .map(|prefix| {
                if use_regex {
                    Prefix::Regex(Pattern::from_user_input(prefix, "u"))
                } else {
                    Prefix::Plain(prefix.clone())
                }
            })
            .collect();

        Self { selected, prefixes }
    }

    /// Nothing selected and no prefixes: the import only discovers the groups (preprocessing).
    pub fn is_empty(&self) -> bool {
        self.selected.is_empty() && self.prefixes.is_empty()
    }

    /// `shouldIncludeChannel()`. An invalid regex fails the import, as PHP's warning does.
    pub fn includes(&self, name: &Value) -> Result<bool, String> {
        if self.selected.iter().any(|selected| json::loose_eq(name, selected)) {
            return Ok(true);
        }

        let name = json::to_string(name);
        for prefix in &self.prefixes {
            match prefix {
                Prefix::Plain(prefix) if name.starts_with(prefix.as_str()) => return Ok(true),
                Prefix::Regex(Ok(pattern)) if pattern.is_match(&name) => return Ok(true),
                Prefix::Regex(Err(error)) => return Err(format!("preg_match(): {error}")),
                _ => {}
            }
        }

        Ok(false)
    }

    /// Rename selections the provider renamed this sync (`$renames[$name] ?? $name`).
    pub fn apply_renames(&mut self, renames: &[(String, Value)]) {
        for selected in &mut self.selected {
            let key = json::Key::from_php_string(&json::to_string(selected));
            if let Some((_, new)) = renames
                .iter()
                .rev()
                .find(|(old, _)| json::Key::from_php_string(old) == key)
            {
                *selected = new.clone();
            }
        }
    }
}

/// One of the playlist's `url_find_replace_rules`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UrlRule {
    pub find: String,
    #[serde(default)]
    pub replace_with: Option<String>,
    #[serde(default)]
    pub use_regex: bool,
}

/// The playlist's enabled URL rules, compiled once.
pub struct UrlRules(Vec<(UrlRule, Option<Pattern>)>);

impl UrlRules {
    pub fn new(rules: Vec<UrlRule>) -> Self {
        Self(
            rules
                .into_iter()
                .map(|rule| {
                    // `@preg_replace()`: a pattern that doesn't compile leaves the URL alone
                    let pattern = rule
                        .use_regex
                        .then(|| Pattern::from_user_input(&rule.find, "ui").ok())
                        .flatten();
                    (rule, pattern)
                })
                .collect(),
        )
    }

    /// `applyUrlFindReplaceRules()`, in order.
    pub fn apply(&self, url: String) -> String {
        if strings::falsy(&url) || self.0.is_empty() {
            return url;
        }

        let mut url = url;
        for (rule, pattern) in &self.0 {
            let replace = rule.replace_with.as_deref().unwrap_or("");
            if rule.use_regex {
                if let Some(replaced) = pattern.as_ref().and_then(|pattern| pattern.replace_all(&url, replace)) {
                    url = replaced;
                }
            } else {
                url = strings::str_ireplace(&rule.find, replace, &url);
            }
        }
        url
    }
}

/// `ChannelNumber::toAttributes($value)`: the channel number and its minor (`5.1`), from a
/// provider `num` that may be a number, a string or missing.
pub fn channel_number(value: Option<&Value>) -> (Option<i64>, Option<i64>) {
    let value = match value {
        None | Some(Value::Null) => return (None, None),
        // bool -> int under PHP's coercive typing, then (string)
        Some(Value::Bool(bool)) => i64::from(*bool).to_string(),
        Some(value) => json::to_string(value),
    };
    let value = strings::trim(&value);
    if value.is_empty() {
        return (None, None);
    }

    if let Some((major, minor)) = value.split_once('.')
        && !major.is_empty()
        && !minor.is_empty()
        && major.bytes().all(|byte| byte.is_ascii_digit())
        && minor.bytes().all(|byte| byte.is_ascii_digit())
    {
        let minor = numbers::int(minor);
        return (Some(numbers::int(major)), (minor > 0 && minor <= 9999).then_some(minor));
    }

    (Some(numbers::int(value)), None)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn includes_groups_like_php() {
        let filter = GroupFilter::new(vec![json!("News"), json!("7")], &["US|".into()], false);
        assert_eq!(filter.includes(&json!("News")), Ok(true));
        assert_eq!(filter.includes(&json!("07")), Ok(true));
        assert_eq!(filter.includes(&json!("US| Sports")), Ok(true));
        assert_eq!(filter.includes(&json!("UK| Sports")), Ok(false));

        let regex = GroupFilter::new(vec![], &["^(US|CA)\\b".into()], true);
        assert_eq!(regex.includes(&json!("CA Sports")), Ok(true));
        assert_eq!(regex.includes(&json!("USA")), Ok(false));
        assert!(
            GroupFilter::new(vec![], &["(".into()], true)
                .includes(&json!("x"))
                .is_err()
        );
    }

    #[test]
    fn rewrites_urls_like_php() {
        let rules = UrlRules::new(vec![
            UrlRule {
                find: "HTTP://old.example".into(),
                replace_with: Some("http://new.example".into()),
                use_regex: false,
            },
            UrlRule {
                find: "/live/(\\d+)/".into(),
                replace_with: Some("/stream/$1/".into()),
                use_regex: true,
            },
            UrlRule {
                find: "(".into(),
                replace_with: None,
                use_regex: true,
            },
        ]);
        assert_eq!(
            rules.apply("http://old.example/live/12/x.ts".into()),
            "http://new.example/stream/12/x.ts"
        );
    }

    #[test]
    fn parses_channel_numbers_like_php() {
        assert_eq!(channel_number(Some(&json!(5))), (Some(5), None));
        assert_eq!(channel_number(Some(&json!("5.1"))), (Some(5), Some(1)));
        assert_eq!(channel_number(Some(&json!(5.25))), (Some(5), Some(25)));
        assert_eq!(channel_number(Some(&json!("5.0"))), (Some(5), None));
        assert_eq!(channel_number(Some(&json!("5.40000"))), (Some(5), None));
        assert_eq!(channel_number(Some(&json!(" 12 "))), (Some(12), None));
        assert_eq!(channel_number(Some(&json!("abc"))), (Some(0), None));
        assert_eq!(channel_number(Some(&json!(""))), (None, None));
        assert_eq!(channel_number(None), (None, None));
    }
}
