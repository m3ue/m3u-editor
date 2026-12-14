//! The AI provider Settings > AI Copilot picks (`CopilotProvider` and `laravel/ai`'s drivers):
//! its model, key and URL, and a one-shot prompt over the provider's own API. Anthropic, Gemini
//! and Ollama have their own; every other provider speaks OpenAI's chat completions.

use laravel::http::client;
use laravel::prelude::*;
use serde_json::{Value, json};

use crate::support::settings::GeneralSettings;

/// `CopilotProvider::options()`.
pub const PROVIDERS: [(&str, &str); 13] = [
    ("openai", "OpenAI"),
    ("opencode_zen", "OpenCode Zen"),
    ("opencode_go", "OpenCode Go"),
    ("anthropic", "Anthropic"),
    ("gemini", "Google Gemini"),
    ("mistral", "Mistral"),
    ("groq", "Groq"),
    ("deepseek", "DeepSeek"),
    ("xai", "xAI (Grok)"),
    ("minimax", "MiniMax"),
    ("openrouter", "OpenRouter"),
    ("ollama", "Ollama (Local)"),
    ("unsloth_studio", "Unsloth Studio (Local)"),
];

/// `CopilotProvider::supportsCustomUrl()`.
pub const CUSTOM_URL_PROVIDERS: [&str; 6] = [
    "openai",
    "opencode_zen",
    "opencode_go",
    "ollama",
    "minimax",
    "unsloth_studio",
];

/// The OpenCode Go base URL a user may paste, which `normalizeUrl()` completes.
const OPENCODE_GO_BASE_URL: &str = "https://opencode.ai/inference/go";

/// How long a prompt may take: models think for a while on a long answer.
const TIMEOUT_SECONDS: i64 = 120;

/// `CopilotProvider::defaultModel()`.
pub fn default_model(provider: Option<&str>) -> &'static str {
    match provider {
        Some("anthropic") => "claude-sonnet-4-6",
        Some("gemini") => "gemini-2.5-flash",
        Some("mistral") => "mistral-large-latest",
        Some("groq") => "llama-3.3-70b-versatile",
        Some("deepseek") => "deepseek-v4-flash",
        Some("opencode_go") => "deepseek-v4.1-flash",
        Some("xai") => "grok-3",
        Some("minimax") => "MiniMax-M2.7",
        Some("openrouter") => "openai/gpt-5.4",
        Some("ollama") => "llama3",
        Some("unsloth_studio") => "default",
        _ => "gpt-5.4-mini",
    }
}

/// `CopilotProvider::defaultUrl()`.
pub fn default_url(provider: Option<&str>) -> &'static str {
    match provider {
        Some("ollama") => "http://localhost:11434",
        Some("unsloth_studio") => "http://localhost:8888/v1",
        Some("minimax") => "https://api.minimax.io/v1",
        Some("opencode_zen") => "https://opencode.ai/zen/v1",
        Some("opencode_go") => "https://opencode.ai/inference/go/openai/v1",
        _ => "https://api.openai.com/v1",
    }
}

/// `CopilotProvider::requiresApiKey()`.
pub fn requires_api_key(provider: Option<&str>) -> bool {
    !matches!(provider, Some("ollama" | "unsloth_studio"))
}

/// The environment variables `config/ai.php` reads a provider's key and URL from.
fn env_names(provider: &str) -> (&'static str, Option<&'static str>) {
    match provider {
        "anthropic" => ("ANTHROPIC_API_KEY", None),
        "gemini" => ("GEMINI_API_KEY", None),
        "mistral" => ("MISTRAL_API_KEY", None),
        "groq" => ("GROQ_API_KEY", None),
        "deepseek" => ("DEEPSEEK_API_KEY", None),
        "xai" => ("XAI_API_KEY", None),
        "openrouter" => ("OPENROUTER_API_KEY", None),
        "minimax" => ("MINIMAX_API_KEY", Some("MINIMAX_URL")),
        "ollama" => ("OLLAMA_API_KEY", Some("OLLAMA_BASE_URL")),
        "opencode_zen" => ("OPENCODE_ZEN_API_KEY", Some("OPENCODE_ZEN_URL")),
        "opencode_go" => ("OPENCODE_GO_API_KEY", Some("OPENCODE_GO_URL")),
        "unsloth_studio" => ("UNSLOTH_STUDIO_API_KEY", Some("UNSLOTH_STUDIO_URL")),
        _ => ("OPENAI_API_KEY", Some("OPENAI_URL")),
    }
}

/// The base URL of a provider without a custom one (the drivers' own).
fn fixed_url(provider: &str) -> Option<&'static str> {
    match provider {
        "anthropic" => Some("https://api.anthropic.com/v1"),
        "gemini" => Some("https://generativelanguage.googleapis.com/v1beta"),
        "mistral" => Some("https://api.mistral.ai/v1"),
        "groq" => Some("https://api.groq.com/openai/v1"),
        "deepseek" => Some("https://api.deepseek.com"),
        "xai" => Some("https://api.x.ai/v1"),
        "openrouter" => Some("https://openrouter.ai/api/v1"),
        _ => None,
    }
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
        let url = fixed_url(&name)
            .map(str::to_owned)
            .or_else(|| {
                filled(settings.string("copilot_url"))
                    .filter(|_| CUSTOM_URL_PROVIDERS.contains(&name.as_str()))
                    .map(|url| match name.as_str() {
                        "opencode_go" if url.trim_end_matches('/') == OPENCODE_GO_BASE_URL => {
                            default_url(Some("opencode_go")).to_owned()
                        }
                        _ => url,
                    })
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
        match self.name.as_str() {
            "anthropic" => {
                let mut request = client::post(self.endpoint("messages"))
                    .header("anthropic-version", "2023-06-01")
                    .timeout(TIMEOUT_SECONDS.seconds());
                if let Some(key) = &self.key {
                    request = request.header("x-api-key", key);
                }
                let body = send(
                    request,
                    json!({
                        "model": self.model,
                        "max_tokens": 8192,
                        "system": system,
                        "messages": [{"role": "user", "content": user}],
                    }),
                )
                .await?;
                Ok(joined(&body["content"], "text"))
            }
            "gemini" => {
                let mut request = client::post(self.endpoint(&format!("models/{}:generateContent", self.model)))
                    .timeout(TIMEOUT_SECONDS.seconds());
                if let Some(key) = &self.key {
                    request = request.header("x-goog-api-key", key);
                }
                let body = send(
                    request,
                    json!({
                        "systemInstruction": {"parts": [{"text": system}]},
                        "contents": [{"role": "user", "parts": [{"text": user}]}],
                    }),
                )
                .await?;
                Ok(joined(&body["candidates"][0]["content"]["parts"], "text"))
            }
            "ollama" => {
                let body = send(
                    self.authorized(client::post(self.endpoint("api/chat"))),
                    json!({"model": self.model, "stream": false, "messages": messages(system, user)}),
                )
                .await?;
                Ok(body["message"]["content"].as_str().unwrap_or_default().to_owned())
            }
            _ => {
                let mut request = self.authorized(client::post(self.endpoint("chat/completions")));
                if self.name == "opencode_go" {
                    // `requestHeaders()`: OpenCode Go wants a session per conversation
                    request = request.header("x-opencode-session", laravel::str::uuid().to_string());
                }
                let body = send(
                    request,
                    json!({"model": self.model, "messages": messages(system, user)}),
                )
                .await?;
                Ok(body["choices"][0]["message"]["content"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned())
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

fn messages(system: &str, user: &str) -> Value {
    json!([{"role": "system", "content": system}, {"role": "user", "content": user}])
}

/// The `field` of each part, joined (Anthropic's content blocks, Gemini's parts).
fn joined(parts: &Value, field: &str) -> String {
    parts
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|part| part[field].as_str())
        .collect()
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
