//! OpenAI chat-completions wire format.

use std::collections::BTreeMap;

use async_stream::try_stream;
use eventsource_stream::Eventsource;
use futures::StreamExt;
use futures::stream::BoxStream;
use sqwrt_llm::{ContentBlock, LlmError, Request, Role, StopReason, StreamEvent};
use serde_json::{Value, json};

use crate::finish_tool_call;

pub(crate) fn body(req: &Request) -> Value {
    let mut messages = Vec::new();
    if let Some(system) = &req.system {
        messages.push(json!({ "role": "system", "content": system }));
    }

    for m in &req.messages {
        let mut text = String::new();
        let mut calls = Vec::new();
        for block in &m.content {
            match block {
                ContentBlock::Text { text: t } => {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(t);
                }
                ContentBlock::ToolUse { id, name, input } => calls.push(json!({
                    "id": id,
                    "type": "function",
                    "function": { "name": name, "arguments": input.to_string() },
                })),
                // Tool results are separate `tool` messages in this format.
                ContentBlock::ToolResult { tool_use_id, content, is_error } => messages.push(json!({
                    "role": "tool",
                    "tool_call_id": tool_use_id,
                    "content": if *is_error { format!("[error] {content}") } else { content.clone() },
                })),
            }
        }

        match m.role {
            Role::User if !text.is_empty() => messages.push(json!({ "role": "user", "content": text })),
            Role::User => {}
            Role::Assistant => {
                let mut msg = json!({
                    "role": "assistant",
                    "content": if text.is_empty() { Value::Null } else { text.into() },
                });
                if !calls.is_empty() {
                    msg["tool_calls"] = calls.into();
                }
                messages.push(msg);
            }
        }
    }

    // include_usage adds a last chunk with token counts; servers that always
    // send usage ignore it.
    let mut body = json!({
        "model": req.model,
        "messages": messages,
        "stream": true,
        "stream_options": { "include_usage": true },
    });
    if let Some(effort) = req.effort {
        body["reasoning_effort"] = effort.name().into();
    }
    if !req.tools.is_empty() {
        body["tools"] = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": { "name": t.name, "description": t.description, "parameters": t.input_schema },
                })
            })
            .collect::<Vec<_>>()
            .into();
    }
    body
}

#[derive(Default)]
struct PartialCall {
    id: String,
    name: String,
    args: String,
}

pub(crate) fn parse(resp: reqwest::Response) -> BoxStream<'static, Result<StreamEvent, LlmError>> {
    Box::pin(try_stream! {
        let mut events = resp.bytes_stream().eventsource();
        let mut calls: BTreeMap<u64, PartialCall> = BTreeMap::new();
        let mut stop = StopReason::EndTurn;

        while let Some(ev) = events.next().await {
            let ev = ev.map_err(|e| LlmError::Transport(e.to_string()))?;
            if ev.data == "[DONE]" {
                break;
            }
            let chunk: Value = serde_json::from_str(&ev.data).map_err(|e| LlmError::Decode(e.to_string()))?;
            if let Some(err) = chunk.get("error") {
                Err::<(), _>(LlmError::Api { status: 200, body: err.to_string() })?;
            }
            if let Some(u) = chunk.get("usage").filter(|u| u.is_object()) {
                let n = |k: &str| u[k].as_u64().unwrap_or(0);
                yield StreamEvent::Usage { input: n("prompt_tokens"), output: n("completion_tokens") };
            }
            let Some(choice) = chunk["choices"].get(0) else { continue };

            let delta = &choice["delta"];
            if let Some(t) = delta["content"].as_str().filter(|t| !t.is_empty()) {
                yield StreamEvent::TextDelta(t.to_owned());
            }
            for tc in delta["tool_calls"].as_array().into_iter().flatten() {
                let call = calls.entry(tc["index"].as_u64().unwrap_or(0)).or_default();
                if let Some(id) = tc["id"].as_str() {
                    call.id = id.to_owned();
                }
                if let Some(name) = tc["function"]["name"].as_str() {
                    call.name.push_str(name);
                }
                if let Some(args) = tc["function"]["arguments"].as_str() {
                    call.args.push_str(args);
                }
            }
            if let Some(reason) = choice["finish_reason"].as_str() {
                stop = match reason {
                    // Servers that copy the format do not all say `stop`.
                    "stop" | "end_turn" | "eos" | "stop_sequence" => StopReason::EndTurn,
                    "tool_calls" | "function_call" => StopReason::ToolUse,
                    "length" => StopReason::MaxTokens,
                    other => StopReason::Other(other.to_owned()),
                };
            }
        }

        for (index, call) in calls {
            yield finish_tool_call(call.id, call.name, &call.args, index);
        }
        yield StreamEvent::Done { stop };
    })
}

#[cfg(test)]
mod tests {
    use sqwrt_llm::{Message, ToolSpec};

    use super::*;

    #[test]
    fn tool_round_trip_maps_to_tool_messages() {
        let req = Request {
            model: "m".into(),
            system: Some("sys".into()),
            messages: vec![
                Message::user_text("hi"),
                Message {
                    role: Role::Assistant,
                    content: vec![
                        ContentBlock::Text { text: "looking".into() },
                        ContentBlock::ToolUse { id: "c1".into(), name: "bash".into(), input: json!({"command": "ls"}) },
                    ],
                },
                Message {
                    role: Role::User,
                    content: vec![ContentBlock::ToolResult {
                        tool_use_id: "c1".into(),
                        content: "a.txt".into(),
                        is_error: false,
                    }],
                },
            ],
            tools: vec![ToolSpec { name: "bash".into(), description: "d".into(), input_schema: json!({}) }],
            max_tokens: 100,
            effort: Some(sqwrt_llm::Effort::Low),
        };
        let b = body(&req);
        assert_eq!(b["reasoning_effort"], "low");
        let roles: Vec<_> = b["messages"].as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["system", "user", "assistant", "tool"]);
        assert_eq!(b["messages"][2]["tool_calls"][0]["function"]["arguments"], r#"{"command":"ls"}"#);
        assert_eq!(b["messages"][3]["tool_call_id"], "c1");
        assert_eq!(b["tools"][0]["function"]["name"], "bash");
    }
}
