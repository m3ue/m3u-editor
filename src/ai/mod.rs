//! The AI provider Settings > AI Copilot picks (`CopilotProvider`): its model, key and URL, as
//! the framework's AI SDK runs it (`Provider::target`, a runtime provider), and a prompt to it.
//! Anthropic and Gemini have their own drivers; Ollama and the OpenAI-compatible one speak
//! OpenAI's chat completions at a base URL.

use laravel::ai::{self, AnonymousAgent, PendingPrompt, ProviderError, ProviderTarget};
use laravel::config::ai::{Anthropic, Gemini, OpenAiCompatible};
use laravel::prelude::*;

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

/// How long a prompt, or a Copilot turn up to its answer or next approval, may take by default:
/// models think for a while on a long answer.
pub const DEFAULT_TIMEOUT_SECONDS: i64 = 120;
/// The shortest request timeout allowed in Settings > AI Copilot.
pub const MIN_TIMEOUT_SECONDS: i64 = 10;
/// The longest request timeout allowed in Settings > AI Copilot (30 minutes).
pub const MAX_TIMEOUT_SECONDS: i64 = 1800;

/// Parse and clamp `copilot_timeout_seconds`, falling back to `DEFAULT_TIMEOUT_SECONDS`.
pub fn timeout_from_value(value: Option<&serde_json::Value>) -> i64 {
    let raw = match value {
        Some(serde_json::Value::Number(number)) => number.as_i64(),
        Some(serde_json::Value::String(text)) => text.trim().parse::<i64>().ok(),
        _ => None,
    };
    match raw {
        Some(seconds) if seconds > 0 => seconds.clamp(MIN_TIMEOUT_SECONDS, MAX_TIMEOUT_SECONDS),
        _ => DEFAULT_TIMEOUT_SECONDS,
    }
}

/// The configured request timeout in seconds (`copilot_timeout_seconds`).
pub fn timeout_seconds(settings: &GeneralSettings) -> i64 {
    timeout_from_value(settings.value("copilot_timeout_seconds"))
}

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
    pub timeout_seconds: i64,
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
        let timeout_seconds = timeout_seconds(settings);
        Some(Self {
            name,
            model,
            key,
            url,
            timeout_seconds,
        })
    }

    /// The provider as the AI SDK runs it: Anthropic's messages, Gemini's interactions, and the
    /// chat completions of Ollama (at its `/v1`) or any OpenAI-compatible server.
    pub fn target(&self) -> ProviderTarget {
        match self.name.as_str() {
            "anthropic" => {
                let config = Anthropic::default().base_url(&self.url);
                match &self.key {
                    Some(key) => config.api_key(key).into(),
                    None => config.into(),
                }
            }
            "gemini" => {
                let config = Gemini::default().base_url(&self.url);
                match &self.key {
                    Some(key) => config.api_key(key).into(),
                    None => config.into(),
                }
            }
            "ollama" => self.compatible(&ollama_url(&self.url)).into(),
            _ => {
                let config = self.compatible(&self.url);
                if self.url.contains("opencode.ai/inference/go") {
                    // `requestHeaders()`: OpenCode Go wants a session per conversation
                    config
                        .header("x-opencode-session", laravel::str::uuid().to_string())
                        .into()
                } else {
                    config.into()
                }
            }
        }
    }

    fn compatible(&self, url: &str) -> OpenAiCompatible {
        let config = OpenAiCompatible::new(url).default_model(&self.model);
        match &self.key {
            Some(key) => config.api_key(key),
            None => config,
        }
    }

    /// `agent($instructions)` on this provider's model.
    pub fn agent(&self, instructions: impl Into<String>) -> PendingPrompt<AnonymousAgent> {
        let agent = ai::agent(instructions)
            .provider(self.target())
            .model(self.model.as_str())
            .timeout(self.timeout_seconds.seconds());
        match self.name.as_str() {
            "anthropic" => agent.max_tokens(8192),
            _ => agent,
        }
    }

    /// `agent($system)->prompt($user)`: the model's answer as text.
    pub async fn prompt(&self, system: &str, user: &str) -> laravel::Result<String> {
        match self.agent(system).prompt(user).await {
            Ok(response) => Ok(response.text),
            Err(error) => Err(described(error)),
        }
    }

    /// The tokens the model takes at once, or `None` when its provider doesn't say or can't be
    /// reached. Ollama loads a model with less than it was made for unless told otherwise, and
    /// cuts a longer prompt short, so there it's what the model is loaded with.
    pub async fn context_window(&self) -> Option<i64> {
        use laravel::http::client;
        let timeout = 3.seconds();
        match self.name.as_str() {
            "ollama" => {
                let base = self.url.trim_end_matches('/');
                let base = base.strip_suffix("/v1").unwrap_or(base);
                let key = self.key.as_deref().filter(|key| !key.is_empty());
                let mut running = client::get(format!("{base}/api/ps")).timeout(timeout);
                let mut show = client::post(format!("{base}/api/show"))
                    .timeout(timeout)
                    .json(serde_json::json!({ "model": self.model }));
                if let Some(key) = key {
                    running = running.token(key);
                    show = show.token(key);
                }
                let response = running.send().await.ok()?;
                let body: serde_json::Value = response.json().unwrap_or_default();
                if let Some(loaded) = parse_ollama_loaded_context(&body, &self.model) {
                    return Some(loaded);
                }
                let response = show.send().await.ok()?;
                parse_ollama_num_ctx(&response.json().ok()?)
            }
            "gemini" => {
                let key = self.key.as_deref().filter(|key| !key.is_empty())?;
                let base = self.url.trim_end_matches('/');
                let response = client::get(format!("{base}/models/{}", self.model))
                    .header("x-goog-api-key", key)
                    .timeout(timeout)
                    .send()
                    .await
                    .ok()?;
                if !response.successful() {
                    return None;
                }
                let body: serde_json::Value = response.json().ok()?;
                parse_gemini_context_window(&body)
            }
            "anthropic" => None,
            _ => {
                let base = self.url.trim_end_matches('/');
                let mut req = client::get(format!("{base}/models")).timeout(timeout);
                if let Some(key) = &self.key
                    && !key.is_empty()
                {
                    req = req.token(key);
                }
                let response = req.send().await.ok()?;
                if !response.successful() {
                    return None;
                }
                let body: serde_json::Value = response.json().ok()?;
                parse_openai_context_window(&body, &self.model)
            }
        }
    }
}

fn positive_i64(value: Option<&serde_json::Value>) -> Option<i64> {
    value.and_then(serde_json::Value::as_i64).filter(|n| *n > 0)
}

/// The context a running model is loaded with (`/api/ps`), which lists `llama3` as `llama3:latest`.
fn parse_ollama_loaded_context(body: &serde_json::Value, model: &str) -> Option<i64> {
    let model = if model.contains(':') {
        model.to_owned()
    } else {
        format!("{model}:latest")
    };
    let running = body.get("models")?.as_array()?;
    let entry = running.iter().find(|entry| entry["name"] == model.as_str())?;
    positive_i64(entry.get("context_length"))
}

/// The context a model's own parameters ask for (`/api/show`).
fn parse_ollama_num_ctx(body: &serde_json::Value) -> Option<i64> {
    body.get("parameters")?
        .as_str()?
        .lines()
        .find_map(|line| line.trim().strip_prefix("num_ctx"))
        .and_then(|value| value.trim().parse().ok())
        .filter(|tokens| *tokens > 0)
}

fn parse_gemini_context_window(body: &serde_json::Value) -> Option<i64> {
    positive_i64(body.get("inputTokenLimit"))
}

fn parse_openai_context_window(body: &serde_json::Value, model: &str) -> Option<i64> {
    let entries = body.get("data").and_then(serde_json::Value::as_array)?;
    let entry = entries
        .iter()
        .find(|item| item.get("id").and_then(serde_json::Value::as_str) == Some(model))?;
    positive_i64(entry.get("context_length"))
        .or_else(|| positive_i64(entry.get("max_context_length")))
        .or_else(|| positive_i64(entry.get("context_window")))
}

/// Ollama's OpenAI-compatible API, under `/v1` of the server's URL (which Settings saves without it).
fn ollama_url(url: &str) -> String {
    let url = url.trim_end_matches('/');
    if url.ends_with("/v1") {
        url.to_owned()
    } else {
        format!("{url}/v1")
    }
}

fn is_timeout(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("timed out") || lower.contains("timeout")
}

/// A provider's error as the chat and the forms show it, with the status it answered.
pub fn described(error: laravel::Error) -> laravel::Error {
    match error.downcast_ref::<ProviderError>() {
        Some(ProviderError {
            status: Some(status),
            message,
            ..
        }) => laravel::Error::msg(format!("The AI provider answered {status}: {message}")),
        Some(ProviderError { message, .. }) if is_timeout(message) => laravel::Error::msg(format!(
            "The AI request timed out. If you're using a local AI model, try increasing Request Timeout in Settings > AI Copilot. ({message})"
        )),
        Some(ProviderError { message, .. }) => {
            laravel::Error::msg(format!("The AI provider couldn't be reached: {message}"))
        }
        None => {
            let message = error.to_string();
            if is_timeout(&message) {
                laravel::Error::msg(format!(
                    "The AI request timed out. If you're using a local AI model, try increasing Request Timeout in Settings > AI Copilot. ({message})"
                ))
            } else {
                error
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ollama_runs_at_the_v1_of_its_saved_url() {
        assert_eq!(ollama_url("http://localhost:11434"), "http://localhost:11434/v1");
        assert_eq!(ollama_url("http://ollama:11434/"), "http://ollama:11434/v1");
        assert_eq!(ollama_url("http://ollama:11434/v1/"), "http://ollama:11434/v1");
    }

    #[test]
    fn parses_context_windows() {
        let running = serde_json::json!({
            "models": [
                { "name": "qwen3:8b", "context_length": 4096 },
                { "name": "llama3:latest", "context_length": 8192 },
            ]
        });
        assert_eq!(parse_ollama_loaded_context(&running, "qwen3:8b"), Some(4096));
        assert_eq!(parse_ollama_loaded_context(&running, "llama3"), Some(8192));
        assert_eq!(parse_ollama_loaded_context(&running, "qwen3"), None);

        let asked = serde_json::json!({
            "parameters": "temperature 0.7\nnum_ctx                        65536\n",
            "model_info": { "qwen3.context_length": 40960 }
        });
        assert_eq!(parse_ollama_num_ctx(&asked), Some(65536));
        // What the model was made for isn't what it's loaded with
        let made_for = serde_json::json!({ "model_info": { "qwen3.context_length": 40960 } });
        assert_eq!(parse_ollama_num_ctx(&made_for), None);

        let gemini = serde_json::json!({ "inputTokenLimit": 1048576 });
        assert_eq!(parse_gemini_context_window(&gemini), Some(1048576));

        let openai = serde_json::json!({
            "data": [
                { "id": "other", "context_length": 8192 },
                { "id": "my-model", "context_length": 131072 }
            ]
        });
        assert_eq!(parse_openai_context_window(&openai, "my-model"), Some(131072));
        assert_eq!(parse_openai_context_window(&openai, "missing"), None);
    }

    #[test]
    fn timeout_falls_back_and_clamps() {
        assert_eq!(timeout_from_value(None), DEFAULT_TIMEOUT_SECONDS);
        assert_eq!(
            timeout_from_value(Some(&serde_json::Value::Null)),
            DEFAULT_TIMEOUT_SECONDS
        );
        assert_eq!(timeout_from_value(Some(&serde_json::json!(0))), DEFAULT_TIMEOUT_SECONDS);
        assert_eq!(
            timeout_from_value(Some(&serde_json::json!(-5))),
            DEFAULT_TIMEOUT_SECONDS
        );
        assert_eq!(timeout_from_value(Some(&serde_json::json!(3))), MIN_TIMEOUT_SECONDS);
        assert_eq!(timeout_from_value(Some(&serde_json::json!(9999))), MAX_TIMEOUT_SECONDS);
        assert_eq!(timeout_from_value(Some(&serde_json::json!(" 300 "))), 300);
        assert_eq!(
            timeout_from_value(Some(&serde_json::json!("abc"))),
            DEFAULT_TIMEOUT_SECONDS
        );
    }

    #[test]
    fn described_timeout_mentions_settings() {
        let error = described(laravel::Error::msg("operation timed out"));
        let message = error.to_string();
        assert!(message.contains("Request Timeout in Settings > AI Copilot"));
        assert!(message.contains("operation timed out"));
    }
}
