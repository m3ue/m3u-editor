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

/// A turn waiting on two changes of one step, which rename the auths `first` and `second`: its
/// conversation, its calls, and the provider, faked while it's held.
async fn two_renames_waiting(
    app: &Application,
    admin: &User,
) -> laravel::Result<(String, Vec<String>, client::HttpFake)> {
    let mut ids = Vec::new();
    for name in ["first", "second"] {
        let id: i64 = db::table("playlist_auths")
            .insert_get_id(
                Values::new()
                    .set("name", name)
                    .set("user_id", admin.id)
                    .set("username", name)
                    .set("password", "secret"),
                "id",
            )
            .await?;
        ids.push(id);
    }
    let rename = |call: &str, id: i64| {
        json!({
            "type": "tool_use",
            "id": call,
            "name": "update_record",
            "input": {"resource": "playlist_auths", "id": id, "data": {"name": "Renamed"}},
        })
    };
    let http = client::fake().with(
        "https://api.anthropic.com/v1/messages",
        client::sequence()
            .push(json!({
                "content": [rename("toolu_1", ids[0]), rename("toolu_2", ids[1])],
                "usage": {"input_tokens": 100, "output_tokens": 10},
            }))
            .push(text("All done.")),
    );
    app.post("/copilot/messages")
        .acting_as(admin)
        .json(json!({"content": "Rename both auths"}))
        .await
        .assert_ok();
    let conversation = CopilotConversation::query().first().await?.or_abort(404)?;
    let calls = CopilotToolCall::query()
        .order_by(col("provider_id").asc())
        .get()
        .await?;
    assert!(calls.iter().all(|call| call.status == "pending"));
    Ok((
        conversation.id.trim().to_owned(),
        calls.iter().map(|call| call.id.trim().to_owned()).collect(),
        http,
    ))
}

async fn statuses() -> laravel::Result<Vec<String>> {
    db::table("copilot_tool_calls")
        .order_by(col("provider_id").asc())
        .pluck("status")
        .await
}

async fn auth_names() -> laravel::Result<Vec<String>> {
    db::table("playlist_auths")
        .order_by(col("id").asc())
        .pluck("name")
        .await
}

/// A decision on one of a step's calls leaves the others waiting, and the turn goes on once each
/// has one.
#[laravel::test]
async fn a_step_waits_for_a_decision_on_each_of_its_calls(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true, json!([])).await?;
    switch_on().await?;
    let (conversation, calls, _http) = two_renames_waiting(&app, &admin).await?;
    let decide = |id: &str, approved: bool| {
        app.post(format!("/copilot/conversations/{conversation}/decisions"))
            .acting_as(&admin)
            .json(json!({"decisions": [{"id": id, "approved": approved}]}))
    };

    let response = decide(&calls[0], true).await;
    response.assert_ok();
    // Approved, and not running yet
    assert!(response.text().contains("\"status\":\"approved\""));
    assert!(!response.text().contains("All done."));
    assert_eq!(statuses().await?, ["approved", "pending"]);
    assert_eq!(auth_names().await?, ["first", "second"]);
    let thread: serde_json::Value = app
        .get(format!("/copilot/conversations/{conversation}"))
        .acting_as(&admin)
        .await
        .json();
    let mut shown: Vec<_> = thread["messages"][0]["tool_calls"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|call| call["status"].as_str())
        .collect();
    shown.sort_unstable();
    assert_eq!(shown, ["approved", "pending"]);

    let response = decide(&calls[1], false).await;
    response.assert_ok();
    assert!(response.text().contains("All done."));
    assert_eq!(statuses().await?, ["executed", "rejected"]);
    assert_eq!(auth_names().await?, ["Renamed", "second"]);
    let asked = CopilotMessage::query()
        .filter(col("role").eq("user"))
        .first()
        .await?
        .or_abort(404)?;
    assert!(asked.metadata.is_none());
    Ok(())
}

/// A new message sets aside the calls approved already along with those undecided.
#[laravel::test]
async fn moving_on_sets_a_half_decided_step_aside(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true, json!([])).await?;
    switch_on().await?;
    let (conversation, calls, _http) = two_renames_waiting(&app, &admin).await?;
    app.post(format!("/copilot/conversations/{conversation}/decisions"))
        .acting_as(&admin)
        .json(json!({"decisions": [{"id": calls[0], "approved": true}]}))
        .await
        .assert_ok();

    app.post("/copilot/messages")
        .acting_as(&admin)
        .json(json!({"conversation_id": conversation, "content": "Never mind"}))
        .await
        .assert_ok();
    assert_eq!(statuses().await?, ["rejected", "rejected"]);
    assert_eq!(auth_names().await?, ["first", "second"]);
    let asked = CopilotMessage::query()
        .filter(col("content").eq("Rename both auths"))
        .first()
        .await?
        .or_abort(404)?;
    assert!(asked.metadata.is_none());
    Ok(())
}

fn completion_call(id: &str, name: &str, arguments: serde_json::Value) -> serde_json::Value {
    json!({
        "choices": [{
            "message": {"role": "assistant", "content": null, "tool_calls": [{
                "id": id,
                "type": "function",
                "function": {"name": name, "arguments": arguments.to_string()},
            }]},
            "finish_reason": "tool_calls",
        }],
        "usage": {"prompt_tokens": 50, "completion_tokens": 5},
    })
}

fn completion(answer: &str) -> serde_json::Value {
    json!({
        "choices": [{"message": {"role": "assistant", "content": answer}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 60, "completion_tokens": 6},
    })
}

/// `ask_user` pauses the turn until the user answers, and the answer is the tool's result. Ollama
/// runs at the OpenAI-compatible `/v1` of its saved URL.
#[laravel::test]
async fn a_question_waits_for_the_users_answer(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true, json!([])).await?;
    setting("copilot_enabled", json!(true)).await?;
    setting("copilot_provider", json!("ollama")).await?;
    setting("copilot_url", json!("http://ollama.test:11434/")).await?;
    let http = client::fake().with(
        "http://ollama.test:11434/v1/chat/completions",
        client::sequence()
            .push(completion_call(
                "call_1",
                "ask_user",
                json!({"question": "Which playlist?", "options": ["Sports", "Movies"]}),
            ))
            .push(completion("Sports it is.")),
    );

    let response = app
        .post("/copilot/messages")
        .acting_as(&admin)
        .json(json!({"content": "Tidy up my playlist"}))
        .await;
    response.assert_ok();
    assert!(response.text().contains("\"status\":\"pending\""));
    assert!(response.text().contains("Which playlist?"));
    let call = CopilotToolCall::query().first().await?.or_abort(404)?;
    assert_eq!(call.tool_name, "ask_user");

    let conversation = CopilotConversation::query().first().await?.or_abort(404)?;
    let response = app
        .post(format!("/copilot/conversations/{}/decisions", conversation.id.trim()))
        .acting_as(&admin)
        .json(json!({"decisions": [{"id": call.id.trim(), "approved": false, "answer": "Sports"}]}))
        .await;
    response.assert_ok();
    assert!(response.text().contains("Sports it is."));
    let call = CopilotToolCall::query().first().await?.or_abort(404)?;
    assert_eq!(call.status, "executed");
    assert_eq!(call.tool_output.as_deref(), Some("The user answered: Sports"));
    assert_eq!(
        call.tool_input.as_ref().map(|input| &input["answer"]),
        Some(&json!("Sports"))
    );
    let answer = CopilotMessage::query()
        .filter(col("role").eq("assistant"))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!((answer.input_tokens, answer.output_tokens), (Some(110), Some(11)));

    http.assert_sent(|request| {
        let body: serde_json::Value = serde_json::from_slice(request.body()).unwrap_or_default();
        body["model"] == json!("llama3")
            && body["messages"]
                .as_array()
                .and_then(|messages| messages.last())
                .is_some_and(|last| last["role"] == json!("tool") && last["tool_call_id"] == json!("call_1"))
    });
    Ok(())
}

/// A turn paused in the format of the Copilot's own loop, before it ran on the AI SDK, can't
/// resume: its calls are set aside, as a new message sets them aside.
#[laravel::test]
async fn a_turn_paused_in_the_old_format_is_set_aside(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true, json!([])).await?;
    switch_on().await?;
    db::table("copilot_conversations")
        .insert(
            Values::new()
                .set("id", "01jconversation0000000000a")
                .set("participant_type", "App\\Models\\User")
                .set("participant_id", admin.id)
                .set("panel_id", "admin")
                .set("title", "Old")
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
        )
        .await?;
    db::table("copilot_messages")
        .insert(
            Values::new()
                .set("id", "01jmessage000000000000000a")
                .set("conversation_id", "01jconversation0000000000a")
                .set("role", "user")
                .set("content", "Rename it")
                .set(
                    "metadata",
                    json!({"turn": [{"role": "user", "message": "Rename it"}], "usage": {"input": 1, "output": 1}}),
                )
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
        )
        .await?;
    db::table("copilot_tool_calls")
        .insert(
            Values::new()
                .set("id", "01jcall0000000000000000000")
                .set("message_id", "01jmessage000000000000000a")
                .set("tool_name", "update_record")
                .set(
                    "tool_input",
                    json!({"resource": "playlist_auths", "id": 1, "data": {"name": "Den"}}),
                )
                .set("status", "pending")
                .set("requires_approval", true)
                .set("provider_id", "toolu_old")
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
        )
        .await?;
    let http = client::fake();

    app.post("/copilot/conversations/01jconversation0000000000a/decisions")
        .acting_as(&admin)
        .json(json!({"decisions": [{"id": "01jcall0000000000000000000", "approved": true}]}))
        .await
        .assert_status(409);
    let call = CopilotToolCall::query().first().await?.or_abort(404)?;
    assert_eq!(call.status, "rejected");
    let message = CopilotMessage::query().first().await?.or_abort(404)?;
    assert!(message.metadata.is_none());
    http.assert_nothing_sent();
    Ok(())
}

/// The chat's context meter: the prompt of the turn's last step, out of what Ollama loaded the
/// model with rather than what the model was made for, asked again until Ollama says.
#[laravel::test]
async fn the_chat_shows_how_full_the_models_context_is(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true, json!([])).await?;
    setting("copilot_enabled", json!(true)).await?;
    setting("copilot_provider", json!("ollama")).await?;
    setting("copilot_url", json!("http://ollama.test:11434")).await?;
    let loaded = json!({"models": [{"name": "llama3:latest", "context_length": 4096}]});
    let _http = client::fake()
        .with(
            "http://ollama.test:11434/v1/chat/completions",
            client::sequence()
                .push(completion_call("call_1", "remember", json!({"key": "a", "value": "b"})))
                .push(completion("Noted.")),
        )
        .with(
            "http://ollama.test:11434/api/ps",
            client::sequence().push(json!({"models": []})).push(loaded),
        )
        .with(
            "http://ollama.test:11434/api/show",
            json!({"model_info": {"llama.context_length": 131072}}),
        );
    let context_window = || async {
        let response = app.get("/copilot/context").acting_as(&admin).await;
        response.assert_ok();
        let body: serde_json::Value = response.json();
        body["context_window"].clone()
    };

    let page = app.get("/").acting_as(&admin).await;
    page.assert_inertia()
        .equals("copilot.model", json!("llama3"))
        .equals("copilot.timeout_seconds", json!(120));
    assert_eq!(context_window().await, json!(null));
    let response = app
        .post("/copilot/messages")
        .acting_as(&admin)
        .json(json!({"content": "Remember this"}))
        .await;
    response.assert_ok();
    // The last step's prompt, not the two steps' added up
    assert!(response.text().contains("\"context_tokens\":60"));
    assert_eq!(context_window().await, json!(4096));
    // Kept: the sequence has no third answer
    assert_eq!(context_window().await, json!(4096));

    let conversation = CopilotConversation::query().first().await?.or_abort(404)?;
    let thread: serde_json::Value = app
        .get(format!("/copilot/conversations/{}", conversation.id.trim()))
        .acting_as(&admin)
        .await
        .json();
    assert_eq!(thread["messages"][1]["context_tokens"], json!(60));
    Ok(())
}
