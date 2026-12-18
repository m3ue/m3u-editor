//! The tools the Copilot always has: `AskUserTool`, `RememberTool`, `RecallTool` and
//! `GetToolsTool` (here, the tools it has and those Settings could switch on).

use futures_util::future::BoxFuture;
use laravel::db::col;
use laravel::model::{create, update};
use serde_json::{Value, json};

use super::{GLOBAL_TOOLS, enabled};
use crate::copilot::{Context, Tool, schema, string};
use crate::models::CopilotAgentMemory;
use crate::models::copilot::{PANEL_ID, PARTICIPANT_TYPE, new_key};
use crate::support::app_time;

pub const ASK_USER: &str = "ask_user";

/// `AskUserTool::MAX_OPTIONS`.
const MAX_OPTIONS: usize = 6;

pub(super) fn tools() -> Vec<Box<dyn Tool>> {
    vec![
        Box::new(AskUser),
        Box::new(Remember),
        Box::new(Recall),
        Box::new(AvailableTools),
    ]
}

/// `AskUserTool`: a question that pauses the turn until the user answers (the chat's answer comes
/// back as the call's `answer`).
pub struct AskUser;

impl Tool for AskUser {
    fn name(&self) -> &'static str {
        ASK_USER
    }

    fn label(&self) -> &'static str {
        "Ask the user"
    }

    fn description(&self, _: &Context) -> String {
        format!(
            "Ask the user a clarifying question and wait for their answer. Use this whenever you need information, a choice or a confirmation from the user before you can continue, instead of asking in plain text. Ask exactly one short, specific question per call and do not call other tools in the same step. Offer 2 to {MAX_OPTIONS} short answer options when the likely answers are known; the user can always answer in their own words. The conversation pauses until the user answers, and their answer is returned as the result of this tool."
        )
    }

    fn parameters(&self, _: &Context) -> Value {
        schema(
            json!({
                "question": {"type": "string", "description": "The question to ask the user, in the language of the conversation."},
                "options": {"type": "array", "items": {"type": "string"}, "description": format!("Optional short answers the user can pick with one click (2 to {MAX_OPTIONS}).")},
            }),
            &["question"],
        )
    }

    fn approval(&self, arguments: &Value) -> Option<String> {
        Some(string(arguments, "question").unwrap_or_default())
    }

    fn run<'a>(&'a self, _: &'a Context, arguments: Value) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move {
            Ok(match string(&arguments, "answer") {
                Some(answer) => format!("The user answered: {answer}"),
                None => "The user did not answer the question. Do not assume an answer: continue without it, or ask again only if you cannot proceed.".to_owned(),
            })
        })
    }
}

/// `AskUserTool::optionsFrom()`: the answers the model offered, cleaned up for the chat (some
/// models send them as one comma separated string).
pub fn options(arguments: &Value) -> Vec<String> {
    let options = match &arguments["options"] {
        Value::String(text) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Array(items)) => items,
            _ => text.split(',').map(|option| json!(option)).collect(),
        },
        Value::Array(items) => items.clone(),
        _ => Vec::new(),
    };
    let mut cleaned: Vec<String> = Vec::new();
    for option in options {
        let text = match option {
            Value::String(text) => text.trim().to_owned(),
            Value::Number(number) => number.to_string(),
            _ => continue,
        };
        if !text.is_empty() && !cleaned.contains(&text) {
            cleaned.push(text);
        }
    }
    cleaned.truncate(MAX_OPTIONS);
    cleaned
}

/// The user's memories (`CopilotAgentMemory::recallAll()`), by key.
pub async fn memories(context: &Context) -> laravel::Result<Vec<(String, String)>> {
    Ok(CopilotAgentMemory::query()
        .filter(
            col("participant_type").eq(PARTICIPANT_TYPE)
                & col("participant_id").eq(context.user.id)
                & col("panel_id").eq(PANEL_ID)
                & col("tenant_id").is_null(),
        )
        .order_by(col("key").asc())
        .get()
        .await?
        .into_iter()
        .map(|memory| (memory.key, memory.value))
        .collect())
}

/// `RememberTool`.
pub struct Remember;

impl Tool for Remember {
    fn name(&self) -> &'static str {
        "remember"
    }

    fn label(&self) -> &'static str {
        "Remember"
    }

    fn description(&self, _: &Context) -> String {
        "Store a piece of information about the user for future conversations (preferences, defaults, names they use). Use a short key.".to_owned()
    }

    fn parameters(&self, _: &Context) -> Value {
        schema(
            json!({
                "key": {"type": "string", "description": "A short identifier for this memory, such as preferred_playlist"},
                "value": {"type": "string", "description": "The information to remember"},
            }),
            &["key", "value"],
        )
    }

    fn run<'a>(&'a self, context: &'a Context, arguments: Value) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move {
            let (Some(key), Some(value)) = (string(&arguments, "key"), string(&arguments, "value")) else {
                return Ok("Both a key and a value are required.".to_owned());
            };
            let now = app_time::to_second(app_time::now(&context.settings.timezone()));
            let existing = CopilotAgentMemory::query()
                .filter(
                    col("participant_type").eq(PARTICIPANT_TYPE)
                        & col("participant_id").eq(context.user.id)
                        & col("panel_id").eq(PANEL_ID)
                        & col("tenant_id").is_null()
                        & col("key").eq(key.as_str()),
                )
                .first()
                .await?;
            match existing {
                Some(mut memory) => {
                    update!(memory {
                        value: value,
                        updated_at: Some(now)
                    })
                    .await?;
                }
                None => {
                    create!(CopilotAgentMemory {
                        id: new_key(),
                        participant_type: PARTICIPANT_TYPE,
                        participant_id: context.user.id,
                        panel_id: PANEL_ID,
                        key: key.clone(),
                        value,
                        created_at: Some(now),
                        updated_at: Some(now),
                    })
                    .await?;
                }
            }
            Ok(format!("Remembered \"{key}\"."))
        })
    }
}

/// `RecallTool`.
pub struct Recall;

impl Tool for Recall {
    fn name(&self) -> &'static str {
        "recall"
    }

    fn label(&self) -> &'static str {
        "Recall"
    }

    fn description(&self, _: &Context) -> String {
        "Recall what you remembered about the user: one memory by its key, or all of them without a key.".to_owned()
    }

    fn parameters(&self, _: &Context) -> Value {
        schema(
            json!({"key": {"type": "string", "description": "The memory's key (optional)"}}),
            &[],
        )
    }

    fn run<'a>(&'a self, context: &'a Context, arguments: Value) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move {
            let memories = memories(context).await?;
            if let Some(key) = string(&arguments, "key") {
                return Ok(match memories.into_iter().find(|(stored, _)| *stored == key) {
                    Some((_, value)) => format!("{key}: {value}"),
                    None => format!("Nothing is remembered under \"{key}\"."),
                });
            }
            if memories.is_empty() {
                return Ok("No memories stored yet.".to_owned());
            }
            Ok(memories
                .into_iter()
                .map(|(key, value)| format!("- {key}: {value}"))
                .collect::<Vec<_>>()
                .join("\n"))
        })
    }
}

/// `GetToolsTool`: what the Copilot can do here, and what Settings could switch on.
pub struct AvailableTools;

impl Tool for AvailableTools {
    fn name(&self) -> &'static str {
        "get_available_tools"
    }

    fn label(&self) -> &'static str {
        "Check available tools"
    }

    fn description(&self, _: &Context) -> String {
        "List the tools you have, and the optional tools an admin could enable in Settings > AI Copilot > Global Tools. Use it when the user asks for something you can't do.".to_owned()
    }

    fn parameters(&self, _: &Context) -> Value {
        schema(json!({}), &[])
    }

    fn run<'a>(&'a self, context: &'a Context, _: Value) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move {
            let on = enabled(context);
            let mut lines = vec!["Tools you have:".to_owned()];
            lines.extend(
                super::for_context(context)
                    .iter()
                    .map(|tool| format!("- {} ({})", tool.name(), tool.label())),
            );
            let off: Vec<String> = GLOBAL_TOOLS
                .iter()
                .filter(|global| !on.iter().any(|picked| picked.class == global.class))
                .map(|global| format!("- {}", global.label))
                .collect();
            if !off.is_empty() {
                lines.push(String::new());
                lines.push("Optional tools that are switched off (Settings > AI Copilot > Global Tools):".to_owned());
                lines.extend(off);
            }
            Ok(lines.join("\n"))
        })
    }
}
