//! OpenAI chat-completions wire format.

use std::collections::BTreeMap;

use async_stream::try_stream;
use futures::StreamExt;
use futures::stream::BoxStream;
use sqwrt_llm::{ContentBlock, LlmError, Reasoning, ReasoningFormat, Request, Role, StopReason, StreamEvent, Tokens};
use serde_json::{Value, json};

use crate::{PartialCall, Sse};

pub(crate) fn body(req: &Request) -> Value {
    let mut messages = Vec::new();
    if let Some(system) = &req.system {
        messages.push(json!({ "role": "system", "content": system }));
    }

    for m in req.messages.iter() {
        let mut text = String::new();
        let mut reasoning = String::new();
        let mut calls = Vec::new();
        let mut images = Vec::new();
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
                ContentBlock::Reasoning(r) if r.replays_as(ReasoningFormat::ChatCompletions, &req.model) => {
                    reasoning.push_str(&r.text)
                }
                ContentBlock::Reasoning(_) => {}
                ContentBlock::Image(i) => images.push(json!({ "type": "image_url", "image_url": { "url": i.data_url() } })),
            }
        }

        match m.role {
            // With pictures the content is a list of parts; plain text stays
            // a string, which every server that copies the format takes.
            Role::User if !images.is_empty() => {
                let mut parts = vec![];
                if !text.is_empty() {
                    parts.push(json!({ "type": "text", "text": text }));
                }
                parts.extend(images);
                messages.push(json!({ "role": "user", "content": parts }));
            }
            Role::User if !text.is_empty() => messages.push(json!({ "role": "user", "content": text })),
            Role::User => {}
            Role::Assistant => {
                let mut msg = json!({
                    "role": "assistant",
                    "content": if text.is_empty() { Value::Null } else { text.into() },
                });
                // DeepSeek refuses a tool conversation whose thinking is not
                // passed back.
                if !reasoning.is_empty() {
                    msg["reasoning_content"] = reasoning.into();
                }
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

/// `model` is the one asked, recorded on the reasoning it returns.
pub(crate) fn parse(resp: reqwest::Response, model: String) -> BoxStream<'static, Result<StreamEvent, LlmError>> {
    Box::pin(try_stream! {
        let mut events = crate::events(resp);
        let mut calls: BTreeMap<u64, PartialCall> = BTreeMap::new();
        let mut reasoning = String::new();
        let mut stop = StopReason::EndTurn;
        let mut finished = false;

        while let Some(ev) = events.next().await {
            let Sse::Event(_, chunk) = ev? else {
                finished = true;
                break;
            };
            if let Some(err) = chunk.get("error") {
                Err::<(), _>(LlmError::Api { status: crate::stream_status(err), body: err.to_string() })?;
            }
            if let Some(u) = chunk.get("usage").filter(|u| u.is_object()) {
                yield StreamEvent::Usage(usage(u));
            }
            let Some(choice) = chunk["choices"].get(0) else { continue };

            let delta = &choice["delta"];
            if let Some(t) = delta["content"].as_str().filter(|t| !t.is_empty()) {
                yield StreamEvent::TextDelta(t.to_owned());
            }
            // DeepSeek and most gateways say `reasoning_content`, OpenRouter
            // `reasoning`; a server that sends both means the same text.
            let said = |k: &str| delta[k].as_str().filter(|t| !t.is_empty());
            if let Some(t) = said("reasoning_content").or_else(|| said("reasoning")) {
                reasoning.push_str(t);
                yield StreamEvent::ReasoningDelta(t.to_owned());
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
                finished = true;
                stop = match reason {
                    // Servers that copy the format do not all say `stop`.
                    "stop" | "end_turn" | "eos" | "stop_sequence" => StopReason::EndTurn,
                    "tool_calls" | "function_call" => StopReason::ToolUse,
                    "length" => StopReason::MaxTokens,
                    other => StopReason::Other(other.to_owned()),
                };
            }
        }
        // A connection cut mid-answer must not pass for a finished one.
        if !finished {
            Err::<(), _>(LlmError::Transport("the stream ended before the answer did".into()))?;
        }

        if !reasoning.is_empty() {
            yield StreamEvent::Reasoning(Reasoning {
                format: ReasoningFormat::ChatCompletions,
                model,
                text: reasoning,
                data: None,
                id: None,
                issuer: None,
            });
        }
        for (index, call) in calls {
            yield call.finish(index);
        }
        yield StreamEvent::Done { stop };
    })
}

/// `prompt_tokens` counts the cached part too. OpenAI says how much of it
/// was cached in `prompt_tokens_details`, DeepSeek in `prompt_cache_hit_tokens`;
/// OpenRouter adds what was written to the cache.
fn usage(u: &Value) -> Tokens {
    let n = |v: &Value| v.as_u64().unwrap_or(0);
    let details = &u["prompt_tokens_details"];
    Tokens {
        input: n(&u["prompt_tokens"]),
        output: n(&u["completion_tokens"]),
        cache_read: details["cached_tokens"].as_u64().unwrap_or_else(|| n(&u["prompt_cache_hit_tokens"])),
        cache_write: n(&details["cache_write_tokens"]),
    }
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
            ].into(),
            tools: vec![ToolSpec { name: "bash".into(), description: "d".into(), input_schema: json!({}) }],
            max_tokens: 100,
            effort: Some(sqwrt_llm::Effort::Low),
            cache_key: None,
            web_search: false,
        };
        let b = body(&req);
        assert_eq!(b["reasoning_effort"], "low");
        let roles: Vec<_> = b["messages"].as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["system", "user", "assistant", "tool"]);
        assert_eq!(b["messages"][2]["tool_calls"][0]["function"]["arguments"], r#"{"command":"ls"}"#);
        assert_eq!(b["messages"][3]["tool_call_id"], "c1");
        assert_eq!(b["tools"][0]["function"]["name"], "bash");
    }

    #[test]
    fn reasoning_content_goes_back_to_its_model_only() {
        let thought = |model: &str| {
            ContentBlock::Reasoning(Reasoning {
                format: ReasoningFormat::ChatCompletions,
                model: model.into(),
                text: "think".into(),
                data: None,
                id: None,
                issuer: None,
            })
        };
        let req = Request {
            model: "deepseek".into(),
            system: None,
            messages: vec![
                Message::user_text("hi"),
                Message {
                    role: Role::Assistant,
                    content: vec![thought("deepseek"), ContentBlock::ToolUse { id: "c1".into(), name: "ls".into(), input: json!({}) }],
                },
                Message {
                    role: Role::Assistant,
                    content: vec![thought("other"), ContentBlock::Text { text: "ok".into() }],
                },
            ].into(),
            tools: vec![],
            max_tokens: 100,
            effort: None,
            cache_key: None,
            web_search: false,
        };
        let b = body(&req);
        assert_eq!(b["messages"][1]["reasoning_content"], "think");
        assert_eq!(b["messages"][1]["content"], Value::Null);
        assert!(b["messages"][2].get("reasoning_content").is_none(), "another model's thinking is dropped");
    }

    #[tokio::test]
    async fn parses_reasoning_and_cached_usage() {
        let body = concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"let me \"}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"see\"}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":50,\"completion_tokens\":5,\"prompt_tokens_details\":{\"cached_tokens\":40}}}\n\n",
            "data: [DONE]\n\n",
        );
        let events = crate::collect(parse(crate::sse(body).await, "deepseek".into())).await;
        assert_eq!(
            events,
            vec![
                // As it comes for those who watch, and whole at the end to be kept.
                Ok(StreamEvent::ReasoningDelta("let me ".into())),
                Ok(StreamEvent::ReasoningDelta("see".into())),
                Ok(StreamEvent::TextDelta("hi".into())),
                Ok(StreamEvent::Usage(Tokens { input: 50, output: 5, cache_read: 40, cache_write: 0 })),
                Ok(StreamEvent::Reasoning(Reasoning {
                    format: ReasoningFormat::ChatCompletions,
                    model: "deepseek".into(),
                    text: "let me see".into(),
                    data: None,
                    id: None,
                    issuer: None,
                })),
                Ok(StreamEvent::Done { stop: StopReason::EndTurn }),
            ]
        );
        assert_eq!(usage(&json!({ "prompt_tokens": 9, "prompt_cache_hit_tokens": 4 })).cache_read, 4, "DeepSeek's own field");
    }

    #[tokio::test]
    async fn a_stream_cut_before_it_finished_is_an_error() {
        let body = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hal\"}}]}\n\n";
        let events = crate::collect(parse(crate::sse(body).await, "m".into())).await;
        assert_eq!(events[0], Ok(StreamEvent::TextDelta("hal".into())));
        assert!(matches!(&events[1], Err(e) if e.starts_with("transport error")));
        assert_eq!(events.len(), 2);
    }

    #[tokio::test]
    async fn a_rate_limit_inside_the_stream_is_a_429() {
        let body = "data: {\"error\":{\"message\":\"Rate limit reached\",\"type\":\"rate_limit_exceeded\"}}\n\n";
        let events = crate::collect(parse(crate::sse(body).await, "m".into())).await;
        assert!(matches!(&events[..], [Err(e)] if e.starts_with("api error 429")), "{events:?}");
    }

    #[test]
    fn a_prompt_with_images_is_a_list_of_parts() {
        let req = Request {
            model: "m".into(),
            system: None,
            messages: vec![Message::user("look", vec![sqwrt_llm::Image { media_type: "image/png".into(), data: "AAAA".into() }]), Message::user_text("plain")].into(),
            tools: vec![],
            max_tokens: 10,
            effort: None,
            cache_key: None,
            web_search: false,
        };
        let b = body(&req);
        assert_eq!(b["messages"][0]["content"][0], json!({ "type": "text", "text": "look" }));
        assert_eq!(b["messages"][0]["content"][1]["image_url"]["url"], "data:image/png;base64,AAAA");
        assert_eq!(b["messages"][1]["content"], "plain");
    }
}
