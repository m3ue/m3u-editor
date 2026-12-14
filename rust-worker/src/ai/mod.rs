//! The AI provider Settings > AI Copilot picks (`CopilotProvider` and `laravel/ai`'s drivers):
//! its model, key and URL, and a prompt or a conversation step (with tool calls) over the
//! provider's own API. Anthropic, Gemini and Ollama have their own; the OpenAI-compatible one
//! speaks OpenAI's chat completions at any base URL (`dialect` writes and reads each).

mod dialect;

use laravel::http::client;
use laravel::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::support::settings::GeneralSettings;

/// The providers Settings > AI Copilot offers. Anthropic, Gemini and Ollama speak their own APIs;
/// "OpenAI-compatible" is OpenAI or any server speaking its chat completions at a base URL of
/// the user's (OpenCode, OpenRouter, LM Studio, vLLM, ...).
pub const PROVIDERS: [(&str, &str); 4] = [
    ("openai", "OpenAI-compatible"),
    ("anthropic", "Anthropic"),
    ("gemini", "Google Gemini"),
    ("ollama", "Ollama (Local)"),
];

/// The providers whose base URL the user may change.
pub const CUSTOM_URL_PROVIDERS: [&str; 2] = ["openai", "ollama"];

/// The OpenAI-compatible providers the old panel listed on their own, saved settings may still
/// name: their base URL, default model and environment variables. Each now runs as
/// "OpenAI-compatible" at that URL, and Settings shows it that way.
struct Legacy {
    name: &'static str,
    url: &'static str,
    model: &'static str,
    key_env: &'static str,
    url_env: Option<&'static str>,
    keyless: bool,
}

const LEGACY: [Legacy; 9] = [
    Legacy {
        name: "opencode_zen",
        url: "https://opencode.ai/zen/v1",
        model: "gpt-5.4-mini",
        key_env: "OPENCODE_ZEN_API_KEY",
        url_env: Some("OPENCODE_ZEN_URL"),
        keyless: false,
    },
    Legacy {
        name: "opencode_go",
        url: "https://opencode.ai/inference/go/openai/v1",
        model: "deepseek-v4.1-flash",
        key_env: "OPENCODE_GO_API_KEY",
        url_env: Some("OPENCODE_GO_URL"),
        keyless: false,
    },
    Legacy {
        name: "mistral",
        url: "https://api.mistral.ai/v1",
        model: "mistral-large-latest",
        key_env: "MISTRAL_API_KEY",
        url_env: None,
        keyless: false,
    },
    Legacy {
        name: "groq",
        url: "https://api.groq.com/openai/v1",
        model: "llama-3.3-70b-versatile",
        key_env: "GROQ_API_KEY",
        url_env: None,
        keyless: false,
    },
    Legacy {
        name: "deepseek",
        url: "https://api.deepseek.com",
        model: "deepseek-v4-flash",
        key_env: "DEEPSEEK_API_KEY",
        url_env: None,
        keyless: false,
    },
    Legacy {
        name: "xai",
        url: "https://api.x.ai/v1",
        model: "grok-3",
        key_env: "XAI_API_KEY",
        url_env: None,
        keyless: false,
    },
    Legacy {
        name: "minimax",
        url: "https://api.minimax.io/v1",
        model: "MiniMax-M2.7",
        key_env: "MINIMAX_API_KEY",
        url_env: Some("MINIMAX_URL"),
        keyless: false,
    },
    Legacy {
        name: "openrouter",
        url: "https://openrouter.ai/api/v1",
        model: "openai/gpt-5.4",
        key_env: "OPENROUTER_API_KEY",
        url_env: None,
        keyless: false,
    },
    Legacy {
        name: "unsloth_studio",
        url: "http://localhost:8888/v1",
        model: "default",
        key_env: "UNSLOTH_STUDIO_API_KEY",
        url_env: Some("UNSLOTH_STUDIO_URL"),
        keyless: true,
    },
];

fn legacy(provider: &str) -> Option<&'static Legacy> {
    LEGACY.iter().find(|legacy| legacy.name == provider)
}

/// OpenAI's own API, which the OpenAI-compatible provider calls unless given another URL.
const OPENAI_URL: &str = "https://api.openai.com/v1";

/// The OpenCode Go base URL a user may paste, which `normalizeUrl()` completes.
const OPENCODE_GO_BASE_URL: &str = "https://opencode.ai/inference/go";

/// How long a prompt may take: models think for a while on a long answer.
const TIMEOUT_SECONDS: i64 = 120;

/// The model a provider uses unless Settings names one.
pub fn default_model(provider: Option<&str>) -> &'static str {
    match provider {
        Some("anthropic") => "claude-sonnet-4-6",
        Some("gemini") => "gemini-2.5-flash",
        Some("ollama") => "llama3",
        Some(name) => legacy(name).map_or("gpt-5.4-mini", |legacy| legacy.model),
        None => "gpt-5.4-mini",
    }
}

/// The base URL a provider uses unless Settings (or the environment) gives another.
pub fn default_url(provider: Option<&str>) -> &'static str {
    match provider {
        Some("anthropic") => "https://api.anthropic.com/v1",
        Some("gemini") => "https://generativelanguage.googleapis.com/v1beta",
        Some("ollama") => "http://localhost:11434",
        Some(name) => legacy(name).map_or(OPENAI_URL, |legacy| legacy.url),
        None => OPENAI_URL,
    }
}

/// Whether a provider needs an API key at `url` (its base URL, else its default): Ollama
/// doesn't, and an OpenAI-compatible server only does at OpenAI's own API (a self-hosted
/// one may not ask for any).
pub fn requires_api_key(provider: Option<&str>, url: Option<&str>) -> bool {
    match provider {
        Some("ollama") => false,
        Some("anthropic" | "gemini") | None => true,
        Some(name) if legacy(name).is_some_and(|legacy| legacy.keyless) => false,
        Some(name) => {
            let url = url
                .map(str::trim)
                .filter(|url| !url.is_empty())
                .unwrap_or(default_url(Some(name)));
            url.trim_end_matches('/') == default_url(Some(name))
        }
    }
}

/// The environment variables `config/ai.php` reads a provider's key and URL from.
fn env_names(provider: &str) -> (&'static str, Option<&'static str>) {
    match provider {
        "anthropic" => ("ANTHROPIC_API_KEY", None),
        "gemini" => ("GEMINI_API_KEY", None),
        "ollama" => ("OLLAMA_API_KEY", Some("OLLAMA_BASE_URL")),
        name => legacy(name).map_or(("OPENAI_API_KEY", Some("OPENAI_URL")), |legacy| {
            (legacy.key_env, legacy.url_env)
        }),
    }
}

/// What Settings shows for an old panel's OpenAI-compatible provider saved by name:
/// "OpenAI-compatible" at its base URL, with its default model. `None` for any other provider.
pub fn as_offered(
    provider: Option<&str>,
    model: Option<String>,
    url: Option<String>,
) -> Option<(&'static str, String, String)> {
    let legacy = legacy(provider?)?;
    Some((
        "openai",
        filled(model).unwrap_or_else(|| legacy.model.to_owned()),
        filled(url).unwrap_or_else(|| legacy.url.to_owned()),
    ))
}

fn filled(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// The provider, model, key and URL a prompt goes to.
#[derive(Debug, Clone, PartialEq)]
pub struct Provider {
    pub name: String,
    pub model: String,
    pub key: Option<String>,
    pub url: String,
}

impl Provider {
    /// The configured provider (`applyCopilotApiKeyFromSettings()`): the saved key and URL,
    /// else the environment's, else the provider's default. `None` until a provider is picked.
    pub fn configured(settings: &GeneralSettings) -> Option<Self> {
        let name = filled(settings.string("copilot_provider"))?;
        let (key_env, url_env) = env_names(&name);
        let key = filled(settings.string("copilot_api_key")).or_else(|| filled(std::env::var(key_env).ok()));
        let url = filled(settings.string("copilot_url"))
            .filter(|_| CUSTOM_URL_PROVIDERS.contains(&name.as_str()) || legacy(&name).is_some())
            .map(|url| match url.trim_end_matches('/') {
                OPENCODE_GO_BASE_URL => default_url(Some("opencode_go")).to_owned(),
                _ => url,
            })
            .or_else(|| url_env.and_then(|env| filled(std::env::var(env).ok())))
            .unwrap_or_else(|| default_url(Some(&name)).to_owned());
        let model = filled(settings.string("copilot_model")).unwrap_or_else(|| default_model(Some(&name)).to_owned());
        Some(Self { name, model, key, url })
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}/{}", self.url.trim_end_matches('/'), path.trim_start_matches('/'))
    }

    /// `agent($system)->prompt($user)`: the model's answer as text.
    pub async fn prompt(&self, system: &str, user: &str) -> laravel::Result<String> {
        Ok(self.chat(system, &[Message::User(user.to_owned())], &[]).await?.text)
    }

    /// One step of a conversation: the model's answer to `messages`, which may call `tools`
    /// instead of (or as well as) answering in text.
    pub async fn chat(&self, system: &str, messages: &[Message], tools: &[ToolSpec]) -> laravel::Result<Reply> {
        match self.name.as_str() {
            "anthropic" => {
                let mut request = client::post(self.endpoint("messages"))
                    .header("anthropic-version", "2023-06-01")
                    .timeout(TIMEOUT_SECONDS.seconds());
                if let Some(key) = &self.key {
                    request = request.header("x-api-key", key);
                }
                let mut payload = json!({
                    "model": self.model,
                    "max_tokens": 8192,
                    "system": system,
                    "messages": dialect::anthropic_messages(messages),
                });
                if !tools.is_empty() {
                    payload["tools"] = tools
                        .iter()
                        .map(|tool| json!({"name": tool.name, "description": tool.description, "input_schema": tool.parameters}))
                        .collect();
                }
                Ok(dialect::anthropic_reply(&send(request, payload).await?))
            }
            "gemini" => {
                let mut request = client::post(self.endpoint(&format!("models/{}:generateContent", self.model)))
                    .timeout(TIMEOUT_SECONDS.seconds());
                if let Some(key) = &self.key {
                    request = request.header("x-goog-api-key", key);
                }
                let mut payload = json!({
                    "systemInstruction": {"parts": [{"text": system}]},
                    "contents": dialect::gemini_contents(messages),
                });
                if !tools.is_empty() {
                    payload["tools"] = json!([{"functionDeclarations": tools.iter().map(dialect::gemini_declaration).collect::<Vec<_>>()}]);
                }
                Ok(dialect::gemini_reply(&send(request, payload).await?))
            }
            "ollama" => {
                let mut payload = json!({
                    "model": self.model,
                    "stream": false,
                    "messages": dialect::chat_messages(system, messages, false),
                });
                if !tools.is_empty() {
                    payload["tools"] = dialect::function_tools(tools);
                }
                let body = send(self.authorized(client::post(self.endpoint("api/chat"))), payload).await?;
                Ok(dialect::ollama_reply(&body))
            }
            _ => {
                let mut request = self.authorized(client::post(self.endpoint("chat/completions")));
                if self.url.contains("opencode.ai/inference/go") {
                    // `requestHeaders()`: OpenCode Go wants a session per conversation
                    request = request.header("x-opencode-session", laravel::str::uuid().to_string());
                }
                let mut payload =
                    json!({"model": self.model, "messages": dialect::chat_messages(system, messages, true)});
                if !tools.is_empty() {
                    payload["tools"] = dialect::function_tools(tools);
                }
                Ok(dialect::completions_reply(&send(request, payload).await?))
            }
        }
    }

    fn authorized(&self, request: client::PendingRequest) -> client::PendingRequest {
        let request = request.timeout(TIMEOUT_SECONDS.seconds());
        match &self.key {
            Some(key) => request.header("Authorization", format!("Bearer {key}")),
            None => request,
        }
    }
}

/// A message of a conversation, as the providers' dialects each write it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", content = "message", rename_all = "snake_case")]
pub enum Message {
    User(String),
    Assistant {
        text: String,
        tool_calls: Vec<ToolCall>,
    },
    /// A tool's answer to the assistant's call of the same `call_id`.
    Tool {
        call_id: String,
        name: String,
        content: String,
    },
}

/// The assistant's call of a tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
    /// Gemini's thought signature, which must go back with the call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

/// A tool the model may call: its name, what it does, and its arguments' JSON schema (an object).
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// The model's answer to one step.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reply {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub input_tokens: i64,
    pub output_tokens: i64,
}

/// Posts `payload`, answering the response's JSON, or an error with the provider's message.
async fn send(request: client::PendingRequest, payload: Value) -> laravel::Result<Value> {
    let response = match request.accept_json().json(&payload).await {
        Ok(response) => response,
        Err(error) => {
            return Err(laravel::Error::msg(format!(
                "The AI provider couldn't be reached: {error}"
            )));
        }
    };
    let body = response.json::<Value>().unwrap_or(Value::Null);
    if response.successful() {
        return Ok(body);
    }
    let message = body["error"]["message"]
        .as_str()
        .or_else(|| body["error"].as_str())
        .or_else(|| body["message"].as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| String::from_utf8_lossy(response.bytes()).chars().take(300).collect());
    Err(laravel::Error::msg(format!(
        "The AI provider answered {}: {message}",
        response.status().as_u16()
    )))
}
