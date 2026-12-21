use std::sync::OnceLock;

use crate::http::input::InputValue;
use crate::str::Str;

/// The application's translator for validation messages, set once with [`translate_with`].
static TRANSLATOR: OnceLock<fn(&str) -> String> = OnceLock::new();

/// Translates every validation message's template and its field's label with `translator`
/// (Laravel's `__()` over the application's `lang/{locale}.json`), before the placeholders are
/// filled in. A key the translator doesn't know should come back as it is. The first call wins.
pub fn translate_with(translator: fn(&str) -> String) {
    let _ = TRANSLATOR.set(translator);
}

/// `text` in the application's language, or as it is without a translator.
fn translated(text: &str) -> String {
    TRANSLATOR.get().map_or_else(|| text.to_owned(), |translator| translator(text))
}

#[derive(Clone, Debug, Default)]
pub(super) struct Presentation {
    pub label: Option<String>,
    pub invalid: Option<String>,
}

/// A validation message template and its placeholder replacements.
///
/// Pass a message to [`Field::reject`](super::Field::reject), which fills in the field's label and
/// applies any message attached to the rule with [`Rule::message`](super::Rule::message). A
/// replacement value is inserted as written, so placeholders inside it stay as they are.
///
/// ```
/// use laravel::validation::Message;
///
/// let message = Message::new("The :attribute must contain :prefix.")
///     .with("prefix", "+44");
/// ```
#[derive(Clone, Debug)]
pub struct Message {
    template: Template,
    replacements: Vec<(&'static str, String)>,
    /// Whether a field's type made the check, so the field's `invalid` message words it unless the
    /// field overrides this rule's message.
    from_type: bool,
}

/// A literal template, or a built-in rule whose template is chosen when rendering.
#[derive(Clone, Debug)]
enum Template {
    Text(String),
    Rule(&'static str),
}

impl Message {
    /// Creates a message from a template, such as `"The :attribute must be a slug."`.
    pub fn new(template: impl Into<String>) -> Self {
        Self::from_template(Template::Text(template.into()))
    }

    /// A built-in rule's message, worded by the application's override or the rule's default.
    pub(crate) const fn rule(rule: &'static str) -> Self {
        Self::from_template(Template::Rule(rule))
    }

    const fn from_template(template: Template) -> Self {
        Self {
            template,
            replacements: Vec::new(),
            from_type: false,
        }
    }

    /// Mark a message as one a field's type produced, such as `integer` for a `u32` field.
    #[must_use]
    pub(crate) const fn implied_by_type(mut self) -> Self {
        self.from_type = true;
        self
    }

    /// Adds a value for a placeholder. Name the placeholder without its leading colon, such as
    /// `prefix` for `:prefix`. When the same name is added twice, the first value is used.
    ///
    /// The field placeholders `attribute`, `Attribute`, `ATTRIBUTE`, `index`, and `position` are
    /// reserved, and values added for them are ignored.
    #[must_use]
    pub fn with(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.replacements.push((name, value.into()));
        self
    }

    pub(super) fn extend_replacements(&mut self, other: Self) {
        self.replacements.extend(other.replacements);
    }

    pub(crate) fn default_message(&self, path: &str) -> String {
        self.render(path, &Presentation::default(), None)
    }

    /// Render the message for the field at `path`. An `overridden` template wins over the message's
    /// own template, except for type-prerequisite failures (`from_type`), which use the field's
    /// `invalid` message or the default type message instead of a rule-specific message.
    pub(super) fn render(&self, path: &str, presentation: &Presentation, overridden: Option<&str>) -> String {
        let template = match &self.template {
            Template::Text(text) => overridden.unwrap_or(text),
            Template::Rule(rule) if self.from_type => presentation.invalid.as_deref().unwrap_or_else(|| default(rule)),
            Template::Rule(rule) => overridden
                .or_else(|| {
                    (*rule == "invalid")
                        .then_some(presentation.invalid.as_deref())
                        .flatten()
                })
                .unwrap_or_else(|| default(rule)),
        };
        render(template, path, presentation, &self.replacements)
    }
}

impl From<&str> for Message {
    fn from(template: &str) -> Self {
        Self::new(template)
    }
}

impl From<String> for Message {
    fn from(template: String) -> Self {
        Self::new(template)
    }
}

/// Framework-only [`Message`] operations, unexported by `laravel`.
pub trait MessageInternals {
    /// Returns a built-in rule's default message.
    fn rule(rule: &'static str) -> Self;
}

impl MessageInternals for Message {
    fn rule(rule: &'static str) -> Self {
        Self::rule(rule)
    }
}

fn render(template: &str, path: &str, presentation: &Presentation, replacements: &[(&str, String)]) -> String {
    let template = translated(template);
    let template = template.as_str();
    let attribute = presentation
        .label
        .as_deref()
        .map_or_else(|| display_name(path), translated);
    let index = path.split('.').find_map(|part| part.parse::<usize>().ok());
    let mut parameters = Vec::new();
    parameters.push(("attribute", attribute.clone()));
    parameters.push(("Attribute", capitalize(&attribute)));
    parameters.push(("ATTRIBUTE", attribute.to_uppercase()));
    if let Some(index) = index {
        parameters.push(("index", index.to_string()));
        parameters.push(("position", (index as u128 + 1).to_string()));
    }
    parameters.extend(
        replacements
            .iter()
            .filter(|(name, _)| !matches!(*name, "attribute" | "Attribute" | "ATTRIBUTE" | "index" | "position"))
            .cloned(),
    );

    replace_placeholders(template, &parameters)
}

pub(super) fn display_name(path: &str) -> String {
    if path.split('.').any(|segment| segment.parse::<usize>().is_ok()) {
        path.to_owned()
    } else {
        path.snake().replace('_', " ")
    }
}

pub(super) fn display_value(value: &InputValue) -> String {
    use crate::http::input::InputKind;

    match value.kind() {
        InputKind::Null => "empty".to_owned(),
        InputKind::Array(_) | InputKind::Object(_) => "array".to_owned(),
        InputKind::String(value) => value.to_owned(),
        InputKind::Bool(value) => value.to_string(),
        InputKind::File(file) => file.client_name().to_owned(),
        InputKind::Number(number) => number.as_i64().map_or_else(
            || {
                float_text(
                    number
                        .as_str()
                        .parse()
                        .expect("JSON numbers have valid floating-point syntax"),
                )
            },
            |integer| integer.to_string(),
        ),
    }
}

/// A float written as text with fourteen significant digits, in scientific notation outside
/// `1e-4..1e14`.
pub(super) fn float_text(value: f64) -> String {
    if !value.is_finite() {
        return if value.is_sign_negative() { "-INF" } else { "INF" }.to_owned();
    }

    let scientific = format!("{value:.13e}");
    let (mantissa, exponent) = scientific.split_once('e').expect("scientific notation has an exponent");
    let exponent: i32 = exponent.parse().expect("a floating-point exponent fits i32");
    if !(-4..14).contains(&exponent) {
        let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
        let fraction = if mantissa.contains('.') { "" } else { ".0" };
        return format!("{mantissa}{fraction}E{exponent:+}");
    }

    let places = usize::try_from(13 - exponent).expect("fixed notation has nonnegative precision");
    let fixed = format!("{value:.places$}");
    if fixed.contains('.') {
        fixed.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        fixed
    }
}

fn replace_placeholders(template: &str, parameters: &[(&str, String)]) -> String {
    let mut output = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find(':') {
        output.push_str(&rest[..start]);
        rest = &rest[start + 1..];
        let end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(rest.len());
        let name = &rest[..end];
        if let Some((_, value)) = parameters.iter().find(|(key, _)| *key == name) {
            output.push_str(value);
        } else {
            output.push(':');
            output.push_str(name);
        }
        rest = &rest[end..];
    }
    output.push_str(rest);
    output
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().collect::<String>() + chars.as_str()
    })
}

fn default(rule: &str) -> &'static str {
    match rule {
        "min_value" => "The :attribute field must be at least :min.",
        "max_value" => "The :attribute field must not be greater than :max.",
        "decimal" => "The :attribute field must have :decimal decimal places.",
        "multiple_of" => "The :attribute field must be a multiple of :value.",
        "gt" => "The :attribute field must be greater than :value.",
        "gte" => "The :attribute field must be greater than or equal to :value.",
        "lt" => "The :attribute field must be less than :value.",
        "lte" => "The :attribute field must be less than or equal to :value.",
        "date" | "datetime" => "The :attribute field must be a valid date.",
        "timezone" => "The :attribute field must be a valid timezone.",
        "date_format" => "The :attribute field must match the format :format.",
        "date_equals" => "The :attribute field must be a date equal to :date.",
        "after" => "The :attribute field must be a date after :date.",
        "after_or_equal" => "The :attribute field must be a date after or equal to :date.",
        "after_today" => "The :attribute field must be a date after today.",
        "today_or_after" => "The :attribute field must be a date after or equal to today.",
        "before_today" => "The :attribute field must be a date before today.",
        "today_or_before" => "The :attribute field must be a date before or equal to today.",
        "before" => "The :attribute field must be a date before :date.",
        "before_or_equal" => "The :attribute field must be a date before or equal to :date.",
        "min_length" => "The :attribute field must be at least :min characters.",
        "filled" => "The :attribute field must have a value.",
        "present" => "The :attribute field must be present.",
        "missing" => "The :attribute field must be missing.",
        "accepted" => "The :attribute field must be accepted.",
        "declined" => "The :attribute field must be declined.",
        "ascii" => "The :attribute field must only contain single-byte alphanumeric characters and symbols.",
        "alpha" => "The :attribute field must only contain letters.",
        "alpha_dash" => "The :attribute field must only contain letters, numbers, dashes, and underscores.",
        "alpha_num" => "The :attribute field must only contain letters and numbers.",
        "lowercase" => "The :attribute field must be lowercase.",
        "uppercase" => "The :attribute field must be uppercase.",
        "email" => "The :attribute field must be a valid email address.",
        "url" => "The :attribute field must be a valid URL.",
        "hex_color" => "The :attribute field must be a valid hexadecimal color.",
        "ip" => "The :attribute field must be a valid IP address.",
        "ipv4" => "The :attribute field must be a valid IPv4 address.",
        "ipv6" => "The :attribute field must be a valid IPv6 address.",
        "mac_address" => "The :attribute field must be a valid MAC address.",
        "json" => "The :attribute field must be a valid JSON string.",
        "uuid" => "The :attribute field must be a valid UUID.",
        "ulid" => "The :attribute field must be a valid ULID.",
        "regex" | "not_regex" => "The :attribute field format is invalid.",
        "base64" => "The :attribute field must be a valid Base64 string.",
        "digits" => "The :attribute field must be :digits digits.",
        "min_digits" => "The :attribute field must have at least :min digits.",
        "max_digits" => "The :attribute field must not have more than :max digits.",
        "accepted_if" => "The :attribute field must be accepted when :other is :value.",
        "declined_if" => "The :attribute field must be declined when :other is :value.",
        "present_if" => "The :attribute field must be present when :other is :value.",
        "present_unless" => "The :attribute field must be present unless :other is :value.",
        "missing_if" => "The :attribute field must be missing when :other is :value.",
        "missing_unless" => "The :attribute field must be missing unless :other is :value.",
        "required_unless" => "The :attribute field is required unless :other is in :values.",
        "prohibited_unless" => "The :attribute field is prohibited unless :other is in :values.",
        "required_with_all" => "The :attribute field is required when :values are present.",
        "required_without" => "The :attribute field is required when :values is not present.",
        "required_without_all" => "The :attribute field is required when none of :values are present.",
        "present_with" => "The :attribute field must be present when :values is present.",
        "present_with_all" => "The :attribute field must be present when :values are present.",
        "missing_with" => "The :attribute field must be missing when :values is present.",
        "missing_with_all" => "The :attribute field must be missing when :values are present.",
        "prohibits" => "The :attribute field prohibits :other from being present.",
        "starts_with" => "The :attribute field must start with one of the following: :values.",
        "ends_with" => "The :attribute field must end with one of the following: :values.",
        "doesnt_start_with" => "The :attribute field must not start with one of the following: :values.",
        "doesnt_end_with" => "The :attribute field must not end with one of the following: :values.",
        "one_of" | "not_one_of" | "selected" => "The selected :attribute is invalid.",
        "required_if_accepted" => "The :attribute field is required when :other is accepted.",
        "required_if_declined" => "The :attribute field is required when :other is declined.",
        "prohibited_if_accepted" => "The :attribute field is prohibited when :other is accepted.",
        "prohibited_if_declined" => "The :attribute field is prohibited when :other is declined.",
        "same" => "The :attribute field must match :other.",
        "different" => "The :attribute field and :other must be different.",
        "digits_between" => "The :attribute field must be between :min and :max digits.",
        "required" => "The :attribute field is required.",
        "string" => "The :attribute field must be a string.",
        "max_length" => "The :attribute field must not be greater than :max characters.",
        "max_bytes" => "The :attribute field must not be greater than :max bytes.",
        "min_items" => "The :attribute field must have at least :min items.",
        "max_items" => "The :attribute field must not have more than :max items.",
        "list" => "The :attribute field must be a list.",
        "allowed_keys" => "The :attribute field must only contain the following keys: :values.",
        "required_keys" => "The :attribute field must contain entries for: :values.",
        "contains" => "The :attribute field is missing a required value.",
        "doesnt_contain" => "The :attribute field must not contain any of the following: :values.",
        "distinct" => "The :attribute field has a duplicate value.",
        "required_if" => "The :attribute field is required when :other is :value.",
        "required_with" => "The :attribute field is required when :values is present.",
        "prohibited_if" => "The :attribute field is prohibited when :other is :value.",
        "confirmed" => "The :attribute field confirmation does not match.",
        "current_password" => "The password is incorrect.",
        "password_letters" => "The :attribute field must contain at least one letter.",
        "password_mixed_case" => "The :attribute field must contain at least one uppercase and one lowercase letter.",
        "password_numbers" => "The :attribute field must contain at least one number.",
        "password_symbols" => "The :attribute field must contain at least one symbol.",
        "unique" => "The :attribute has already been taken.",
        "exists" => "The selected :attribute is invalid.",
        "array" => "The :attribute field must be an array.",
        "integer" => "The :attribute field must be an integer.",
        "between" => "The :attribute field must be between :min and :max.",
        "numeric" => "The :attribute field must be a number.",
        "finite" => "The :attribute field must be a finite number.",
        "boolean" => "The :attribute field must be true or false.",
        "character" => "The :attribute field must be a single character.",
        "prohibited" => "The :attribute field is prohibited.",
        "file" => "The :attribute field must be a file.",
        "image" => "The :attribute field must be an image.",
        "mimes" => "The :attribute field must be a file of type: :values.",
        "extensions" => "The :attribute field must have one of the following extensions: :values.",
        "min_kilobytes" => "The :attribute field must be at least :min kilobytes.",
        "max_kilobytes" => "The :attribute field must not be greater than :max kilobytes.",
        _ => "The :attribute field is invalid.",
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn default_templates_match_classic_for_every_builtin_and_equivalent_decoder_error() {
        let defaults: std::collections::BTreeMap<String, String> = serde_json::from_str(include_str!(
            "../../../../tests/fixtures/validation-default-messages.json"
        ))
        .unwrap();
        for (rule, template) in defaults {
            assert_eq!(super::default(&rule), template, "{rule}");
        }
    }
}
