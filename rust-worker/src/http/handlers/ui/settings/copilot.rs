//! Settings > AI Copilot (`ManageCopilotSettings`): the assistant's provider, prompt, tools and
//! quick actions.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel::validation::Sometimes;
use serde_json::{Value, json};

use super::{Changes, SettingsPage, admin, hidden_pages, stored};
use crate::http::handlers::ui::resource::{Field, Form, FormSection, FormTab, Method};
use crate::models::User;
use crate::support::settings::GeneralSettings;

/// `CopilotProvider::options()`.
const PROVIDERS: [(&str, &str); 13] = [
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

/// `CopilotProvider::defaultModel()`.
fn default_model(provider: Option<&str>) -> &'static str {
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
fn default_url(provider: Option<&str>) -> &'static str {
    match provider {
        Some("ollama") => "http://localhost:11434",
        Some("unsloth_studio") => "http://localhost:8888/v1",
        Some("minimax") => "https://api.minimax.io/v1",
        Some("opencode_zen") => "https://opencode.ai/zen/v1",
        Some("opencode_go") => "https://opencode.ai/inference/go/openai/v1",
        _ => "https://api.openai.com/v1",
    }
}

/// `CopilotProvider::supportsCustomUrl()`.
const CUSTOM_URL_PROVIDERS: [&str; 6] = [
    "openai",
    "opencode_zen",
    "opencode_go",
    "ollama",
    "minimax",
    "unsloth_studio",
];

/// `CopilotProvider::requiresApiKey()`.
fn requires_api_key(provider: Option<&str>) -> bool {
    !matches!(provider, Some("ollama" | "unsloth_studio"))
}

/// The global tools a user may turn on, by their PHP class (as they're saved).
const GLOBAL_TOOLS: [(&str, &str); 11] = [
    ("App\\Filament\\CopilotTools\\SearchDocsTool", "Search Documentation"),
    (
        "App\\Filament\\CopilotTools\\EpgMappingStateTool",
        "EPG Mapper: Mapping State",
    ),
    (
        "App\\Filament\\CopilotTools\\EpgChannelMatcherTool",
        "EPG Mapper: Channel Matcher",
    ),
    (
        "App\\Filament\\CopilotTools\\EpgMappingApplyTool",
        "EPG Mapper: Apply Mappings",
    ),
    (
        "App\\Filament\\CopilotTools\\GetDatabaseSchemaTool",
        "Database: Get Schema",
    ),
    (
        "App\\Filament\\CopilotTools\\ExecuteDatabaseQueryTool",
        "Database: Execute Query",
    ),
    ("App\\Filament\\CopilotTools\\DvrOverviewTool", "DVR: Overview"),
    ("App\\Filament\\CopilotTools\\DvrScheduleTool", "DVR: Schedule"),
    (
        "App\\Filament\\CopilotTools\\VodContentSearchTool",
        "Content: VOD Search",
    ),
    (
        "App\\Filament\\CopilotTools\\NetworkContentBulkAddTool",
        "Content: Network Bulk Add",
    ),
    (
        "App\\Filament\\CopilotTools\\NetworkContentPinTool",
        "Content: Pin to Timeslot",
    ),
];

pub async fn show(user: Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    admin(&user)?;
    let settings = GeneralSettings::load().await?;

    let mut values = BTreeMap::new();
    for (name, default) in [
        ("copilot_enabled", json!(false)),
        ("copilot_mgmt_enabled", json!(false)),
        ("copilot_provider", Value::Null),
        ("copilot_model", Value::Null),
        ("copilot_api_key", Value::Null),
        ("copilot_url", Value::Null),
        ("copilot_system_prompt", Value::Null),
    ] {
        values.insert(name.to_owned(), stored(&settings, name, default));
    }
    // Built-in tools older versions saved aren't offered (`afterStateHydrated()`)
    let tools: Vec<String> = crate::playlist::output::items(settings.value("copilot_global_tools"))
        .iter()
        .map(crate::support::json::to_string)
        .filter(|tool| GLOBAL_TOOLS.iter().any(|(class, _)| class == tool))
        .collect();
    values.insert("copilot_global_tools".into(), json!(tools));
    let quick_actions: Vec<Value> = crate::playlist::output::items(settings.value("copilot_quick_actions"))
        .into_iter()
        .map(|action| {
            json!({
                "label": action.get("label").cloned().unwrap_or(Value::Null),
                "prompt": action.get("prompt").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    values.insert("copilot_quick_actions".into(), json!(quick_actions));

    let mut model = Field::text("copilot_model", "Model")
        .placeholder(default_model(None))
        .help("The model to use. Leave blank to use the provider default.");
    let mut url = Field::text("copilot_url", "Base URL")
        .placeholder(default_url(None))
        .help("Override the default API base URL. Leave blank to use the provider default. Useful for self-hosted models or proxy endpoints.")
        .visible_when_equals("copilot_provider", json!(CUSTOM_URL_PROVIDERS));
    for (provider, _) in PROVIDERS {
        model = model.placeholder_when("copilot_provider", provider, default_model(Some(provider)));
        url = url.placeholder_when("copilot_provider", provider, default_url(Some(provider)));
    }

    let form = Form {
        url: "/settings/ai-copilot".into(),
        method: Method::Put,
        tabs: vec![FormTab::new(
            "copilot",
            "AI Copilot",
            vec![
                FormSection::new(
                    Some("AI Copilot"),
                    vec![
                        Field::toggle("copilot_enabled", "Enable AI Copilot")
                            .help("When enabled and configured, the AI Copilot assistant will appear in the top navigation bar."),
                        Field::toggle("copilot_mgmt_enabled", "Enable AI Copilot Management")
                            .help("Enables audit log, custom rate limits, conversation history, and other management features for the AI Copilot assistant.")
                            .visible_when("copilot_enabled"),
                    ],
                )
                .description("Save and refresh the page to apply changes. Once enabled, look for the ✨ icon in the top bar."),
                FormSection::new(
                    Some("AI Provider"),
                    vec![
                        Field::select(
                            "copilot_provider",
                            "Provider",
                            PROVIDERS.map(|(value, label)| (value.to_owned(), label.to_owned())),
                        )
                        .required()
                        .help("The AI provider to use for the Copilot assistant."),
                        model,
                        Field::password("copilot_api_key", "API Key")
                            .help("Your API key for the selected provider. Stored in the database.")
                            .help_when_all(
                                &[("copilot_provider", json!("unsloth_studio"))],
                                "Your Unsloth Studio API key (starts with sk-unsloth-), created in Studio under Settings > API. Leave blank if keyless API access is enabled in Studio.",
                            )
                            .hidden_when_all(&[("copilot_provider", json!("ollama"))])
                            .column_span_full(),
                        url.column_span_full(),
                    ],
                )
                .description("Select your AI provider and configure the API credentials.")
                .columns(2)
                .visible_when("copilot_enabled"),
                FormSection::new(
                    Some("System Prompt"),
                    vec![
                        Field::textarea("copilot_system_prompt", "System Prompt")
                            .placeholder("You are a helpful AI assistant integrated into m3u editor. You help users manage playlists, EPG data, streams, channels, and other features. Be concise and accurate.")
                            .help("Leave empty to use the default."),
                    ],
                )
                .description("The system prompt sent to the AI on every conversation to configure its behaviour.")
                .visible_when("copilot_enabled"),
                FormSection::new(
                    Some("Global Tools"),
                    vec![
                        Field::checkboxes(
                            "copilot_global_tools",
                            "Enabled Tools",
                            GLOBAL_TOOLS.map(|(class, label)| (class.to_owned(), label.to_owned(), None)),
                        )
                        .bulk_toggleable()
                        .help("Select which additional tools the AI assistant can use. Core tools (navigation, memory) are always available."),
                    ],
                )
                .description("Tools available to the Copilot assistant across all pages.")
                .visible_when("copilot_enabled"),
                FormSection::new(
                    Some("Quick Actions"),
                    vec![
                        Field::repeater(
                            "copilot_quick_actions",
                            "Quick Actions",
                            vec![
                                Field::text("label", "Label")
                                    .required()
                                    .placeholder("e.g. Help me find a channel"),
                                Field::textarea("prompt", "Prompt")
                                    .required()
                                    .placeholder("e.g. Help me find a channel by name."),
                            ],
                            2,
                        )
                        .repeater_items("Add Quick Action", &["label"], "New", BTreeMap::new())
                        .reorderable(),
                    ],
                )
                .description("Pre-defined prompts displayed as buttons in the Copilot chat window.")
                .visible_when("copilot_enabled"),
            ],
        )],
        values,
        submit_label: "Save changes".into(),
    };

    Ok(SettingsPage {
        title: "AI Copilot".into(),
        page: "ai-copilot".into(),
        form,
        header_actions: Vec::new(),
        hidden_pages: hidden_pages(),
    }
    .render())
}

/// A quick action's prompt button.
#[laravel::input]
pub struct QuickAction {
    #[validate(required, label = "Label")]
    label: Option<String>,
    #[validate(required, label = "Prompt")]
    prompt: Option<String>,
}

/// The page's fields, each sent unless it's hidden.
#[laravel::input]
#[validate(anyone)]
pub struct CopilotForm {
    copilot_enabled: Sometimes<bool>,
    copilot_mgmt_enabled: Sometimes<bool>,
    #[validate(
        one_of(
            "openai",
            "opencode_zen",
            "opencode_go",
            "anthropic",
            "gemini",
            "mistral",
            "groq",
            "deepseek",
            "xai",
            "minimax",
            "openrouter",
            "ollama",
            "unsloth_studio"
        ),
        label = "Provider"
    )]
    copilot_provider: Sometimes<Option<String>>,
    copilot_model: Sometimes<Option<String>>,
    copilot_api_key: Sometimes<Option<String>>,
    #[validate(url, label = "Base URL")]
    copilot_url: Sometimes<Option<String>>,
    copilot_system_prompt: Sometimes<Option<String>>,
    copilot_global_tools: Sometimes<Vec<String>>,
    copilot_quick_actions: Sometimes<Vec<QuickAction>>,
}

pub async fn update(user: Authenticated<User>, Valid(input): Valid<CopilotForm>) -> laravel::Result<Redirect> {
    admin(&user)?;
    let enabled = matches!(input.copilot_enabled, Sometimes::Present(true));
    let provider = match &input.copilot_provider {
        Sometimes::Present(provider) => provider.clone().filter(|provider| !provider.is_empty()),
        Sometimes::Missing => None,
    };
    let filled =
        |value: &Sometimes<Option<String>>| matches!(value, Sometimes::Present(Some(text)) if !text.is_empty());
    // `required(fn () => copilot_enabled)`, and the key while the provider needs one
    if enabled && provider.is_none() {
        laravel::validation::invalid!(copilot_provider => crate::support::lang::trans(
            "validation.required",
            &[("attribute", &crate::support::lang::get("Provider"))],
        ));
    }
    let settings = GeneralSettings::load().await?;
    let stored_key = settings.string("copilot_api_key").is_some_and(|key| !key.is_empty());
    if enabled
        && provider.as_deref() != Some("ollama")
        && requires_api_key(provider.as_deref())
        && !filled(&input.copilot_api_key)
        && !stored_key
    {
        laravel::validation::invalid!(copilot_api_key => crate::support::lang::trans(
            "validation.required",
            &[("attribute", &crate::support::lang::get("API Key"))],
        ));
    }

    let mut changes = Changes::default();
    changes.put("copilot_enabled", &input.copilot_enabled);
    changes.put("copilot_mgmt_enabled", &input.copilot_mgmt_enabled);
    changes.put("copilot_provider", &input.copilot_provider);
    changes.put("copilot_model", &input.copilot_model);
    // A blank key keeps the saved one (`dehydrated(filled($state))`)
    if filled(&input.copilot_api_key) {
        changes.put("copilot_api_key", &input.copilot_api_key);
    }
    changes.put("copilot_url", &input.copilot_url);
    changes.put("copilot_system_prompt", &input.copilot_system_prompt);
    if let Sometimes::Present(tools) = &input.copilot_global_tools {
        let tools: Vec<&String> = tools
            .iter()
            .filter(|tool| GLOBAL_TOOLS.iter().any(|(class, _)| class == tool))
            .collect();
        changes.set("copilot_global_tools", json!(tools));
    }
    if let Sometimes::Present(actions) = &input.copilot_quick_actions {
        let actions: Vec<Value> = actions
            .iter()
            .map(|action| json!({"label": action.label, "prompt": action.prompt}))
            .collect();
        changes.set("copilot_quick_actions", json!(actions));
    }
    changes.save().await?;
    Ok(Redirect::back())
}
