//! The AI Copilot's chat (the old panel's `CopilotChat` and its stream controller): JSON routes
//! over the user's conversations, and the turns, streamed as server-sent events while
//! `crate::copilot::agent` runs them in the background.

use laravel::auth::Authenticated;
use laravel::db::col;
use laravel::http::sse::{Event as SseEvent, EventStream};
use laravel::model::update;
use laravel::prelude::*;
use laravel_rust_wayfinder::typescript;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::copilot::agent::{self, Decision, Event, MessageView};
use crate::copilot::{Context, available_to};
use crate::http::handlers::ui::resource::list::since;
use crate::models::copilot::{PANEL_ID, PARTICIPANT_TYPE};
use crate::models::{CopilotConversation, CopilotMessage, User};
use crate::support::app_time;
use crate::support::settings::GeneralSettings;
use laravel::lang;

pub fn routes(route: &mut Router) {
    route.get("/copilot/context", context_window);
    route.get("/copilot/conversations", conversations);
    route.get("/copilot/conversations/{record}", show);
    route.delete("/copilot/conversations/{record}", destroy);
    route.post("/copilot/conversations/{record}/decisions", decide);
    route.post("/copilot/messages", send);
    route.post("/copilot/messages/{record}/rating", rate);
}

/// A quick action the chat offers before the first message (Settings > AI Copilot's).
#[typescript]
#[derive(Debug, Clone, Serialize)]
pub struct QuickAction {
    label: String,
    prompt: String,
}

/// The Copilot as every page sees it, while the user may chat with it.
#[typescript]
#[derive(Debug, Clone, Serialize)]
pub struct CopilotProps {
    quick_actions: Vec<QuickAction>,
    model: Option<String>,
    provider: Option<String>,
    timeout_seconds: Option<i64>,
}

/// The shared prop: `None` while the Copilot is off, not set up, or not the user's to use.
pub fn props(user: &User, settings: &GeneralSettings) -> Option<CopilotProps> {
    if !available_to(user, settings) {
        return None;
    }
    let configured = crate::ai::Provider::configured(settings);
    let model = configured.as_ref().map(|provider| provider.model.clone());
    let provider = configured.as_ref().map(|provider| {
        crate::ai::PROVIDERS
            .iter()
            .find(|(key, _)| *key == provider.name)
            .map_or_else(|| provider.name.clone(), |(_, label)| (*label).to_owned())
    });
    let timeout_seconds = settings.value("copilot_timeout_seconds").and_then(|value| match value {
        Value::Number(number) => number.as_i64().filter(|seconds| *seconds > 0),
        Value::String(text) => text.trim().parse::<i64>().ok().filter(|seconds| *seconds > 0),
        _ => None,
    });
    // `buildQuickActions()`: the EPG mapper's first while its tool is on
    let epg_mapper = settings
        .value("copilot_global_tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| {
            tools
                .iter()
                .any(|tool| tool.as_str() == Some("App\\Filament\\CopilotTools\\EpgMappingStateTool"))
        })
        .then(|| QuickAction {
            label: lang::get!("Map EPG Channels"),
            prompt: "I want to map EPG guide data to my playlist channels. Call the EPG mapping state tool now without a playlist_id to list all available playlists and their mapped/unmapped counts.".to_owned(),
        });
    let quick_actions = epg_mapper
        .into_iter()
        .chain(
            settings
                .value("copilot_quick_actions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|action| {
                    Some(QuickAction {
                        label: action["label"].as_str()?.trim().to_owned(),
                        prompt: action["prompt"].as_str()?.trim().to_owned(),
                    })
                })
                .filter(|action| !action.label.is_empty() && !action.prompt.is_empty()),
        )
        .collect();
    Some(CopilotProps {
        quick_actions,
        model,
        provider,
        timeout_seconds,
    })
}

pub(super) fn access(user: &User, settings: &GeneralSettings) -> laravel::Result<()> {
    laravel::abort_unless(available_to(user, settings), 403)
}

/// The signed-in user's Copilot context, or a 403 when the Copilot isn't theirs to use.
async fn context(user: User) -> laravel::Result<Context> {
    let settings = GeneralSettings::load().await?;
    access(&user, &settings)?;
    Ok(Context { user, settings })
}

async fn owned(context: &Context, id: &str) -> laravel::Result<CopilotConversation> {
    agent::conversation(context, id).await?.or_abort(404)
}

#[derive(Serialize)]
pub struct ConversationItem {
    id: String,
    title: String,
    ago: String,
}

#[derive(Serialize)]
pub struct ContextWindowView {
    context_window: Option<i64>,
}

/// Best-effort lookup of the active model's maximum context window (cached for 10 minutes).
pub async fn context_window(Authenticated(user): Authenticated<User>) -> laravel::Result<Json<ContextWindowView>> {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    let context = context(user).await?;
    let Some(provider) = crate::ai::Provider::configured(&context.settings) else {
        return Ok(Json(ContextWindowView { context_window: None }));
    };
    let key = (provider.name.clone(), provider.url.clone(), provider.model.clone());
    static CACHE: OnceLock<Mutex<Option<((String, String, String), Instant, Option<i64>)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some((cached_key, cached_at, value)) = guard.as_ref()
        && *cached_key == key
        && cached_at.elapsed() < Duration::from_secs(600)
    {
        return Ok(Json(ContextWindowView { context_window: *value }));
    }
    let value = provider.context_window().await;
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((key, Instant::now(), value));
    }
    Ok(Json(ContextWindowView { context_window: value }))
}

/// The user's conversations, newest first.
pub async fn conversations(Authenticated(user): Authenticated<User>) -> laravel::Result<Json<Vec<ConversationItem>>> {
    let context = context(user).await?;
    Ok(Json(list(&context).await?))
}

async fn list(context: &Context) -> laravel::Result<Vec<ConversationItem>> {
    let timezone = app_time::timezone(Some(&context.settings.timezone_name()));
    let now = laravel::time::Timestamp::now();
    Ok(CopilotConversation::query()
        .filter(
            col("participant_type").eq(PARTICIPANT_TYPE)
                & col("participant_id").eq(context.user.id)
                & col("panel_id").eq(PANEL_ID),
        )
        .order_by(col("updated_at").desc())
        .limit(100)
        .get()
        .await?
        .into_iter()
        .map(|conversation| ConversationItem {
            id: conversation.id.trim().to_owned(),
            title: conversation.title.unwrap_or_else(|| agent::NEW_CONVERSATION.to_owned()),
            ago: conversation
                .updated_at
                .map(|at| since(at, now, &timezone))
                .unwrap_or_default(),
        })
        .collect())
}

#[derive(Serialize)]
pub struct Thread {
    id: String,
    title: String,
    messages: Vec<MessageView>,
}

/// A conversation's messages, with the calls still waiting on the user.
pub async fn show(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<String>,
) -> laravel::Result<Json<Thread>> {
    let context = context(user).await?;
    let conversation = owned(&context, &id).await?;
    Ok(Json(Thread {
        messages: agent::messages(&context, &conversation).await?,
        id: conversation.id.trim().to_owned(),
        title: conversation.title.unwrap_or_else(|| agent::NEW_CONVERSATION.to_owned()),
    }))
}

/// Deletes a conversation (its messages and calls go with it).
pub async fn destroy(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<String>,
) -> laravel::Result<Json<Vec<ConversationItem>>> {
    let context = context(user).await?;
    owned(&context, &id).await?.delete().await?;
    Ok(Json(list(&context).await?))
}

#[laravel::input]
#[validate(anyone)]
pub struct MessageInput {
    conversation_id: Option<String>,
    #[validate(required, max_length(20000))]
    content: String,
}

/// The user's message, and the turn that answers it, streamed: `conversation` (the
/// conversation, new or not), `message` (the user's, saved), then the turn's events.
pub async fn send(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<MessageInput>,
) -> laravel::Result<EventStream> {
    let context = context(user).await?;
    let content = input.content.trim().to_owned();
    let conversation = match input.conversation_id.filter(|id| !id.is_empty()) {
        Some(id) => owned(&context, &id).await?,
        None => agent::start_conversation(&context, &content).await?,
    };
    let header = json!({"type": "conversation", "id": conversation.id.trim(), "title": conversation.title});
    let (events, receiver) = mpsc::unbounded_channel();
    let message = agent::send(context, conversation, content, events).await?;
    Ok(stream(
        vec![header, json!({"type": "message", "message": message})],
        receiver,
    ))
}

#[laravel::input]
#[validate(anyone)]
pub struct DecisionsInput {
    /// `[{id, approved, answer}]`: the calls' keys, and the user's decision on each.
    decisions: Value,
}

/// The user's decisions on the calls waiting on them, and the rest of the turn, streamed.
pub async fn decide(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<String>,
    Valid(input): Valid<DecisionsInput>,
) -> laravel::Result<EventStream> {
    let context = context(user).await?;
    let conversation = owned(&context, &id).await?;
    let decisions = input
        .decisions
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|decision| {
            Some(Decision {
                call_id: decision["id"].as_str()?.to_owned(),
                approved: decision["approved"].as_bool().unwrap_or(false),
                answer: decision["answer"]
                    .as_str()
                    .map(|answer| answer.trim().to_owned())
                    .filter(|answer| !answer.is_empty()),
            })
        })
        .collect();
    let (events, receiver) = mpsc::unbounded_channel();
    let resumed = agent::decide(context, conversation, decisions, events).await?;
    laravel::abort_unless(resumed, 409)?;
    Ok(stream(Vec::new(), receiver))
}

/// `first`, then the turn's events as they come, each named by its type.
fn stream(first: Vec<Value>, mut receiver: mpsc::UnboundedReceiver<Event>) -> EventStream {
    EventStream::channel(async move |sender| {
        for event in first {
            sender.send(named(event)).await?;
        }
        while let Some(event) = receiver.recv().await {
            sender.send(named(serde_json::to_value(&event)?)).await?;
        }
        Ok(())
    })
}

fn named(event: Value) -> SseEvent {
    let name = event["type"].as_str().unwrap_or("update").to_owned();
    SseEvent::new(name, Json(event))
}

#[laravel::input]
#[validate(anyone)]
pub struct RatingInput {
    /// `up`, `down`, or none to clear it.
    rating: Option<String>,
}

/// Rates one of the assistant's answers (`CopilotMessage::rating`).
pub async fn rate(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<String>,
    Valid(input): Valid<RatingInput>,
) -> laravel::Result<Json<Value>> {
    let context = context(user).await?;
    let mut message = CopilotMessage::query()
        .filter(col("id").eq(id.as_str()) & col("role").eq("assistant"))
        .first()
        .await?
        .or_abort(404)?;
    owned(&context, message.conversation_id.trim()).await?;
    let rating = input.rating.filter(|rating| matches!(rating.as_str(), "up" | "down"));
    update!(message { rating: rating.clone() }).await?;
    Ok(Json(json!({"rating": rating})))
}
