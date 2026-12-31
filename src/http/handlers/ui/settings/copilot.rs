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

use crate::ai::{
    CUSTOM_URL_PROVIDERS, DEFAULT_TIMEOUT_SECONDS, MAX_TIMEOUT_SECONDS, MIN_TIMEOUT_SECONDS, PROVIDERS, as_offered,
    default_model, default_url, requires_api_key,
};
use crate::copilot::tools::GLOBAL_TOOLS;

pub async fn show(user: Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    admin(&user)?;
    let settings = GeneralSettings::load().await?;

    let mut values = BTreeMap::new();
    for (name, default) in [
        ("copilot_enabled", json!(false)),
        ("copilot_provider", Value::Null),
        ("copilot_model", Value::Null),
        ("copilot_api_key", Value::Null),
        ("copilot_url", Value::Null),
        ("copilot_system_prompt", Value::Null),
        ("copilot_timeout_seconds", json!(DEFAULT_TIMEOUT_SECONDS)),
    ] {
        values.insert(name.to_owned(), stored(&settings, name, default));
    }
    // A provider the old panel listed on its own shows as OpenAI-compatible at its URL
    if let Some((provider, model, url)) = as_offered(
        settings.string("copilot_provider").as_deref(),
        settings.string("copilot_model"),
        settings.string("copilot_url"),
    ) {
        values.insert("copilot_provider".into(), json!(provider));
        values.insert("copilot_model".into(), json!(model));
        values.insert("copilot_url".into(), json!(url));
    }
    // Built-in tools older versions saved aren't offered (`afterStateHydrated()`)
    let tools: Vec<String> = crate::playlist::output::items(settings.value("copilot_global_tools"))
        .iter()
        .map(crate::support::json::to_string)
        .filter(|tool| GLOBAL_TOOLS.iter().any(|global| global.class == *tool))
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
        .help("Override the default API base URL. Leave blank to use the provider default. For OpenAI-compatible, point it at any server that speaks OpenAI's chat completions (OpenCode, OpenRouter, LM Studio, vLLM, a LiteLLM proxy).")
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
                        .help("The AI provider to use for the Copilot assistant."),
                        model,
                        Field::password("copilot_api_key", "API Key")
                            .help("Your API key for the selected provider. Stored in the database.")
                            .help_when_all(
                                &[("copilot_provider", json!("openai"))],
                                "Your API key for the server. Stored in the database. Leave blank if a self-hosted server doesn't need one.",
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
                    Some("Agent Behavior"),
                    vec![
                        Field::number(
                            "copilot_timeout_seconds",
                            "Request Timeout (seconds)",
                            Some(MIN_TIMEOUT_SECONDS),
                            Some(MAX_TIMEOUT_SECONDS),
                        )
                        .placeholder(&DEFAULT_TIMEOUT_SECONDS.to_string())
                        .help("Maximum time to wait for a full Copilot turn (up to the answer or next approval). Usually meant for local AI models, which take longer to load and process prompts."),
                    ],
                )
                .description("Control how the Copilot waits for AI responses.")
                .visible_when("copilot_enabled"),
                FormSection::new(
                    Some("Global Tools"),
                    vec![
                        Field::checkboxes(
                            "copilot_global_tools",
                            "Enabled Tools",
                            GLOBAL_TOOLS.iter().map(|tool| (tool.class.to_owned(), tool.label.to_owned(), None)),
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
                                    .placeholder("e.g. Help me find a channel"),
                                Field::textarea("prompt", "Prompt")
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
    }
    .rules_from::<CopilotForm>();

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
    #[validate(required, one_of(["openai", "anthropic", "gemini", "ollama"]), label = "Provider")]
    copilot_provider: Sometimes<Option<String>>,
    copilot_model: Sometimes<Option<String>>,
    copilot_api_key: Sometimes<Option<String>>,
    #[validate(url, label = "Base URL")]
    copilot_url: Sometimes<Option<String>>,
    copilot_system_prompt: Sometimes<Option<String>>,
    #[validate(min_value(10), max_value(1800), label = "Request Timeout (seconds)")]
    copilot_timeout_seconds: Sometimes<Option<i64>>,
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
        laravel::validation::invalid!(copilot_provider => laravel::lang::get!("The :attribute field is required.", attribute = laravel::lang::get!("Provider")));
    }
    let settings = GeneralSettings::load().await?;
    let stored_key = settings.string("copilot_api_key").is_some_and(|key| !key.is_empty());
    if enabled
        && requires_api_key(
            provider.as_deref(),
            match &input.copilot_url {
                Sometimes::Present(url) => url.as_deref(),
                Sometimes::Missing => None,
            },
        )
        && !filled(&input.copilot_api_key)
        && !stored_key
    {
        laravel::validation::invalid!(copilot_api_key => laravel::lang::get!("The :attribute field is required.", attribute = laravel::lang::get!("API Key")));
    }

    let mut changes = Changes::default();
    changes.put("copilot_enabled", &input.copilot_enabled);
    changes.put("copilot_provider", &input.copilot_provider);
    changes.put("copilot_model", &input.copilot_model);
    // A blank key keeps the saved one (`dehydrated(filled($state))`)
    if filled(&input.copilot_api_key) {
        changes.put("copilot_api_key", &input.copilot_api_key);
    }
    changes.put("copilot_url", &input.copilot_url);
    changes.put("copilot_system_prompt", &input.copilot_system_prompt);
    changes.put("copilot_timeout_seconds", &input.copilot_timeout_seconds);
    if let Sometimes::Present(tools) = &input.copilot_global_tools {
        let tools: Vec<&String> = tools
            .iter()
            .filter(|tool| GLOBAL_TOOLS.iter().any(|global| global.class == *tool))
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
