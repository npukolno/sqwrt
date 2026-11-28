//! Anthropic messages wire format.

use std::collections::HashMap;

use async_stream::try_stream;
use eventsource_stream::Eventsource;
use futures::StreamExt;
use futures::stream::BoxStream;
use sqwrt_llm::{LlmError, Message, Request, StopReason, StreamEvent};
use serde_json::{Value, json};

use crate::finish_tool_call;

pub(crate) fn body(req: &Request) -> Value {
    let mut body = json!({
        "model": req.model,
        "max_tokens": req.max_tokens,
        "messages": merge_consecutive(&req.messages),
        "stream": true,
    });
    if let Some(system) = &req.system {
        body["system"] = system.as_str().into();
    }
    if let Some(effort) = req.effort {
        body["output_config"] = json!({ "effort": effort.name() });
    }
    if !req.tools.is_empty() {
        body["tools"] = req
            .tools
            .iter()
            .map(|t| json!({ "name": t.name, "description": t.description, "input_schema": t.input_schema }))
            .collect::<Vec<_>>()
            .into();
    }
    body
}

/// Roles must alternate; an interrupted turn can leave two user messages in a row.
fn merge_consecutive(messages: &[Message]) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::with_capacity(messages.len());
    for m in messages {
        match out.last_mut() {
            Some(prev) if prev.role == m.role => prev.content.extend(m.content.iter().cloned()),
            _ => out.push(m.clone()),
        }
    }
    out
}

struct PartialCall {
    id: String,
    name: String,
    args: String,
}

pub(crate) fn parse(resp: reqwest::Response) -> BoxStream<'static, Result<StreamEvent, LlmError>> {
    Box::pin(try_stream! {
        let mut events = resp.bytes_stream().eventsource();
        let mut calls: HashMap<u64, PartialCall> = HashMap::new();
        let mut stop = StopReason::EndTurn;
        // message_start has the input side, message_delta the output.
        let mut input = 0;
        let mut output = 0;

        while let Some(ev) = events.next().await {
            let ev = ev.map_err(|e| LlmError::Transport(e.to_string()))?;
            let v: Value = serde_json::from_str(&ev.data).map_err(|e| LlmError::Decode(e.to_string()))?;
            let index = v["index"].as_u64().unwrap_or(0);

            match v["type"].as_str().unwrap_or(&ev.event) {
                "content_block_start" => {
                    let block = &v["content_block"];
                    if block["type"] == "tool_use" {
                        calls.insert(index, PartialCall {
                            id: block["id"].as_str().unwrap_or_default().to_owned(),
                            name: block["name"].as_str().unwrap_or_default().to_owned(),
                            args: String::new(),
                        });
                    }
                }
                "content_block_delta" => {
                    let delta = &v["delta"];
                    match delta["type"].as_str() {
                        Some("text_delta") => {
                            if let Some(t) = delta["text"].as_str().filter(|t| !t.is_empty()) {
                                yield StreamEvent::TextDelta(t.to_owned());
                            }
                        }
                        Some("input_json_delta") => {
                            if let (Some(call), Some(part)) = (calls.get_mut(&index), delta["partial_json"].as_str()) {
                                call.args.push_str(part);
                            }
                        }
                        _ => {}
                    }
                }
                "content_block_stop" => {
                    if let Some(call) = calls.remove(&index) {
                        yield finish_tool_call(call.id, call.name, &call.args, index);
                    }
                }
                "message_start" => {
                    let u = &v["message"]["usage"];
                    input = ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"]
                        .iter()
                        .filter_map(|k| u[*k].as_u64())
                        .sum();
                    output = u["output_tokens"].as_u64().unwrap_or(0);
                }
                "message_delta" => {
                    if let Some(n) = v["usage"]["output_tokens"].as_u64() {
                        output = n;
                    }
                    if let Some(reason) = v["delta"]["stop_reason"].as_str() {
                        stop = match reason {
                            "end_turn" | "stop_sequence" => StopReason::EndTurn,
                            "tool_use" => StopReason::ToolUse,
                            "max_tokens" => StopReason::MaxTokens,
                            other => StopReason::Other(other.to_owned()),
                        };
                    }
                }
                "message_stop" => break,
                "error" => Err::<(), _>(LlmError::Api { status: 200, body: v["error"].to_string() })?,
                _ => {} // ping
            }
        }
        if input + output > 0 {
            yield StreamEvent::Usage { input, output };
        }
        yield StreamEvent::Done { stop };
    })
}

#[cfg(test)]
mod tests {
    use sqwrt_llm::{ContentBlock, Role};

    use super::*;

    #[test]
    fn consecutive_user_messages_are_merged() {
        let req = Request {
            model: "m".into(),
            system: None,
            messages: vec![Message::user_text("a"), Message::user_text("b")],
            tools: vec![],
            max_tokens: 10,
            effort: None,
        };
        let b = body(&req);
        assert_eq!(b["messages"].as_array().unwrap().len(), 1);
        assert_eq!(b["messages"][0]["content"][1]["text"], "b");
        assert!(b.get("output_config").is_none());

        let b = body(&Request { effort: Some(sqwrt_llm::Effort::XHigh), ..req });
        assert_eq!(b["output_config"], json!({ "effort": "xhigh" }));
    }

    #[test]
    fn tool_result_serializes_in_anthropic_shape() {
        let m = Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult { tool_use_id: "t".into(), content: "x".into(), is_error: true }],
        };
        let v = serde_json::to_value(&m).unwrap();
        assert_eq!(v, json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t", "content": "x", "is_error": true}]}));
    }
}
