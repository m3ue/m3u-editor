//! The AI Copilot's chat: who may use it, a turn whose tools run straight away, a change that
//! waits on the user's approval, and the conversation it keeps.

use app::models::{CopilotAgentMemory, CopilotConversation, CopilotMessage, CopilotToolCall, User};
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use serde_json::json;

async fn user(email: &str, is_admin: bool, permissions: serde_json::Value) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", is_admin)
                .set("permissions", permissions)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn setting(name: &str, payload: serde_json::Value) -> laravel::Result<()> {
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", name)
                    .set("payload", payload),
            ],
            ["group", "name"],
            ["payload"],
        )
        .await?;
    Ok(())
}

async fn switch_on() -> laravel::Result<()> {
    setting("copilot_enabled", json!(true)).await?;
    setting("copilot_provider", json!("anthropic")).await?;
    setting("copilot_api_key", json!("sk-test")).await?;
    setting(
        "copilot_quick_actions",
        json!([{"label": "Status", "prompt": "How are my playlists?"}]),
    )
    .await
}

fn tool_use(id: &str, name: &str, input: serde_json::Value) -> serde_json::Value {
    json!({
        "content": [{"type": "tool_use", "id": id, "name": name, "input": input}],
        "usage": {"input_tokens": 100, "output_tokens": 10},
    })
}

fn text(answer: &str) -> serde_json::Value {
    json!({"content": [{"type": "text", "text": answer}], "usage": {"input_tokens": 120, "output_tokens": 20}})
}

#[laravel::test]
async fn only_users_allowed_to_use_it_reach_it_once_it_is_set_up(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true, json!([])).await?;
    let bob = user("bob@example.com", false, json!([])).await?;

    app.get("/copilot/conversations")
        .acting_as(&admin)
        .await
        .assert_forbidden();
    app.get("/")
        .acting_as(&admin)
        .await
        .assert_inertia()
        .equals("copilot", json!(null));

    switch_on().await?;
    app.get("/copilot/conversations").acting_as(&admin).await.assert_ok();
    app.get("/")
        .acting_as(&admin)
        .await
        .assert_inertia()
        .equals("copilot.quick_actions.0.label", json!("Status"));
    app.get("/copilot/conversations")
        .acting_as(&bob)
        .await
        .assert_forbidden();

    let carol = user("carol@example.com", false, json!(["use_ai_copilot"])).await?;
    app.get("/copilot/conversations").acting_as(&carol).await.assert_ok();
    Ok(())
}

#[laravel::test]
async fn a_turn_runs_its_tools_and_keeps_the_conversation(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true, json!([])).await?;
    switch_on().await?;
    let http = client::fake().with(
        "https://api.anthropic.com/v1/messages",
        client::sequence()
            .push(tool_use(
                "toolu_1",
                "remember",
                json!({"key": "preferred_playlist", "value": "Sports"}),
            ))
            .push(text("I'll remember that you prefer **Sports**.")),
    );

    let response = app
        .post("/copilot/messages")
        .acting_as(&admin)
        .json(json!({"content": "Remember that I prefer my Sports playlist"}))
        .await;
    response.assert_ok();
    let body = response.text();
    assert!(body.contains("event: conversation"));
    assert!(body.contains("event: tool"));
    assert!(body.contains("I'll remember that you prefer **Sports**."));

    let conversation = CopilotConversation::query().first().await?.or_abort(404)?;
    assert_eq!(conversation.participant_id, admin.id);
    assert_eq!(
        conversation.title.as_deref(),
        Some("Remember that I prefer my Sports playlist")
    );
    let messages = CopilotMessage::query().order_by(col("created_at").asc()).get().await?;
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1].role, "assistant");
    assert_eq!(
        (messages[1].input_tokens, messages[1].output_tokens),
        (Some(220), Some(30))
    );
    let call = CopilotToolCall::query().first().await?.or_abort(404)?;
    assert_eq!(
        (call.tool_name.as_str(), call.status.as_str()),
        ("remember", "executed")
    );
    assert_eq!(call.message_id.trim(), messages[0].id.trim());
    assert_eq!(call.provider_id.as_deref(), Some("toolu_1"));
    let memory = CopilotAgentMemory::query().first().await?.or_abort(404)?;
    assert_eq!(
        (memory.key.as_str(), memory.value.as_str()),
        ("preferred_playlist", "Sports")
    );

    // The tool's result went back with the call, and the system prompt lists the resources
    http.assert_sent(|request| {
        let body: serde_json::Value = serde_json::from_slice(request.body()).unwrap_or_default();
        body["messages"][2]["content"][0]["type"] == json!("tool_result")
            && body["messages"][2]["content"][0]["content"] == json!("Remembered \"preferred_playlist\".")
            && body["system"]
                .as_str()
                .is_some_and(|system| system.contains("- playlist_auths: Playlist Auths"))
    });

    // The thread reads back with the call on the user's message
    let thread = app
        .get(format!("/copilot/conversations/{}", conversation.id.trim()))
        .acting_as(&admin)
        .await;
    thread.assert_ok();
    let thread: serde_json::Value = thread.json();
    assert_eq!(thread["messages"][0]["tool_calls"][0]["label"], json!("Remember"));
    assert_eq!(
        thread["messages"][1]["content"],
        json!("I'll remember that you prefer **Sports**.")
    );

    // Another user can't read it
    let other = user("other@example.com", true, json!([])).await?;
    app.get(format!("/copilot/conversations/{}", conversation.id.trim()))
        .acting_as(&other)
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn a_change_waits_for_the_users_approval(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true, json!([])).await?;
    switch_on().await?;
    let auth_id: i64 = db::table("playlist_auths")
        .insert_get_id(
            Values::new()
                .set("name", "Living room")
                .set("user_id", admin.id)
                .set("username", "living")
                .set("password", "secret"),
            "id",
        )
        .await?;
    let _http = client::fake().with(
        "https://api.anthropic.com/v1/messages",
        client::sequence()
            .push(tool_use(
                "toolu_1",
                "update_record",
                json!({"resource": "playlist_auths", "id": auth_id, "data": {"name": "Den"}}),
            ))
            .push(text("Renamed it to Den.")),
    );

    let response = app
        .post("/copilot/messages")
        .acting_as(&admin)
        .json(json!({"content": "Rename my Living room auth to Den"}))
        .await;
    response.assert_ok();
    assert!(response.text().contains("\"status\":\"pending\""));
    let call = CopilotToolCall::query().first().await?.or_abort(404)?;
    assert_eq!((call.status.as_str(), call.requires_approval), ("pending", true));
    let name: Option<(String,)> = db::table("playlist_auths")
        .select(["name"])
        .filter(col("id").eq(auth_id))
        .first()
        .await?;
    assert_eq!(name.map(|(name,)| name).as_deref(), Some("Living room"));

    let conversation = CopilotConversation::query().first().await?.or_abort(404)?;
    let response = app
        .post(format!("/copilot/conversations/{}/decisions", conversation.id.trim()))
        .acting_as(&admin)
        .json(json!({"decisions": [{"id": call.id.trim(), "approved": true}]}))
        .await;
    response.assert_ok();
    assert!(response.text().contains("Renamed it to Den."));
    let call = CopilotToolCall::query().first().await?.or_abort(404)?;
    assert_eq!(call.status, "executed");
    let name: Option<(String,)> = db::table("playlist_auths")
        .select(["name"])
        .filter(col("id").eq(auth_id))
        .first()
        .await?;
    assert_eq!(name.map(|(name,)| name).as_deref(), Some("Den"));
    let user_message = CopilotMessage::query()
        .filter(col("role").eq("user"))
        .first()
        .await?
        .or_abort(404)?;
    assert!(user_message.metadata.is_none());

    // Nothing waits any more
    app.post(format!("/copilot/conversations/{}/decisions", conversation.id.trim()))
        .acting_as(&admin)
        .json(json!({"decisions": []}))
        .await
        .assert_status(409);
    Ok(())
}
