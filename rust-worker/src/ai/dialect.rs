//! How each provider's API writes a conversation and its tools, and reads the model's answer:
//! OpenAI's chat completions (and Ollama's chat, its near twin), Anthropic's messages and
//! Gemini's contents.

use serde_json::{Map, Value, json};

use super::{Message, Reply, ToolCall, ToolSpec};

/// The messages of OpenAI's chat completions, after the system prompt. Ollama's are the same,
/// but for a tool call's arguments, which it takes as an object rather than JSON text.
pub(super) fn chat_messages(system: &str, messages: &[Message], arguments_as_text: bool) -> Value {
    let mut written = vec![json!({"role": "system", "content": system})];
    for message in messages {
        written.push(match message {
            Message::User(text) => json!({"role": "user", "content": text}),
            Message::Assistant { text, tool_calls } if tool_calls.is_empty() => {
                json!({"role": "assistant", "content": text})
            }
            Message::Assistant { text, tool_calls } => json!({
                "role": "assistant",
                "content": if text.is_empty() { Value::Null } else { json!(text) },
                "tool_calls": tool_calls.iter().map(|call| json!({
                    "id": call.id,
                    "type": "function",
                    "function": {
                        "name": call.name,
                        "arguments": if arguments_as_text { json!(call.arguments.to_string()) } else { call.arguments.clone() },
                    },
                })).collect::<Vec<_>>(),
            }),
            Message::Tool { call_id, name, content } => {
                json!({"role": "tool", "tool_call_id": call_id, "tool_name": name, "content": content})
            }
        });
    }
    Value::Array(written)
}

/// The tools of OpenAI's chat completions and Ollama's chat.
pub(super) fn function_tools(tools: &[ToolSpec]) -> Value {
    tools
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "function": {"name": tool.name, "description": tool.description, "parameters": tool.parameters},
            })
        })
        .collect()
}

pub(super) fn completions_reply(body: &Value) -> Reply {
    let message = &body["choices"][0]["message"];
    Reply {
        text: message["content"].as_str().unwrap_or_default().to_owned(),
        tool_calls: calls(&message["tool_calls"]),
        input_tokens: body["usage"]["prompt_tokens"].as_i64().unwrap_or_default(),
        output_tokens: body["usage"]["completion_tokens"].as_i64().unwrap_or_default(),
    }
}

pub(super) fn ollama_reply(body: &Value) -> Reply {
    let message = &body["message"];
    Reply {
        text: message["content"].as_str().unwrap_or_default().to_owned(),
        tool_calls: calls(&message["tool_calls"]),
        input_tokens: body["prompt_eval_count"].as_i64().unwrap_or_default(),
        output_tokens: body["eval_count"].as_i64().unwrap_or_default(),
    }
}

/// The `tool_calls` of a chat message, whose arguments are JSON text (OpenAI's) or an object
/// (Ollama's, which names no call ids).
fn calls(tool_calls: &Value) -> Vec<ToolCall> {
    tool_calls
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|call| {
            let function = &call["function"];
            let name = function["name"].as_str()?.to_owned();
            let arguments = match &function["arguments"] {
                Value::String(text) => serde_json::from_str(text).unwrap_or_else(|_| json!({})),
                Value::Null => json!({}),
                other => other.clone(),
            };
            let id = call["id"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("call_{}", laravel::str::random(16)));
            Some(ToolCall {
                id,
                name,
                arguments,
                signature: None,
            })
        })
        .collect()
}

/// Anthropic's messages: an assistant's text and tool calls are content blocks, and the tools'
/// results go back as the next user message's blocks.
pub(super) fn anthropic_messages(messages: &[Message]) -> Value {
    let mut written: Vec<Value> = Vec::new();
    for message in messages {
        match message {
            Message::User(text) => written.push(json!({"role": "user", "content": text})),
            Message::Assistant { text, tool_calls } => {
                let mut blocks = Vec::new();
                if !text.is_empty() {
                    blocks.push(json!({"type": "text", "text": text}));
                }
                for call in tool_calls {
                    blocks.push(
                        json!({"type": "tool_use", "id": call.id, "name": call.name, "input": object(&call.arguments)}),
                    );
                }
                if blocks.is_empty() {
                    blocks.push(json!({"type": "text", "text": "..."}));
                }
                written.push(json!({"role": "assistant", "content": blocks}));
            }
            Message::Tool { call_id, content, .. } => {
                let block = json!({"type": "tool_result", "tool_use_id": call_id, "content": content});
                match written.last_mut() {
                    Some(last) if last["role"] == "user" && last["content"].is_array() => {
                        last["content"].as_array_mut().expect("an array").push(block);
                    }
                    _ => written.push(json!({"role": "user", "content": [block]})),
                }
            }
        }
    }
    Value::Array(written)
}

pub(super) fn anthropic_reply(body: &Value) -> Reply {
    let blocks = body["content"].as_array().cloned().unwrap_or_default();
    Reply {
        text: blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect(),
        tool_calls: blocks
            .iter()
            .filter(|block| block["type"] == "tool_use")
            .filter_map(|block| {
                Some(ToolCall {
                    id: block["id"].as_str()?.to_owned(),
                    name: block["name"].as_str()?.to_owned(),
                    arguments: block["input"].clone(),
                    signature: None,
                })
            })
            .collect(),
        input_tokens: body["usage"]["input_tokens"].as_i64().unwrap_or_default(),
        output_tokens: body["usage"]["output_tokens"].as_i64().unwrap_or_default(),
    }
}

/// Gemini's contents: the assistant is the `model`, and the tools' results go back as the next
/// user content's `functionResponse` parts.
pub(super) fn gemini_contents(messages: &[Message]) -> Value {
    let mut written: Vec<Value> = Vec::new();
    for message in messages {
        match message {
            Message::User(text) => written.push(json!({"role": "user", "parts": [{"text": text}]})),
            Message::Assistant { text, tool_calls } => {
                let mut parts = Vec::new();
                if !text.is_empty() {
                    parts.push(json!({"text": text}));
                }
                for call in tool_calls {
                    let mut part = json!({"functionCall": {"name": call.name, "args": object(&call.arguments)}});
                    if let Some(signature) = &call.signature {
                        part["thoughtSignature"] = json!(signature);
                    }
                    parts.push(part);
                }
                if parts.is_empty() {
                    parts.push(json!({"text": "..."}));
                }
                written.push(json!({"role": "model", "parts": parts}));
            }
            Message::Tool { name, content, .. } => {
                let part = json!({"functionResponse": {"name": name, "response": {"content": content}}});
                match written.last_mut() {
                    Some(last) if last["role"] == "user" && last["parts"][0].get("functionResponse").is_some() => {
                        last["parts"].as_array_mut().expect("an array").push(part);
                    }
                    _ => written.push(json!({"role": "user", "parts": [part]})),
                }
            }
        }
    }
    Value::Array(written)
}

/// A Gemini function declaration, which takes no `parameters` without properties.
pub(super) fn gemini_declaration(tool: &ToolSpec) -> Value {
    let mut declaration = json!({"name": tool.name, "description": tool.description});
    if tool.parameters["properties"]
        .as_object()
        .is_some_and(|properties| !properties.is_empty())
    {
        declaration["parameters"] = tool.parameters.clone();
    }
    declaration
}

pub(super) fn gemini_reply(body: &Value) -> Reply {
    let parts = body["candidates"][0]["content"]["parts"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    Reply {
        text: parts
            .iter()
            .filter(|part| part["thought"] != true)
            .filter_map(|part| part["text"].as_str())
            .collect(),
        tool_calls: parts
            .iter()
            .filter_map(|part| {
                let call = part.get("functionCall")?;
                Some(ToolCall {
                    id: format!("call_{}", laravel::str::random(16)),
                    name: call["name"].as_str()?.to_owned(),
                    arguments: call["args"].clone(),
                    signature: part["thoughtSignature"].as_str().map(str::to_owned),
                })
            })
            .collect(),
        input_tokens: body["usageMetadata"]["promptTokenCount"].as_i64().unwrap_or_default(),
        output_tokens: body["usageMetadata"]["candidatesTokenCount"]
            .as_i64()
            .unwrap_or_default(),
    }
}

/// A call's arguments as an object, which Anthropic and Gemini require.
fn object(arguments: &Value) -> Value {
    match arguments {
        Value::Object(_) => arguments.clone(),
        _ => Value::Object(Map::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call() -> ToolCall {
        ToolCall {
            id: "toolu_1".into(),
            name: "search_docs".into(),
            arguments: json!({"query": "epg"}),
            signature: None,
        }
    }

    #[test]
    fn anthropic_tool_results_join_the_next_user_message() {
        let messages = [
            Message::User("How do I map EPGs?".into()),
            Message::Assistant {
                text: String::new(),
                tool_calls: vec![call()],
            },
            Message::Tool {
                call_id: "toolu_1".into(),
                name: "search_docs".into(),
                content: "Docs".into(),
            },
        ];
        let written = anthropic_messages(&messages);
        assert_eq!(written[1]["content"][0]["type"], "tool_use");
        assert_eq!(
            written[2],
            json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": "Docs"}]})
        );
    }

    #[test]
    fn chat_completions_send_arguments_as_text_and_read_them_back() {
        let messages = [Message::Assistant {
            text: String::new(),
            tool_calls: vec![call()],
        }];
        let written = chat_messages("System", &messages, true);
        assert_eq!(
            written[1]["tool_calls"][0]["function"]["arguments"],
            json!("{\"query\":\"epg\"}")
        );
        assert_eq!(written[1]["content"], Value::Null);

        let reply = completions_reply(&json!({
            "choices": [{"message": {"content": null, "tool_calls": [{"id": "c1", "function": {"name": "search_docs", "arguments": "{\"query\":\"epg\"}"}}]}}],
            "usage": {"prompt_tokens": 10, "completion_tokens": 4},
        }));
        assert_eq!(reply.tool_calls[0].arguments, json!({"query": "epg"}));
        assert_eq!((reply.input_tokens, reply.output_tokens), (10, 4));
    }

    #[test]
    fn gemini_keeps_the_thought_signature() {
        let reply = gemini_reply(&json!({"candidates": [{"content": {"parts": [
            {"functionCall": {"name": "search_docs", "args": {"query": "epg"}}, "thoughtSignature": "sig"},
        ]}}]}));
        let contents = gemini_contents(&[Message::Assistant {
            text: String::new(),
            tool_calls: reply.tool_calls,
        }]);
        assert_eq!(contents[0]["parts"][0]["thoughtSignature"], "sig");
    }
}
