//! Anthropic messages wire format.

use std::collections::HashMap;

use async_stream::try_stream;
use futures::StreamExt;
use futures::stream::BoxStream;
use sqwrt_llm::{
    ContentBlock, LlmError, Message, Reasoning, ReasoningFormat, Request, Source, StopReason, StreamEvent, Tokens,
};
use serde_json::{Value, json};

use crate::{PartialCall, Sse};

pub(crate) fn body(req: &Request) -> Value {
    let messages: Vec<Value> = merge_consecutive(&req.messages)
        .iter()
        .filter_map(|m| {
            let content: Vec<Value> = m.content.iter().filter_map(|b| block(b, &req.model)).collect();
            (!content.is_empty()).then(|| json!({ "role": m.role, "content": content }))
        })
        .collect();
    // Automatic caching puts the breakpoint on the last block and moves it
    // along as the conversation grows; the system prompt gets one of its own
    // so it stays cached when the conversation is compacted.
    let mut body = json!({
        "model": req.model,
        "max_tokens": req.max_tokens,
        "messages": messages,
        "stream": true,
        "cache_control": { "type": "ephemeral" },
    });
    if let Some(system) = &req.system {
        body["system"] = json!([{ "type": "text", "text": system, "cache_control": { "type": "ephemeral" } }]);
    }
    if let Some(effort) = req.effort {
        body["output_config"] = json!({ "effort": effort.name() });
    }
    let mut tools: Vec<Value> = req
        .tools
        .iter()
        .map(|t| json!({ "name": t.name, "description": t.description, "input_schema": t.input_schema }))
        .collect();
    // Runs on Anthropic's side; its results and citations come back in the answer.
    if req.web_search {
        tools.push(json!({ "type": "web_search_20250305", "name": "web_search", "max_uses": 5 }));
    }
    if !tools.is_empty() {
        body["tools"] = tools.into();
    }
    body
}

/// One content block on the wire. Thinking goes back exactly as it came,
/// and only to the model that wrote it; unsigned or foreign reasoning is
/// dropped, since the API would refuse it.
fn block(b: &ContentBlock, model: &str) -> Option<Value> {
    Some(match b {
        ContentBlock::Text { text } => json!({ "type": "text", "text": text }),
        ContentBlock::ToolUse { id, name, input } => json!({ "type": "tool_use", "id": id, "name": name, "input": input }),
        ContentBlock::ToolResult { tool_use_id, content, is_error } => {
            json!({ "type": "tool_result", "tool_use_id": tool_use_id, "content": content, "is_error": is_error })
        }
        ContentBlock::Reasoning(r) if r.replays_as(ReasoningFormat::AnthropicThinking, model) => {
            json!({ "type": "thinking", "thinking": r.text, "signature": r.data.as_deref()? })
        }
        ContentBlock::Reasoning(r) if r.replays_as(ReasoningFormat::AnthropicRedacted, model) => {
            json!({ "type": "redacted_thinking", "data": r.data.as_deref()? })
        }
        ContentBlock::Reasoning(_) => return None,
        ContentBlock::Image(i) => {
            json!({ "type": "image", "source": { "type": "base64", "media_type": i.media_type, "data": i.data } })
        }
    })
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

/// `model` is the one asked, recorded on the thinking it returns.
pub(crate) fn parse(resp: reqwest::Response, model: String) -> BoxStream<'static, Result<StreamEvent, LlmError>> {
    Box::pin(try_stream! {
        let mut events = crate::events(resp);
        let mut calls: HashMap<u64, PartialCall> = HashMap::new();
        let mut thinking: HashMap<u64, Reasoning> = HashMap::new();
        let mut stop = StopReason::EndTurn;
        let mut usage = Tokens::default();
        let mut stopped = false;

        while let Some(ev) = events.next().await {
            let Sse::Event(name, v) = ev? else { break };
            let index = v["index"].as_u64().unwrap_or(0);

            match v["type"].as_str().unwrap_or(&name) {
                "content_block_start" => {
                    let block = &v["content_block"];
                    let text = |k: &str| block[k].as_str().unwrap_or_default().to_owned();
                    match block["type"].as_str() {
                        Some("tool_use") => {
                            calls.insert(index, PartialCall { id: text("id"), name: text("name"), args: String::new() });
                        }
                        Some("thinking") => {
                            let signature = Some(text("signature")).filter(|s| !s.is_empty());
                            thinking.insert(index, Reasoning {
                                format: ReasoningFormat::AnthropicThinking,
                                model: model.clone(),
                                text: text("thinking"),
                                data: signature,
                                id: None,
                                issuer: None,
                            });
                        }
                        // What the search found; an error comes as an object instead.
                        Some("web_search_tool_result") => {
                            for r in block["content"].as_array().into_iter().flatten() {
                                if let Some(source) = source(r, "") {
                                    yield StreamEvent::Source(source);
                                }
                            }
                        }
                        Some("redacted_thinking") => {
                            thinking.insert(index, Reasoning {
                                format: ReasoningFormat::AnthropicRedacted,
                                model: model.clone(),
                                text: String::new(),
                                data: Some(text("data")),
                                id: None,
                                issuer: None,
                            });
                        }
                        _ => {}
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
                        Some("thinking_delta") => {
                            if let (Some(r), Some(t)) = (thinking.get_mut(&index), delta["thinking"].as_str()) {
                                r.text.push_str(t);
                                if !t.is_empty() {
                                    yield StreamEvent::ReasoningDelta(t.to_owned());
                                }
                            }
                        }
                        Some("citations_delta") => {
                            let c = &delta["citation"];
                            if let Some(source) = source(c, c["cited_text"].as_str().unwrap_or_default()) {
                                yield StreamEvent::Source(source);
                            }
                        }
                        Some("signature_delta") => {
                            if let (Some(r), Some(s)) = (thinking.get_mut(&index), delta["signature"].as_str()) {
                                r.data.get_or_insert_default().push_str(s);
                            }
                        }
                        _ => {}
                    }
                }
                "content_block_stop" => {
                    if let Some(call) = calls.remove(&index) {
                        yield call.finish(index);
                    }
                    if let Some(r) = thinking.remove(&index) {
                        yield StreamEvent::Reasoning(r);
                    }
                }
                // message_start has the input side, message_delta the output
                // (and, lately, the input again).
                "message_start" => read_usage(&v["message"]["usage"], &mut usage),
                "message_delta" => {
                    read_usage(&v["usage"], &mut usage);
                    if let Some(reason) = v["delta"]["stop_reason"].as_str() {
                        stop = match reason {
                            "end_turn" | "stop_sequence" => StopReason::EndTurn,
                            "tool_use" => StopReason::ToolUse,
                            "max_tokens" => StopReason::MaxTokens,
                            other => StopReason::Other(other.to_owned()),
                        };
                    }
                }
                "message_stop" => {
                    stopped = true;
                    break;
                }
                "error" => Err::<(), _>(LlmError::Api { status: crate::stream_status(&v["error"]), body: v["error"].to_string() })?,
                _ => {} // ping
            }
        }
        // A connection cut mid-answer must not pass for a finished one.
        if !stopped {
            Err::<(), _>(LlmError::Transport("the stream ended before the message did".into()))?;
        }
        if usage.input + usage.output > 0 {
            yield StreamEvent::Usage(usage);
        }
        yield StreamEvent::Done { stop };
    })
}

/// A search result or a citation of one, when it names a page.
fn source(v: &Value, snippet: &str) -> Option<Source> {
    let url = v["url"].as_str().filter(|u| !u.is_empty())?;
    Some(Source { url: url.to_owned(), title: v["title"].as_str().unwrap_or_default().to_owned(), snippet: snippet.to_owned() })
}

/// Anthropic counts the uncached, cache-read and cache-written parts of the
/// prompt apart; `input` is their sum.
fn read_usage(u: &Value, usage: &mut Tokens) {
    let n = |k: &str| u[k].as_u64();
    if let Some(n) = n("cache_read_input_tokens") {
        usage.cache_read = n;
    }
    if let Some(n) = n("cache_creation_input_tokens") {
        usage.cache_write = n;
    }
    if let Some(n) = n("input_tokens") {
        usage.input = n + usage.cache_read + usage.cache_write;
    }
    if let Some(n) = n("output_tokens") {
        usage.output = n;
    }
}

#[cfg(test)]
mod tests {
    use sqwrt_llm::{Role, ToolSpec};

    use super::*;
    use crate::{collect, sse};

    fn request(messages: Vec<Message>) -> Request {
        Request {
            model: "claude-x".into(),
            system: None,
            messages,
            tools: vec![],
            max_tokens: 10,
            effort: None,
            cache_key: None,
            web_search: false,
        }
    }

    fn thought(format: ReasoningFormat, model: &str, text: &str, data: &str) -> ContentBlock {
        ContentBlock::Reasoning(Reasoning {
            format,
            model: model.into(),
            text: text.into(),
            data: Some(data.into()),
            id: None,
            issuer: None,
        })
    }

    #[test]
    fn consecutive_user_messages_are_merged() {
        let req = request(vec![Message::user_text("a"), Message::user_text("b")]);
        let b = body(&req);
        assert_eq!(b["messages"].as_array().unwrap().len(), 1);
        assert_eq!(b["messages"][0]["content"][1]["text"], "b");
        assert!(b.get("output_config").is_none());

        let b = body(&Request { effort: Some(sqwrt_llm::Effort::XHigh), ..req });
        assert_eq!(b["output_config"], json!({ "effort": "xhigh" }));
    }

    #[test]
    fn tool_result_goes_out_in_anthropic_shape() {
        let m = Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult { tool_use_id: "t".into(), content: "x".into(), is_error: true }],
        };
        let b = body(&request(vec![m]));
        assert_eq!(
            b["messages"][0],
            json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t", "content": "x", "is_error": true}]})
        );
    }

    #[test]
    fn thinking_goes_back_first_and_only_to_its_model() {
        let assistant = Message {
            role: Role::Assistant,
            content: vec![
                thought(ReasoningFormat::AnthropicThinking, "claude-x", "hmm", "sig"),
                thought(ReasoningFormat::AnthropicRedacted, "claude-x", "", "opaque"),
                thought(ReasoningFormat::Responses, "claude-x", "summary", "enc"),
                ContentBlock::Text { text: "looking".into() },
                ContentBlock::ToolUse { id: "t1".into(), name: "bash".into(), input: json!({}) },
            ],
        };
        let req = request(vec![Message::user_text("go"), assistant]);
        let content = body(&req)["messages"][1]["content"].clone();
        assert_eq!(
            content,
            json!([
                { "type": "thinking", "thinking": "hmm", "signature": "sig" },
                { "type": "redacted_thinking", "data": "opaque" },
                { "type": "text", "text": "looking" },
                { "type": "tool_use", "id": "t1", "name": "bash", "input": {} },
            ])
        );

        // Another model would reject the signatures.
        let other = body(&Request { model: "claude-y".into(), ..req });
        let kinds: Vec<_> = other["messages"][1]["content"].as_array().unwrap().iter().map(|b| b["type"].clone()).collect();
        assert_eq!(kinds, ["text", "tool_use"]);
    }

    #[test]
    fn caches_the_system_prompt_and_the_conversation() {
        let req = Request {
            system: Some("be brief".into()),
            tools: vec![ToolSpec { name: "bash".into(), description: "run".into(), input_schema: json!({}) }],
            ..request(vec![Message::user_text("hi")])
        };
        let b = body(&req);
        assert_eq!(b["cache_control"], json!({ "type": "ephemeral" }), "automatic caching follows the last block");
        assert_eq!(
            b["system"],
            json!([{ "type": "text", "text": "be brief", "cache_control": { "type": "ephemeral" } }])
        );
        let breakpoints = b.to_string().matches("cache_control").count();
        assert!(breakpoints <= 4);
    }

    const THINKING: &str = concat!(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10,\"cache_read_input_tokens\":100,\"cache_creation_input_tokens\":20,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"let me \"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"see\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"EqQB\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"redacted_thinking\",\"data\":\"secret\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"text_delta\",\"text\":\"done\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":2}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":7}}\n\n",
    );

    #[tokio::test]
    async fn an_overload_inside_the_stream_keeps_its_status() {
        let body = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
        let events = collect(parse(sse(body).await, "claude-x".into())).await;
        assert!(matches!(&events[..], [Err(e)] if e.starts_with("api error 529")), "{events:?}");
    }

    #[tokio::test]
    async fn parses_thinking_redacted_thinking_and_cache_usage() {
        let body = format!("{THINKING}event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n");
        let events = collect(parse(sse(&body).await, "claude-x".into())).await;
        let reasoning = |format, text: &str, data: &str| {
            Ok(StreamEvent::Reasoning(Reasoning {
                format,
                model: "claude-x".into(),
                text: text.into(),
                data: Some(data.into()),
                id: None,
                issuer: None,
            }))
        };
        assert_eq!(
            events,
            vec![
                // As it comes for those who watch, then whole to be kept.
                Ok(StreamEvent::ReasoningDelta("let me ".into())),
                Ok(StreamEvent::ReasoningDelta("see".into())),
                reasoning(ReasoningFormat::AnthropicThinking, "let me see", "EqQB"),
                reasoning(ReasoningFormat::AnthropicRedacted, "", "secret"),
                Ok(StreamEvent::TextDelta("done".into())),
                Ok(StreamEvent::Usage(Tokens { input: 130, output: 7, cache_read: 100, cache_write: 20 })),
                Ok(StreamEvent::Done { stop: StopReason::EndTurn }),
            ]
        );
    }

    #[tokio::test]
    async fn a_stream_cut_before_message_stop_is_an_error() {
        let events = collect(parse(sse(THINKING).await, "claude-x".into())).await;
        let last = events.last().unwrap();
        assert!(matches!(last, Err(e) if e.starts_with("transport error")), "{last:?}");
        assert!(!events.iter().any(|e| matches!(e, Ok(StreamEvent::Done { .. }))));
    }

    #[test]
    fn images_go_as_base64_sources() {
        let req = Request {
            model: "m".into(),
            system: None,
            messages: vec![Message::user("look", vec![sqwrt_llm::Image { media_type: "image/png".into(), data: "AAAA".into() }])],
            tools: vec![],
            max_tokens: 10,
            effort: None,
            cache_key: None,
            web_search: false,
        };
        let b = body(&req);
        assert_eq!(b["messages"][0]["content"][1], json!({ "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "AAAA" } }));
    }

    #[tokio::test]
    async fn its_own_search_runs_on_its_side_and_the_pages_come_back() {
        let req = Request { web_search: true, ..request(vec![Message::user_text("htmd")]) };
        assert_eq!(body(&req)["tools"], json!([{ "type": "web_search_20250305", "name": "web_search", "max_uses": 5 }]));

        let stream = concat!(
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"server_tool_use\",\"id\":\"srv\",\"name\":\"web_search\",\"input\":{}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"query\\\":\\\"htmd\\\"}\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"web_search_tool_result\",\"tool_use_id\":\"srv\",\"content\":[{\"type\":\"web_search_result\",\"url\":\"https://docs.rs/htmd\",\"title\":\"htmd - Rust\",\"encrypted_content\":\"x\"}]}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"citations_delta\",\"citation\":{\"type\":\"web_search_result_location\",\"url\":\"https://docs.rs/htmd\",\"title\":\"htmd - Rust\",\"cited_text\":\"HTML to Markdown\"}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"text_delta\",\"text\":\"A converter.\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":2}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        );
        let events = collect(parse(sse(stream).await, "claude-x".into())).await;
        let page = |snippet: &str| {
            Ok(StreamEvent::Source(Source { url: "https://docs.rs/htmd".into(), title: "htmd - Rust".into(), snippet: snippet.into() }))
        };
        assert_eq!(
            events,
            vec![page(""), page("HTML to Markdown"), Ok(StreamEvent::TextDelta("A converter.".into())), Ok(StreamEvent::Done { stop: StopReason::EndTurn })],
            "the search it ran is not a call of ours"
        );
    }
}
