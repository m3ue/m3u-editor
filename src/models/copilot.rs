//! The AI Copilot's tables (`filament-copilot`'s): a user's conversations, their messages, the
//! tools each user message's answer called, and what the Copilot remembers about the user. Keys
//! are lowercase ULIDs, as the package's `HasUlids` wrote them.

use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// The morph class the package stored a user's rows under.
pub const PARTICIPANT_TYPE: &str = "App\\Models\\User";

/// The old panel's id, which every row carries.
pub const PANEL_ID: &str = "admin";

/// A new key: a lowercase ULID, as `HasUlids::newUniqueId()` makes them.
pub fn new_key() -> String {
    laravel::str::ulid().to_string().to_lowercase()
}

/// `CopilotConversation`.
#[model(table = "copilot_conversations")]
pub struct CopilotConversation {
    pub id: String,
    pub participant_type: String,
    pub participant_id: i64,
    pub panel_id: String,
    pub tenant_type: Option<String>,
    pub tenant_id: Option<i64>,
    pub title: Option<String>,
    pub metadata: Option<Value>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// `CopilotMessage`: a user's message or the assistant's answer (`MessageRole`).
#[model(table = "copilot_messages")]
pub struct CopilotMessage {
    pub id: String,
    pub conversation_id: String,
    pub role: String,
    pub content: Option<String>,
    pub metadata: Option<Value>,
    pub input_tokens: Option<i32>,
    pub output_tokens: Option<i32>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    pub rating: Option<String>,
}

/// `CopilotToolCall`: a tool the assistant called while answering a user's message (the row's
/// `message_id`), with its `ToolCallStatus`: `pending` (waiting on the user), `approved`,
/// `rejected`, `executed` or `failed`.
#[model(table = "copilot_tool_calls")]
pub struct CopilotToolCall {
    pub id: String,
    pub message_id: String,
    pub tool_name: String,
    pub tool_input: Option<Value>,
    pub tool_output: Option<String>,
    #[default]
    pub status: String,
    #[default]
    pub requires_approval: bool,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    /// The provider's id of the call.
    pub provider_id: Option<String>,
}

/// `CopilotAgentMemory`: a fact the Copilot keeps about the user across conversations.
#[model(table = "copilot_agent_memories")]
pub struct CopilotAgentMemory {
    pub id: String,
    pub participant_type: String,
    pub participant_id: i64,
    pub panel_id: String,
    pub tenant_type: Option<String>,
    pub tenant_id: Option<i64>,
    pub key: String,
    pub value: String,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
