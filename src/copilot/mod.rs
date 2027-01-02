//! The AI Copilot (the old panel's `filament-copilot`): a chat whose assistant answers over the
//! provider Settings > AI Copilot picks (`crate::ai::Provider`), calling the tools `tools` lists.
//! `agent` runs a turn on the AI SDK's agent loop (the model's steps and the tools they call,
//! pausing for the user's approval or answer) and keeps it in the `copilot_*` tables, so the conversations the old panel
//! kept carry on.

pub mod agent;
pub mod docs;
pub mod tools;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use crate::ai::Provider;
use crate::models::User;
use crate::support::settings::GeneralSettings;

/// The Copilot's provider, while it's switched on and ready (`buildCopilotPlugin()`'s
/// `isConfigured`): a provider picked, and a key where it needs one.
pub fn configured(settings: &GeneralSettings) -> Option<Provider> {
    if !settings.bool("copilot_enabled", false) {
        return None;
    }
    let provider = Provider::configured(settings)?;
    if crate::ai::requires_api_key(Some(&provider.name), Some(&provider.url)) && provider.key.is_none() {
        return None;
    }
    Some(provider)
}

/// Whether `user` may chat with the Copilot (`EnsureUserCanUseCopilot`).
pub fn available_to(user: &User, settings: &GeneralSettings) -> bool {
    configured(settings).is_some() && user.has_permission("use_ai_copilot")
}

/// What a tool runs for: the signed-in user and the editor's settings.
pub struct Context {
    pub user: User,
    pub settings: GeneralSettings,
}

/// A tool the model may call (`BaseTool`).
pub trait Tool: Send + Sync {
    /// The name the model calls it by.
    fn name(&self) -> &'static str;

    /// What the chat shows while it runs.
    fn label(&self) -> &'static str;

    fn description(&self, context: &Context) -> String;

    /// Its arguments, as a JSON schema object (`schema()`).
    fn parameters(&self, context: &Context) -> Value;

    /// Why the user must approve this call before it runs (`needsApproval()`), or `None` for a
    /// call that runs straight away.
    fn approval(&self, _arguments: &Value) -> Option<String> {
        None
    }

    fn run<'a>(&'a self, context: &'a Context, arguments: Value) -> BoxFuture<'a, laravel::Result<String>>;
}

/// A JSON schema object of `properties`, the `required` ones named.
pub fn schema(properties: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": properties, "required": required})
}

/// A string argument, trimmed (empty as `None`).
pub fn string(arguments: &Value, name: &str) -> Option<String> {
    match &arguments[name] {
        Value::String(text) => Some(text.trim().to_owned()).filter(|text| !text.is_empty()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// An integer argument, which models send as a number or as text.
pub fn integer(arguments: &Value, name: &str) -> Option<i64> {
    match &arguments[name] {
        Value::Number(number) => number.as_i64().or_else(|| number.as_f64().map(|float| float as i64)),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// A list of positive integer arguments (a JSON array or a single value).
pub fn integers(arguments: &Value, name: &str) -> Vec<i64> {
    match &arguments[name] {
        Value::Array(values) => values
            .iter()
            .filter_map(|value| integer(&json!({ "id": value }), "id"))
            .filter(|id| *id > 0)
            .collect(),
        Value::Null => Vec::new(),
        other => integer(&json!({ "id": other }), "id")
            .filter(|id| *id > 0)
            .into_iter()
            .collect(),
    }
}

/// A JSON argument the PHP tools took as JSON text (`data`, `where`), which models also send as
/// the value itself.
pub fn json_argument(arguments: &Value, name: &str) -> Option<Value> {
    match &arguments[name] {
        Value::Null => None,
        Value::String(text) if text.trim().is_empty() => None,
        Value::String(text) => serde_json::from_str(text).ok(),
        other => Some(other.clone()),
    }
}
