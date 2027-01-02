//! A Copilot turn (`CopilotAgent`, on the framework's AI SDK agent loop): the model's steps on
//! the conversation, the tools each calls, and its answer, kept in the `copilot_*` tables as the
//! package kept them. A call that needs the user (an approval, or `ask_user`'s question) pauses
//! the turn: its messages so far wait in the user message's `metadata.turn` until the user
//! decides, and the turn resumes from there with their decisions.
//!
//! The model is told the earlier turns as text (the user's messages and the answers); the tools
//! a turn called stay in the turn.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use laravel::ai;
use laravel::db::col;
use laravel::model::{create, update};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::tools::{self, ASK_USER, records};
use super::{Context, Tool};
use crate::ai::Provider;
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::models::copilot::{PANEL_ID, PARTICIPANT_TYPE, new_key};
use crate::models::{CopilotConversation, CopilotMessage, CopilotToolCall};
use crate::support::app_time;

/// The default maximum steps (model calls) one turn takes before it stops.
pub const DEFAULT_MAX_STEPS: usize = 15;
pub const MIN_MAX_STEPS: usize = 1;
pub const MAX_MAX_STEPS: usize = 100;

/// The configured step limit for a turn, clamped to `MIN_MAX_STEPS..=MAX_MAX_STEPS`.
fn max_steps(settings: &crate::support::settings::GeneralSettings) -> usize {
    settings
        .value("copilot_max_steps")
        .map_or(DEFAULT_MAX_STEPS, max_steps_from_value)
}

fn max_steps_from_value(value: &Value) -> usize {
    let raw = value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()));
    match raw.and_then(|n| (n > 0).then(|| usize::try_from(n).unwrap_or(MAX_MAX_STEPS))) {
        Some(value) => value.clamp(MIN_MAX_STEPS, MAX_MAX_STEPS),
        None => DEFAULT_MAX_STEPS,
    }
}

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
    pub context_tokens: Option<i64>,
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
            // An approved call still marked for approval waits on the rest of its step
            status: if call.status == "approved" && !call.requires_approval {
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
            context_tokens: message
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.get("context_tokens"))
                .and_then(Value::as_i64)
                .filter(|tokens| *tokens > 0),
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
        context_tokens: None,
        tool_calls: Vec::new(),
    };
    laravel::task::spawn(async move {
        let turn = Turn::Start { history, content };
        if let Err(error) = run(
            Arc::new(context),
            &conversation,
            message,
            turn,
            Usage::default(),
            &events,
        )
        .await
        {
            let _ = events.send(Event::Error {
                message: crate::ai::described(error).to_string(),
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

/// What the model is told the user said when they reject a call.
const REJECTED: &str = "The user rejected this tool call. Do not try it again unless they ask.";

/// The user's decisions on the calls their latest message's turn waits on: each approved call
/// runs (an answered question answers), the rest are rejected, then the turn carries on in the
/// background. `false` when nothing waits. A turn paused before the Copilot ran on the AI SDK
/// can't carry on, so its calls are set aside as a new message sets them aside.
pub async fn decide(
    context: Context,
    conversation: CopilotConversation,
    decisions: Vec<Decision>,
    events: mpsc::UnboundedSender<Event>,
) -> laravel::Result<bool> {
    let Some(mut message) = latest_user_message(&conversation).await? else {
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
    let Ok(messages) = serde_json::from_value::<Vec<ai::Message>>(turn) else {
        reject_waiting(&conversation).await?;
        return Ok(false);
    };
    let tools = tools::for_context(&context);
    let mut metadata = message.metadata.clone().unwrap_or_else(|| json!({}));
    let mut saved = metadata
        .get("pending_decisions")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut still_waiting = Vec::new();
    let now = fresh_timestamp().await?;
    for mut call in waiting {
        let key = call.id.trim().to_owned();
        let Some(decision) = decisions.iter().find(|decision| decision.call_id == key) else {
            still_waiting.push(call);
            continue;
        };
        let approved = decision.approved || call.tool_name == ASK_USER;
        saved.insert(
            key,
            json!({
                "approved": approved,
                "answer": decision.answer,
            }),
        );
        if approved {
            update!(call {
                status: "approved",
                updated_at: Some(now)
            })
            .await?;
        } else {
            update!(call {
                status: "rejected",
                tool_output: Some(REJECTED.to_owned()),
                updated_at: Some(now)
            })
            .await?;
        }
        let _ = events.send(Event::Tool {
            message_id: message.id.trim().to_owned(),
            call: CallView::of(&call, &tools),
        });
    }
    // Wait until every pending call in this step has a decision before resuming the turn.
    if !still_waiting.is_empty() {
        metadata["pending_decisions"] = Value::Object(saved);
        update!(message {
            metadata: Some(metadata),
            updated_at: Some(now)
        })
        .await?;
        return Ok(true);
    }
    // All pending calls are decided: build the full batch of decisions and resume.
    let all_calls: Vec<CopilotToolCall> = CopilotToolCall::query()
        .filter(col("message_id").eq(message.id.as_str()))
        .order_by(col("created_at").asc())
        .order_by(col("id").asc())
        .get()
        .await?;
    let mut answers = ai::Decisions::new();
    for call in all_calls {
        let Some(entry) = saved.get(call.id.trim()) else {
            continue;
        };
        let call_id = call.provider_id.clone().unwrap_or_default();
        let approved = entry.get("approved").and_then(Value::as_bool).unwrap_or(false);
        let answer = entry.get("answer").and_then(Value::as_str).map(str::to_owned);
        answers = match answer {
            Some(answer) if call.tool_name == ASK_USER => {
                let mut arguments = call.tool_input.clone().unwrap_or_else(|| json!({}));
                arguments["answer"] = json!(answer);
                answers.with(call_id, ai::Decision::edit(arguments))
            }
            _ if approved || call.tool_name == ASK_USER => answers.with(call_id, ai::Decision::approve()),
            _ => answers.with(call_id, ai::Decision::reject(REJECTED)),
        };
    }
    if let Some(map) = metadata.as_object_mut() {
        map.remove("pending_decisions");
    }
    update!(message {
        metadata: Some(metadata),
        updated_at: Some(now)
    })
    .await?;
    let usage = Usage::from_metadata(message.metadata.as_ref());
    laravel::task::spawn(async move {
        let turn = Turn::Resume {
            messages,
            decisions: answers,
        };
        if let Err(error) = run(Arc::new(context), &conversation, message, turn, usage, &events).await {
            let _ = events.send(Event::Error {
                message: crate::ai::described(error).to_string(),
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

    fn add(self, usage: &ai::Usage) -> Self {
        Self {
            input: self
                .input
                .saturating_add(i64::try_from(usage.input_tokens).unwrap_or(i64::MAX)),
            output: self
                .output
                .saturating_add(i64::try_from(usage.output_tokens).unwrap_or(i64::MAX)),
        }
    }
}

/// Where a turn starts: the user's new message after the earlier turns, or a paused turn's
/// messages with the user's decisions on the calls it waits on.
enum Turn {
    Start {
        history: Vec<ai::Message>,
        content: String,
    },
    Resume {
        messages: Vec<ai::Message>,
        decisions: ai::Decisions,
    },
}

/// The turn's steps on the AI SDK's agent loop, until the model answers or a call waits on the
/// user. Each call is kept in `copilot_tool_calls` as it starts and finishes.
async fn run(
    context: Arc<Context>,
    conversation: &CopilotConversation,
    mut message: CopilotMessage,
    turn: Turn,
    usage: Usage,
    events: &mpsc::UnboundedSender<Event>,
) -> laravel::Result<()> {
    let Some(provider) = super::configured(&context.settings) else {
        return Err(laravel::Error::msg(
            "The AI Copilot isn't set up. Choose a provider under Settings > AI Copilot.",
        ));
    };
    let recorder = Recorder {
        message_id: message.id.trim().to_owned(),
        tools: Arc::new(tools::for_context(&context)),
        events: events.clone(),
        failed: Arc::default(),
    };
    let last_context_tokens: Arc<Mutex<Option<i64>>> = Arc::new(Mutex::new(
        message
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get("context_tokens"))
            .and_then(Value::as_i64)
            .filter(|tokens| *tokens > 0),
    ));
    let step_limit = max_steps(&context.settings);
    let system = system_prompt(&context, &provider).await?;
    let mut agent = provider
        .agent(system)
        .max_steps(step_limit)
        .repair_unknown_tools(true)
        .on_tool_start({
            let recorder = recorder.clone();
            move |call| {
                let (recorder, call) = (recorder.clone(), call.clone());
                async move { recorder.report(recorder.started(&call).await) }
            }
        })
        .on_tool_finish({
            let recorder = recorder.clone();
            move |result| {
                let (recorder, result) = (recorder.clone(), result.clone());
                async move { recorder.report(recorder.finished(&result).await) }
            }
        })
        .on_step_finish({
            let recorder = recorder.clone();
            let last_context_tokens = Arc::clone(&last_context_tokens);
            move |step| {
                let (recorder, results) = (recorder.clone(), step.tool_results.clone());
                let step_input = i64::try_from(step.usage.input_tokens).ok().filter(|n| *n > 0);
                let last_context_tokens = Arc::clone(&last_context_tokens);
                async move {
                    if let Some(tokens) = step_input {
                        *last_context_tokens.lock().unwrap_or_else(PoisonError::into_inner) = Some(tokens);
                    }
                    for result in results {
                        // A call of a tool that doesn't exist, which never started
                        let missing = recorder.row(&result.id).await.map(|row| row.is_none());
                        if !matches!(missing, Ok(false)) {
                            recorder.report(recorder.finished(&result).await);
                        }
                    }
                }
            }
        });
    for (index, tool) in recorder.tools.iter().enumerate() {
        let handler = {
            let (context, recorder) = (Arc::clone(&context), recorder.clone());
            move |call: ai::ToolContext, arguments: Value| {
                let (context, recorder) = (Arc::clone(&context), recorder.clone());
                async move {
                    match recorder.tools[index].run(&context, arguments).await {
                        Ok(output) => Ok(ai::ToolOutput::text(output)),
                        Err(error) => {
                            recorder
                                .failed
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .insert(call.tool_call_id);
                            Ok(ai::ToolOutput::text(format!("The tool call failed: {error}")))
                        }
                    }
                }
            }
        };
        let approvals = Arc::clone(&recorder.tools);
        agent = agent.tool(
            ai::Tool::dynamic(
                tool.name(),
                tool.description(&context),
                tool.parameters(&context),
                handler,
            )
            .sequential(true)
            .require_approval_when(move |_, arguments| approvals[index].approval(arguments).map(ai::Approval::from)),
        );
    }
    let response = match turn {
        Turn::Start { history, content } => agent.messages(history).prompt(content).await?,
        Turn::Resume { messages, decisions } => agent.messages(messages).approvals(decisions).await?,
    };
    let usage = usage.add(&response.usage);
    if response.is_awaiting_approval() {
        for pending in &response.pending_approvals {
            let now = fresh_timestamp().await?;
            let row = create!(CopilotToolCall {
                id: new_key(),
                message_id: message.id.trim(),
                tool_name: pending.tool.clone(),
                tool_input: pending.arguments.clone(),
                status: "pending",
                requires_approval: true,
                provider_id: pending.id.clone(),
                created_at: Some(now),
                updated_at: Some(now),
            })
            .await?;
            recorder.tell(&row);
        }
        let mut metadata = message
            .metadata
            .clone()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        metadata["turn"] = serde_json::to_value(&response.messages)?;
        metadata["usage"] = json!({"input": usage.input, "output": usage.output});
        if let Some(tokens) = *last_context_tokens.lock().unwrap_or_else(PoisonError::into_inner) {
            metadata["context_tokens"] = json!(tokens);
        }
        update!(message {
            metadata: Some(metadata)
        })
        .await?;
        return Ok(());
    }
    let content = if response.stopped_by == ai::StoppedBy::MaxSteps {
        format!(
            "{}\n\nI stopped after {step_limit} steps without finishing. Tell me how you'd like to continue.",
            response.text
        )
        .trim()
        .to_owned()
    } else {
        response.text
    };
    let context_tokens = *last_context_tokens.lock().unwrap_or_else(PoisonError::into_inner);
    answer(conversation, &mut message, content, usage, context_tokens, events).await
}

/// Keeps a turn's tool calls in `copilot_tool_calls` and tells the chat about each.
#[derive(Clone)]
struct Recorder {
    message_id: String,
    tools: Arc<Vec<Box<dyn Tool>>>,
    events: mpsc::UnboundedSender<Event>,
    /// The calls whose tool failed, which the model is told as a result.
    failed: Arc<Mutex<HashSet<String>>>,
}

impl Recorder {
    async fn row(&self, call_id: &str) -> laravel::Result<Option<CopilotToolCall>> {
        CopilotToolCall::query()
            .filter(col("message_id").eq(self.message_id.as_str()) & col("provider_id").eq(call_id))
            .first()
            .await
    }

    /// A call starts: a new row, or the waiting one the user approved (with `ask_user`'s answer).
    async fn started(&self, call: &ai::ToolCall) -> laravel::Result<()> {
        let now = fresh_timestamp().await?;
        let row = match self.row(&call.id).await? {
            Some(mut row) => {
                update!(row {
                    status: "approved",
                    requires_approval: false,
                    tool_input: Some(call.arguments.clone()),
                    updated_at: Some(now)
                })
                .await?;
                row
            }
            None => {
                create!(CopilotToolCall {
                    id: new_key(),
                    message_id: self.message_id.as_str(),
                    tool_name: call.name.clone(),
                    tool_input: call.arguments.clone(),
                    status: "approved",
                    requires_approval: false,
                    provider_id: call.id.clone(),
                    created_at: Some(now),
                    updated_at: Some(now),
                })
                .await?
            }
        };
        self.tell(&row);
        Ok(())
    }

    /// A call finishes: its status (`executed`, `failed` or `rejected`) and what the model is told.
    async fn finished(&self, result: &ai::ToolResult) -> laravel::Result<()> {
        let failed = result.failed
            || self
                .failed
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(&result.id);
        let status = match (result.denied, failed) {
            (true, _) => "rejected",
            (false, true) => "failed",
            (false, false) => "executed",
        };
        let output = result.output.as_text();
        let now = fresh_timestamp().await?;
        let row = match self.row(&result.id).await? {
            Some(mut row) => {
                update!(row {
                    status: status,
                    tool_output: Some(output),
                    updated_at: Some(now)
                })
                .await?;
                row
            }
            None => {
                create!(CopilotToolCall {
                    id: new_key(),
                    message_id: self.message_id.as_str(),
                    tool_name: result.name.clone(),
                    tool_input: result.arguments.clone(),
                    tool_output: output,
                    status: status,
                    requires_approval: false,
                    provider_id: result.id.clone(),
                    created_at: Some(now),
                    updated_at: Some(now),
                })
                .await?
            }
        };
        self.tell(&row);
        Ok(())
    }

    fn tell(&self, row: &CopilotToolCall) {
        let _ = self.events.send(Event::Tool {
            message_id: self.message_id.clone(),
            call: CallView::of(row, &self.tools),
        });
    }

    /// A hook can't fail the turn, so a call it couldn't keep is reported.
    fn report(&self, result: laravel::Result<()>) {
        if let Err(error) = result {
            laravel::report(error);
        }
    }
}

/// The assistant's answer: saved with the turn's tokens, and the paused steps let go.
async fn answer(
    conversation: &CopilotConversation,
    message: &mut CopilotMessage,
    content: String,
    usage: Usage,
    context_tokens: Option<i64>,
    events: &mpsc::UnboundedSender<Event>,
) -> laravel::Result<()> {
    release_turn(message).await?;
    let now = fresh_timestamp().await?;
    let input_tokens = usage.input.clamp(0, i32::MAX as i64) as i32;
    let output_tokens = usage.output.clamp(0, i32::MAX as i64) as i32;
    let metadata = context_tokens.map(|tokens| json!({"context_tokens": tokens}));
    let saved = create!(CopilotMessage {
        id: new_key(),
        conversation_id: conversation.id.trim(),
        role: "assistant",
        content: content.clone(),
        input_tokens,
        output_tokens,
        metadata: metadata,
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
            context_tokens,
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
    metadata.remove("context_tokens");
    metadata.remove("usage");
    metadata.remove("pending_decisions");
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

/// A new message moves on from a turn still waiting on the user: its calls are rejected, with
/// those approved already, which waited on the rest.
async fn reject_waiting(conversation: &CopilotConversation) -> laravel::Result<()> {
    let Some(mut message) = latest_user_message(conversation).await? else {
        return Ok(());
    };
    let undecided = CopilotToolCall::query()
        .filter(
            col("message_id").eq(message.id.as_str())
                & col("status").is_in(["pending", "approved"])
                & col("requires_approval").eq(true),
        )
        .get()
        .await?;
    for mut call in undecided {
        update!(call {
            status: "rejected",
            tool_output: Some("The user moved on without deciding.".to_owned())
        })
        .await?;
    }
    release_turn(&mut message).await
}

/// The earlier turns as the model is told them: the user's messages and the answers.
async fn history(conversation: &CopilotConversation) -> laravel::Result<Vec<ai::Message>> {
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
                "user" => ai::Message::user(content),
                _ => ai::Message::assistant(content),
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn max_steps_falls_back_and_clamps() {
        assert_eq!(max_steps_from_value(&json!(null)), DEFAULT_MAX_STEPS);
        assert_eq!(max_steps_from_value(&json!(0)), DEFAULT_MAX_STEPS);
        assert_eq!(max_steps_from_value(&json!(-5)), DEFAULT_MAX_STEPS);
        assert_eq!(max_steps_from_value(&json!("invalid")), DEFAULT_MAX_STEPS);
        assert_eq!(max_steps_from_value(&json!(true)), DEFAULT_MAX_STEPS);
        assert_eq!(max_steps_from_value(&json!(1)), 1);
        assert_eq!(max_steps_from_value(&json!(25)), 25);
        assert_eq!(max_steps_from_value(&json!(" 30 ")), 30);
        assert_eq!(max_steps_from_value(&json!(500)), MAX_MAX_STEPS);
    }
}
