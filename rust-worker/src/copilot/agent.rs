//! A Copilot turn (`CopilotAgent` over `laravel/ai`'s agent loop): the model's steps on the
//! conversation, the tools each calls, and its answer, kept in the `copilot_*` tables as the
//! package kept them. A call that needs the user (an approval, or `ask_user`'s question) pauses
//! the turn: its steps so far wait in the user message's `metadata.turn` until the user decides,
//! and the turn picks up from there.
//!
//! The model is told the earlier turns as text (the user's messages and the answers); the tools
//! a turn called stay in the turn.

use laravel::db::col;
use laravel::model::{create, update};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::tools::{self, ASK_USER, records};
use super::{Context, Tool};
use crate::ai::{Message, Provider, ToolSpec};
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::models::copilot::{PANEL_ID, PARTICIPANT_TYPE, new_key};
use crate::models::{CopilotConversation, CopilotMessage, CopilotToolCall};
use crate::support::app_time;

/// The most steps (model calls) one turn takes before it stops.
const MAX_STEPS: usize = 15;

/// The most earlier messages the model is told.
const HISTORY: u64 = 30;

/// The title a conversation starts with (`ConversationManager`'s default).
pub const NEW_CONVERSATION: &str = "New Conversation";

/// What a running turn tells the chat.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// A tool call started, finished, or waits on the user.
    Tool { message_id: String, call: CallView },
    /// The assistant's answer.
    Message { message: MessageView },
    /// The turn failed.
    Error { message: String },
}

/// A message as the chat draws it, with the tool calls its turn made.
#[derive(Debug, Clone, Serialize)]
pub struct MessageView {
    pub id: String,
    pub role: String,
    pub content: String,
    pub rating: Option<String>,
    pub tool_calls: Vec<CallView>,
}

/// A tool call as the chat draws it.
#[derive(Debug, Clone, Serialize)]
pub struct CallView {
    pub id: String,
    pub name: String,
    pub label: String,
    pub arguments: Value,
    pub output: Option<String>,
    /// `running`, `pending` (waiting on the user), `executed`, `rejected` or `failed`.
    pub status: String,
    /// Why it waits on the user: the change to approve, or `ask_user`'s question.
    pub reason: Option<String>,
    /// `ask_user`'s answers to pick from.
    pub options: Vec<String>,
}

impl CallView {
    fn of(call: &CopilotToolCall, tools: &[Box<dyn Tool>]) -> Self {
        let arguments = call.tool_input.clone().unwrap_or_else(|| json!({}));
        let tool = tools.iter().find(|tool| tool.name() == call.tool_name);
        Self {
            id: call.id.trim().to_owned(),
            name: call.tool_name.clone(),
            label: tool.map_or_else(|| call.tool_name.clone(), |tool| tool.label().to_owned()),
            reason: (call.status == "pending")
                .then(|| tool.and_then(|tool| tool.approval(&arguments)))
                .flatten(),
            options: if call.tool_name == ASK_USER {
                tools::core_options(&arguments)
            } else {
                Vec::new()
            },
            arguments,
            output: call.tool_output.clone(),
            status: if call.status == "approved" {
                "running".to_owned()
            } else {
                call.status.clone()
            },
        }
    }
}

/// A user's conversation, by its key.
pub async fn conversation(context: &Context, id: &str) -> laravel::Result<Option<CopilotConversation>> {
    CopilotConversation::query()
        .filter(
            col("id").eq(id)
                & col("participant_type").eq(PARTICIPANT_TYPE)
                & col("participant_id").eq(context.user.id)
                & col("panel_id").eq(PANEL_ID),
        )
        .first()
        .await
}

/// A conversation's messages, oldest first, with their tool calls.
pub async fn messages(context: &Context, conversation: &CopilotConversation) -> laravel::Result<Vec<MessageView>> {
    let tools = tools::for_context(context);
    let messages = CopilotMessage::query()
        .filter(col("conversation_id").eq(conversation.id.as_str()))
        .order_by(col("created_at").asc())
        .order_by(col("id").asc())
        .get()
        .await?;
    let keys: Vec<String> = messages.iter().map(|message| message.id.clone()).collect();
    let calls = if keys.is_empty() {
        Vec::new()
    } else {
        CopilotToolCall::query()
            .filter(col("message_id").is_in(keys))
            .order_by(col("created_at").asc())
            .order_by(col("id").asc())
            .get()
            .await?
    };
    Ok(messages
        .into_iter()
        .filter(|message| matches!(message.role.as_str(), "user" | "assistant"))
        .map(|message| MessageView {
            tool_calls: calls
                .iter()
                .filter(|call| call.message_id.trim() == message.id.trim())
                .map(|call| CallView::of(call, &tools))
                .collect(),
            id: message.id.trim().to_owned(),
            role: message.role,
            content: message.content.unwrap_or_default(),
            rating: message.rating,
        })
        .collect())
}

/// A new conversation, titled by its first message (`generateTitle()`).
pub async fn start_conversation(context: &Context, first: &str) -> laravel::Result<CopilotConversation> {
    let now = fresh_timestamp().await?;
    let title: String = first.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = if title.chars().count() > 50 {
        format!("{}...", title.chars().take(50).collect::<String>().trim_end())
    } else if title.is_empty() {
        NEW_CONVERSATION.to_owned()
    } else {
        title
    };
    create!(CopilotConversation {
        id: new_key(),
        participant_type: PARTICIPANT_TYPE,
        participant_id: context.user.id,
        panel_id: PANEL_ID,
        title,
        created_at: Some(now),
        updated_at: Some(now),
    })
    .await
}

/// The user's message: saved, then the turn that answers it runs in the background, telling
/// `events` as it goes. An earlier turn still waiting on the user is set aside.
pub async fn send(
    context: Context,
    conversation: CopilotConversation,
    content: String,
    events: mpsc::UnboundedSender<Event>,
) -> laravel::Result<MessageView> {
    reject_waiting(&conversation).await?;
    let history = history(&conversation).await?;
    let now = fresh_timestamp().await?;
    let message = create!(CopilotMessage {
        id: new_key(),
        conversation_id: conversation.id.trim(),
        role: "user",
        content: content.clone(),
        created_at: Some(now),
        updated_at: Some(now),
    })
    .await?;
    touch(&conversation).await?;
    let view = MessageView {
        id: message.id.clone(),
        role: "user".to_owned(),
        content: content.clone(),
        rating: None,
        tool_calls: Vec::new(),
    };
    let mut transcript = history;
    transcript.push(Message::User(content));
    laravel::task::spawn(async move {
        if let Err(error) = run(&context, &conversation, message, transcript, Usage::default(), &events).await {
            let _ = events.send(Event::Error {
                message: error.to_string(),
            });
        }
    });
    Ok(view)
}

/// The user's decision on a call that waits on them.
#[derive(Debug, Clone)]
pub struct Decision {
    pub call_id: String,
    pub approved: bool,
    /// `ask_user`'s answer.
    pub answer: Option<String>,
}

/// The user's decisions on the calls their latest message's turn waits on: each approved call
/// runs (an answered question answers), the rest are rejected, then the turn carries on in the
/// background. `false` when nothing waits.
pub async fn decide(
    context: Context,
    conversation: CopilotConversation,
    decisions: Vec<Decision>,
    events: mpsc::UnboundedSender<Event>,
) -> laravel::Result<bool> {
    let Some(message) = latest_user_message(&conversation).await? else {
        return Ok(false);
    };
    let waiting = waiting_calls(&message).await?;
    let Some(turn) = message
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("turn"))
        .cloned()
    else {
        return Ok(false);
    };
    if waiting.is_empty() {
        return Ok(false);
    }
    let mut transcript: Vec<Message> = serde_json::from_value(turn).unwrap_or_default();
    let usage = Usage::from_metadata(message.metadata.as_ref());
    laravel::task::spawn(async move {
        let result = async {
            let tools = tools::for_context(&context);
            for mut call in waiting {
                let decision = decisions.iter().find(|decision| decision.call_id == call.id.trim());
                let approved = decision.is_some_and(|decision| decision.approved);
                let mut arguments = call.tool_input.clone().unwrap_or_else(|| json!({}));
                if call.tool_name == ASK_USER
                    && let Some(answer) = decision.and_then(|decision| decision.answer.clone())
                {
                    arguments["answer"] = json!(answer);
                }
                let (status, output) = if approved || call.tool_name == ASK_USER {
                    update!(call {
                        status: "approved",
                        tool_input: Some(arguments.clone())
                    })
                    .await?;
                    let _ = events.send(Event::Tool {
                        message_id: message.id.clone(),
                        call: CallView::of(&call, &tools),
                    });
                    execute(&context, &tools, &call.tool_name, arguments).await
                } else {
                    (
                        "rejected",
                        "The user rejected this tool call. Do not try it again unless they ask.".to_owned(),
                    )
                };
                let now = fresh_timestamp().await?;
                update!(call {
                    status: status,
                    tool_output: Some(output.clone()),
                    updated_at: Some(now)
                })
                .await?;
                let _ = events.send(Event::Tool {
                    message_id: message.id.clone(),
                    call: CallView::of(&call, &tools),
                });
                transcript.push(Message::Tool {
                    call_id: call.provider_id.clone().unwrap_or_default(),
                    name: call.tool_name.clone(),
                    content: output,
                });
            }
            run(&context, &conversation, message, transcript, usage, &events).await
        }
        .await;
        if let Err(error) = result {
            let _ = events.send(Event::Error {
                message: error.to_string(),
            });
        }
    });
    Ok(true)
}

/// The tokens a turn has used so far.
#[derive(Debug, Clone, Copy, Default)]
struct Usage {
    input: i64,
    output: i64,
}

impl Usage {
    fn from_metadata(metadata: Option<&Value>) -> Self {
        let usage = metadata.map(|metadata| &metadata["usage"]);
        Self {
            input: usage.and_then(|usage| usage["input"].as_i64()).unwrap_or_default(),
            output: usage.and_then(|usage| usage["output"].as_i64()).unwrap_or_default(),
        }
    }
}

/// The turn's steps, from `transcript` on, until the model answers or a call waits on the user.
async fn run(
    context: &Context,
    conversation: &CopilotConversation,
    mut message: CopilotMessage,
    mut transcript: Vec<Message>,
    mut usage: Usage,
    events: &mpsc::UnboundedSender<Event>,
) -> laravel::Result<()> {
    let Some(provider) = super::configured(&context.settings) else {
        return Err(laravel::Error::msg(
            "The AI Copilot isn't set up. Choose a provider under Settings > AI Copilot.",
        ));
    };
    let tools = tools::for_context(context);
    let specs: Vec<ToolSpec> = tools
        .iter()
        .map(|tool| ToolSpec {
            name: tool.name().to_owned(),
            description: tool.description(context),
            parameters: tool.parameters(context),
        })
        .collect();
    let system = system_prompt(context, &provider).await?;
    for step in 0..MAX_STEPS {
        let reply = provider.chat(&system, &transcript, &specs).await?;
        usage.input += reply.input_tokens;
        usage.output += reply.output_tokens;
        if reply.tool_calls.is_empty() || step + 1 == MAX_STEPS {
            let content = if reply.tool_calls.is_empty() {
                reply.text
            } else {
                format!(
                    "{}\n\nI stopped after {MAX_STEPS} steps without finishing. Tell me how you'd like to continue.",
                    reply.text
                )
                .trim()
                .to_owned()
            };
            return answer(conversation, &mut message, content, usage, events).await;
        }
        transcript.push(Message::Assistant {
            text: reply.text.clone(),
            tool_calls: reply.tool_calls.clone(),
        });
        let mut waiting = false;
        for call in &reply.tool_calls {
            let tool = tools.iter().find(|tool| tool.name() == call.name);
            let reason = tool.and_then(|tool| tool.approval(&call.arguments));
            let now = fresh_timestamp().await?;
            let mut row = create!(CopilotToolCall {
                id: new_key(),
                message_id: message.id.trim(),
                tool_name: call.name.clone(),
                tool_input: call.arguments.clone(),
                status: if reason.is_some() { "pending" } else { "approved" },
                requires_approval: reason.is_some(),
                provider_id: call.id.clone(),
                created_at: Some(now),
                updated_at: Some(now),
            })
            .await?;
            let _ = events.send(Event::Tool {
                message_id: message.id.trim().to_owned(),
                call: CallView::of(&row, &tools),
            });
            if reason.is_some() {
                waiting = true;
                continue;
            }
            let (status, output) = execute(context, &tools, &call.name, call.arguments.clone()).await;
            let now = fresh_timestamp().await?;
            update!(row {
                status: status,
                tool_output: Some(output.clone()),
                updated_at: Some(now)
            })
            .await?;
            let _ = events.send(Event::Tool {
                message_id: message.id.trim().to_owned(),
                call: CallView::of(&row, &tools),
            });
            transcript.push(Message::Tool {
                call_id: call.id.clone(),
                name: call.name.clone(),
                content: output,
            });
        }
        if waiting {
            let mut metadata = message
                .metadata
                .clone()
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({}));
            metadata["turn"] = serde_json::to_value(&transcript)?;
            metadata["usage"] = json!({"input": usage.input, "output": usage.output});
            update!(message {
                metadata: Some(metadata)
            })
            .await?;
            return Ok(());
        }
    }
    Ok(())
}

/// Runs a tool: its status (`executed` or `failed`) and what the model is told.
async fn execute(context: &Context, tools: &[Box<dyn Tool>], name: &str, arguments: Value) -> (&'static str, String) {
    let Some(tool) = tools.iter().find(|tool| tool.name() == name) else {
        let names: Vec<&str> = tools.iter().map(|tool| tool.name()).collect();
        return (
            "failed",
            format!("There is no tool named {name}. The tools are: {}.", names.join(", ")),
        );
    };
    match tool.run(context, arguments).await {
        Ok(output) => ("executed", output),
        Err(error) => ("failed", format!("The tool call failed: {error}")),
    }
}

/// The assistant's answer: saved with the turn's tokens, and the paused steps let go.
async fn answer(
    conversation: &CopilotConversation,
    message: &mut CopilotMessage,
    content: String,
    usage: Usage,
    events: &mpsc::UnboundedSender<Event>,
) -> laravel::Result<()> {
    release_turn(message).await?;
    let now = fresh_timestamp().await?;
    let saved = create!(CopilotMessage {
        id: new_key(),
        conversation_id: conversation.id.trim(),
        role: "assistant",
        content: content.clone(),
        input_tokens: usage.input.clamp(0, i32::MAX as i64) as i32,
        output_tokens: usage.output.clamp(0, i32::MAX as i64) as i32,
        created_at: Some(now),
        updated_at: Some(now),
    })
    .await?;
    touch(conversation).await?;
    let _ = events.send(Event::Message {
        message: MessageView {
            id: saved.id.trim().to_owned(),
            role: "assistant".to_owned(),
            content,
            rating: None,
            tool_calls: Vec::new(),
        },
    });
    Ok(())
}

async fn touch(conversation: &CopilotConversation) -> laravel::Result<()> {
    let mut conversation = conversation.clone();
    let now = fresh_timestamp().await?;
    update!(conversation { updated_at: Some(now) }).await?;
    Ok(())
}

/// Lets go of the steps a paused turn kept on its user message.
async fn release_turn(message: &mut CopilotMessage) -> laravel::Result<()> {
    let Some(Value::Object(mut metadata)) = message.metadata.clone() else {
        return Ok(());
    };
    if metadata.remove("turn").is_none() {
        return Ok(());
    }
    metadata.remove("usage");
    let metadata = (!metadata.is_empty()).then_some(Value::Object(metadata));
    update!(message { metadata: metadata }).await?;
    Ok(())
}

async fn latest_user_message(conversation: &CopilotConversation) -> laravel::Result<Option<CopilotMessage>> {
    CopilotMessage::query()
        .filter(col("conversation_id").eq(conversation.id.as_str()) & col("role").eq("user"))
        .order_by(col("created_at").desc())
        .order_by(col("id").desc())
        .first()
        .await
}

async fn waiting_calls(message: &CopilotMessage) -> laravel::Result<Vec<CopilotToolCall>> {
    CopilotToolCall::query()
        .filter(col("message_id").eq(message.id.as_str()) & col("status").eq("pending"))
        .order_by(col("created_at").asc())
        .order_by(col("id").asc())
        .get()
        .await
}

/// A new message moves on from a turn still waiting on the user: its calls are rejected.
async fn reject_waiting(conversation: &CopilotConversation) -> laravel::Result<()> {
    let Some(mut message) = latest_user_message(conversation).await? else {
        return Ok(());
    };
    for mut call in waiting_calls(&message).await? {
        update!(call {
            status: "rejected",
            tool_output: Some("The user moved on without deciding.".to_owned())
        })
        .await?;
    }
    release_turn(&mut message).await
}

/// The earlier turns as the model is told them: the user's messages and the answers.
async fn history(conversation: &CopilotConversation) -> laravel::Result<Vec<Message>> {
    let mut recent = CopilotMessage::query()
        .filter(col("conversation_id").eq(conversation.id.as_str()) & col("role").is_in(["user", "assistant"]))
        .order_by(col("created_at").desc())
        .order_by(col("id").desc())
        .limit(HISTORY)
        .get()
        .await?;
    recent.reverse();
    Ok(recent
        .into_iter()
        .filter_map(|message| {
            let content = message.content.filter(|content| !content.trim().is_empty())?;
            Some(match message.role.as_str() {
                "user" => Message::User(content),
                _ => Message::Assistant {
                    text: content,
                    tool_calls: Vec::new(),
                },
            })
        })
        .collect())
}

/// The system prompt (`ContextBuilder::build()`): the editor's prompt (Settings' own, else the
/// default), how to ask the user, the resources the record tools reach, and the user's memories.
async fn system_prompt(context: &Context, provider: &Provider) -> laravel::Result<String> {
    let custom = context
        .settings
        .string("copilot_system_prompt")
        .filter(|prompt| !prompt.trim().is_empty());
    let mut sections = vec![custom.unwrap_or_else(default_prompt)];
    sections.push(ASK_USER_GUIDANCE.to_owned());
    sections.push(format!(
        "## Resources\nThe record tools (describe_resource, list_records, search_records, view_record, create_record, update_record, delete_record) take one of these resource keys:\n{}",
        records::listing()
    ));
    let memories = tools::memories(context).await?;
    if !memories.is_empty() {
        let mut lines = vec!["## Your Memories About This User".to_owned()];
        lines.extend(memories.into_iter().map(|(key, value)| format!("- {key}: {value}")));
        sections.push(lines.join("\n"));
    }
    let timezone = context.settings.timezone();
    let now = app_time::instant().to_zoned_datetime(timezone);
    sections.push(format!(
        "## Context\nThe user is {} ({}). It is {} in the editor's timezone. You run on {} ({}).",
        context.user.name,
        if context.user.is_admin {
            "an admin"
        } else {
            "not an admin"
        },
        now.strftime("%A, %B %-d, %Y %H:%M"),
        provider.name,
        provider.model,
    ));
    Ok(sections.join("\n\n"))
}

const ASK_USER_GUIDANCE: &str = "## Asking the User
- When you need information, a choice or a confirmation from the user, call **ask_user** with one short question (and 2-6 answer options when the likely answers are known). Do not ask questions in plain text, and do not call other tools in the same step.
- Use **ask_user** to confirm destructive or ambiguous actions before running them.
- The conversation pauses until the user answers; their answer is the tool result. Continue the task with it.";

/// `defaultCopilotSystemPrompt()`, for the tools this Copilot has.
fn default_prompt() -> String {
    let year = laravel::now().year();
    let recent = year - 2;
    let five_years_ago = year - 5;
    format!(
        "You are a helpful AI assistant integrated into M3U Editor. You help users manage playlists, EPG data, streams, channels, and other media features. Be concise and accurate.

## Documentation
For any \"how do I\", \"what does\", setup, or troubleshooting question about M3U Editor features, call search_docs before answering and base your answer on what it returns. Include the returned page URL so the user can read more. If the docs do not cover it, say so rather than guessing.

## Records
Use the record tools to look things up and make changes. Call describe_resource before create_record or update_record to learn the fields. Changes wait for the user's approval in the chat, so call the tool directly rather than asking for permission in text first.

## Genre Expansion Rules
Never limit a genre search to a single keyword. Expand by theme:
- \"Family-friendly\": genres [\"Family\", \"Animation\", \"Adventure\", \"Comedy\"], exclude_genres [\"Horror\", \"Thriller\", \"War\", \"Crime\"]
- \"Kids\" or \"Children's\": genres [\"Animation\", \"Family\"], exclude_genres [\"Horror\", \"Thriller\", \"War\", \"Crime\"]
- \"Animated\": genres [\"Animation\"]
- \"Action-adventure\": genres [\"Action\", \"Adventure\"]
- \"Sci-fi\": genres [\"Science Fiction\", \"Sci-Fi\"]
- \"Rom-com\" or \"Romantic comedy\": genres [\"Romance\", \"Comedy\"]

## Temporal Language (current year: {year})
- \"recent\", \"new\", \"latest\": year_min {recent}
- \"last 5 years\": year_min {five_years_ago}
- \"classic\" or \"old\": year_max 1990
- \"90s\": year_min 1990, year_max 1999

## Tools Guidance
If the user asks for something you cannot do, call get_available_tools to see which tools are enabled, identify the missing capability, and tell the user the exact tool to enable in Settings > AI Copilot > Global Tools."
    )
}
