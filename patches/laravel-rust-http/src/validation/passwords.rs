use std::sync::LazyLock;

use regex::Regex;

use super::Field;
use super::messages::Message;
use crate::hash::Password;

/// Whether the field holds the logged-in user's password. Guests and users without a password fail.
pub(super) async fn current_password(field: &Field<'_>) -> crate::Result<Option<Message>> {
    let request = field.request("current_password")?;
    let failed = Some(Message::rule("current_password"));
    let Some(password) = field.decoded.as_str() else {
        return Ok(failed);
    };

    let matches = crate::http::identity::check_password(request, &Password::from(password)).await?;

    Ok(if matches { None } else { failed })
}

/// What a new password must contain, such as at least 8 characters with a number.
///
/// The `password` validation rule checks a field against the application's defaults. Register a
/// `PasswordRule` in your services to choose them. Without one, a password needs at least 8
/// characters:
///
/// ```
/// use laravel::Application;
/// use laravel::validation::PasswordRule;
///
/// let app = Application::configure()
///     .with_services(|app| {
///         app.instance(PasswordRule::min(8).letters().mixed_case().numbers());
///     });
/// ```
///
/// A password that misses several requirements gets a message for each one.
/// To use other requirements for one field, pass them to the rule, as in
/// `#[validate(password(min = 12, symbols))]`, or convert a `PasswordRule` into a
/// [`Rule`](super::Rule) with `Rule::from`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PasswordRule {
    min: usize,
    max: Option<usize>,
    letters: bool,
    mixed_case: bool,
    numbers: bool,
    symbols: bool,
}

/// At least 8 characters.
impl Default for PasswordRule {
    fn default() -> Self {
        Self::min(8)
    }
}

impl PasswordRule {
    /// Requires at least `min` characters, and at least one.
    #[must_use]
    pub const fn min(min: usize) -> Self {
        Self {
            min: if min == 0 { 1 } else { min },
            max: None,
            letters: false,
            mixed_case: false,
            numbers: false,
            symbols: false,
        }
    }

    /// Allows at most `max` characters.
    #[must_use]
    pub const fn max(mut self, max: usize) -> Self {
        self.max = Some(max);
        self
    }

    /// Requires at least one letter.
    #[must_use]
    pub const fn letters(mut self) -> Self {
        self.letters = true;
        self
    }

    /// Requires at least one uppercase and one lowercase letter.
    #[must_use]
    pub const fn mixed_case(mut self) -> Self {
        self.mixed_case = true;
        self
    }

    /// Requires at least one number.
    #[must_use]
    pub const fn numbers(mut self) -> Self {
        self.numbers = true;
        self
    }

    /// Requires at least one symbol, such as punctuation or a space.
    #[must_use]
    pub const fn symbols(mut self) -> Self {
        self.symbols = true;
        self
    }

    /// Replaces the message this rule reports when a password misses any requirement.
    #[must_use]
    pub fn message(self, message: impl Into<String>) -> super::Rule {
        super::Rule::from(self).message(message)
    }

    /// The message of each requirement the field's value misses.
    pub(super) fn failures(&self, field: &Field<'_>) -> Vec<Message> {
        // `.` stops at a line break, so both cases must appear on one line...
        static MIXED_CASE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(\p{Ll}+.*\p{Lu})|(\p{Lu}+.*\p{Ll})").expect("valid pattern"));
        static LETTERS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\pL").expect("valid pattern"));
        static SYMBOLS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{Z}|\p{S}|\p{P}").expect("valid pattern"));
        static NUMBERS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\pN").expect("valid pattern"));

        let Some(password) = field.decoded.as_str() else {
            return vec![Message::rule("string").implied_by_type()];
        };
        let length = password.chars().count();
        let mut failures = Vec::new();
        if length < self.min {
            failures.push(Message::rule("min_length").with("min", self.min.to_string()));
        }
        if let Some(max) = self.max.filter(|max| length > *max) {
            failures.push(Message::rule("max_length").with("max", max.to_string()));
        }
        let patterns = [
            (self.mixed_case, &MIXED_CASE, "password_mixed_case"),
            (self.letters, &LETTERS, "password_letters"),
            (self.symbols, &SYMBOLS, "password_symbols"),
            (self.numbers, &NUMBERS, "password_numbers"),
        ];
        for (required, pattern, rule) in patterns {
            if required && !pattern.is_match(password) {
                failures.push(Message::rule(rule));
            }
        }
        failures
    }
}

/// The messages of each requirement the field's value misses: `rule`'s, or the application's
/// [`PasswordRule`] for `None`.
pub(super) async fn strength(field: &Field<'_>, rule: Option<PasswordRule>) -> crate::Result<Vec<Message>> {
    let rule = match rule {
        Some(rule) => rule,
        // `Rules::validate` may run outside an application, where only the default applies...
        None if crate::context::Context::current().is_none() => PasswordRule::default(),
        None => *crate::resolve::<PasswordRule>().await?,
    };
    Ok(rule.failures(field))
}
