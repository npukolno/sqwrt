//! The OpenAI Responses API (`POST /responses`): OpenAI itself, ChatGPT
//! plans signed in with ChatGPT, and the gateways that copy it.
//!
//! A ChatGPT plan only accepts a subset: `store: false`, the system prompt as
//! `instructions`, no `max_output_tokens`, and function tools grouped in a
//! namespace. `plan` builds that shape.
//!
//! Nothing is stored server-side, so reasoning comes back encrypted and is
//! sent back as input items, the way the Codex CLI does.

use std::collections::BTreeMap;

use async_stream::try_stream;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use sqwrt_llm::{ContentBlock, LlmError, Reasoning, ReasoningFormat, Request, Role, Source, StopReason, StreamEvent, Tokens};

use crate::{PartialCall, Sse};

/// The namespace sqwrt's tools are grouped in for ChatGPT plans.
const NAMESPACE: &str = "sqwrt";

pub(crate) fn body(req: &Request, plan: bool) -> Value {
    let mut input = Vec::new();
    for m in req.messages.iter() {
        let mut images = Vec::new();
        let mut text = String::new();
        let flush = |text: &mut String, input: &mut Vec<Value>| {
            if text.is_empty() {
                return;
            }
            let t = std::mem::take(text);
            input.push(match m.role {
                Role::User => json!({ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": t }] }),
                Role::Assistant => {
                    json!({ "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": t }] })
                }
            });
        };
        for block in &m.content {
            match block {
                ContentBlock::Text { text: t } => {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(t);
                }
                ContentBlock::ToolUse { id, name, input: args } => {
                    flush(&mut text, &mut input);
                    let mut call = json!({ "type": "function_call", "call_id": id, "name": name, "arguments": args.to_string() });
                    if plan {
                        call["namespace"] = NAMESPACE.into();
                    }
                    input.push(call);
                }
                ContentBlock::ToolResult { tool_use_id, content, is_error } => {
                    flush(&mut text, &mut input);
                    let output = if *is_error { format!("[error] {content}") } else { content.clone() };
                    input.push(json!({ "type": "function_call_output", "call_id": tool_use_id, "output": output }));
                }
                // Without its encrypted content a reasoning item can only be
                // looked up by id, and nothing is stored to look it up in.
                ContentBlock::Reasoning(r) if r.replays_as(ReasoningFormat::Responses, &req.model) && r.data.is_some() => {
                    flush(&mut text, &mut input);
                    input.push(reasoning_item(r));
                }
                ContentBlock::Reasoning(_) => {}
                // Pictures join the user message they came with.
                ContentBlock::Image(i) => images.push(json!({ "type": "input_image", "image_url": i.data_url() })),
            }
        }
        flush(&mut text, &mut input);
        if !images.is_empty() {
            match input.last_mut() {
                Some(last) if last["role"] == "user" => last["content"].as_array_mut().expect("user content is a list").extend(images),
                _ => input.push(json!({ "type": "message", "role": "user", "content": images })),
            }
        }
    }

    let mut body = json!({
        "model": req.model,
        "input": input,
        "stream": true,
        "store": false,
        "include": ["reasoning.encrypted_content"],
    });
    if let Some(key) = &req.cache_key {
        body["prompt_cache_key"] = key.as_str().into();
    }
    if let Some(system) = &req.system {
        body["instructions"] = system.clone().into();
    }
    if !plan {
        body["max_output_tokens"] = req.max_tokens.into();
    }
    if let Some(effort) = req.effort {
        body["reasoning"] = json!({ "effort": effort.name() });
    }
    // As Codex asks its plan's endpoint: a summary of the thinking, to show.
    // The API's own endpoint gives one to verified organizations only.
    if plan {
        body["reasoning"]["summary"] = "auto".into();
    }
    if !req.tools.is_empty() {
        let functions: Vec<Value> = req
            .tools
            .iter()
            .map(|t| json!({ "type": "function", "name": t.name, "description": t.description, "parameters": t.input_schema }))
            .collect();
        body["tools"] = if plan {
            json!([{ "type": "namespace", "name": NAMESPACE, "description": "The tools of the sqwrt coding agent.", "tools": functions }])
        } else {
            functions.into()
        };
    }
    // Searched on the provider's side; what it read comes back as citations.
    if req.web_search {
        match body["tools"].as_array_mut() {
            Some(tools) => tools.push(json!({ "type": "web_search" })),
            None => body["tools"] = json!([{ "type": "web_search" }]),
        }
    }
    body
}

/// The pages a finished output item names: a message's citations, or the
/// sources of a search call when the server lists them.
fn sources(item: &Value) -> Vec<Source> {
    let cited = item["content"].as_array().into_iter().flatten().flat_map(|c| c["annotations"].as_array().into_iter().flatten());
    let found = item.pointer("/action/sources").and_then(Value::as_array).into_iter().flatten();
    cited
        .filter(|a| a["type"] == "url_citation")
        .chain(found)
        .filter_map(|a| {
            let url = a["url"].as_str().filter(|u| !u.is_empty())?;
            Some(Source { url: untagged(url), title: a["title"].as_str().unwrap_or_default().to_owned(), snippet: String::new() })
        })
        .collect()
}

/// `url` without the `utm_source=openai` OpenAI adds to what it cites.
fn untagged(url: &str) -> String {
    let Ok(mut parsed) = reqwest::Url::parse(url) else { return url.to_owned() };
    let all = parsed.query_pairs().count();
    let kept: Vec<(String, String)> =
        parsed.query_pairs().filter(|(k, v)| !(k == "utm_source" && v == "openai")).map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
    if kept.len() == all {
        return url.to_owned();
    }
    if kept.is_empty() {
        parsed.set_query(None);
    } else {
        parsed.query_pairs_mut().clear().extend_pairs(kept);
    }
    parsed.into()
}

/// A reasoning item as Codex sends it back: id, summary and encrypted content.
fn reasoning_item(r: &Reasoning) -> Value {
    let summary: Vec<Value> = if r.text.is_empty() {
        Vec::new()
    } else {
        vec![json!({ "type": "summary_text", "text": r.text })]
    };
    let mut item = json!({ "type": "reasoning", "summary": summary, "encrypted_content": r.data });
    if let Some(id) = &r.id {
        item["id"] = id.as_str().into();
    }
    item
}

/// A finished `reasoning` output item; its summaries joined as the text.
fn reasoning_from(item: &Value, model: &str) -> Reasoning {
    let summary: Vec<&str> = item["summary"].as_array().into_iter().flatten().filter_map(|s| s["text"].as_str()).collect();
    Reasoning {
        format: ReasoningFormat::Responses,
        model: model.to_owned(),
        text: summary.join("\n\n"),
        data: item["encrypted_content"].as_str().map(str::to_owned),
        id: item["id"].as_str().map(str::to_owned),
        issuer: None,
    }
}

/// The error a `response.failed` or `error` event carries, with the code
/// first so callers can recognise it.
fn failure(v: &Value) -> LlmError {
    let err = v.pointer("/response/error").or_else(|| v.get("error")).unwrap_or(v);
    let code = err["code"].as_str().unwrap_or("error");
    let message = err["message"].as_str().unwrap_or("");
    // A ChatGPT plan's usage limit can arrive after the stream started.
    let message = crate::chatgpt::explain(code).unwrap_or_else(|| message.to_owned());
    let status = crate::stream_status(err);
    LlmError::Api { status, body: json!({ "error": { "code": code, "message": message } }).to_string() }
}

/// `model` is the one asked, recorded on the reasoning it returns.
pub(crate) fn parse(resp: reqwest::Response, model: String) -> BoxStream<'static, Result<StreamEvent, LlmError>> {
    Box::pin(try_stream! {
        let mut events = crate::events(resp);
        // Function calls by output item id, in the order they appeared.
        let mut calls: BTreeMap<u64, PartialCall> = BTreeMap::new();
        let mut index_of: BTreeMap<String, u64> = BTreeMap::new();
        let mut stop = StopReason::EndTurn;
        let mut completed = false;

        while let Some(ev) = events.next().await {
            let Sse::Event(name, v) = ev? else { break };
            match v["type"].as_str().unwrap_or(&name) {
                "response.output_text.delta" => {
                    if let Some(t) = v["delta"].as_str().filter(|t| !t.is_empty()) {
                        yield StreamEvent::TextDelta(t.to_owned());
                    }
                }
                // The summary of the thinking as it is written; its parts
                // are paragraphs.
                "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                    if let Some(t) = v["delta"].as_str().filter(|t| !t.is_empty()) {
                        yield StreamEvent::ReasoningDelta(t.to_owned());
                    }
                }
                "response.reasoning_summary_part.added" if v["summary_index"].as_u64().is_some_and(|i| i > 0) => {
                    yield StreamEvent::ReasoningDelta("\n\n".to_owned());
                }
                "response.output_item.done" if v["item"]["type"] == "reasoning" => {
                    yield StreamEvent::Reasoning(reasoning_from(&v["item"], &model));
                }
                "response.output_item.done" if matches!(v["item"]["type"].as_str(), Some("message" | "web_search_call")) => {
                    for source in sources(&v["item"]) {
                        yield StreamEvent::Source(source);
                    }
                }
                "response.output_item.added" | "response.output_item.done" => {
                    let item = &v["item"];
                    if item["type"] != "function_call" {
                        continue;
                    }
                    let index = v["output_index"].as_u64().unwrap_or(calls.len() as u64);
                    if let Some(id) = item["id"].as_str() {
                        index_of.insert(id.to_owned(), index);
                    }
                    let call = calls.entry(index).or_default();
                    if let Some(c) = item["call_id"].as_str() {
                        call.id = c.to_owned();
                    }
                    if let Some(n) = item["name"].as_str() {
                        call.name = n.to_owned();
                    }
                    // The finished item carries the whole argument string.
                    if let Some(a) = item["arguments"].as_str().filter(|a| !a.is_empty()) {
                        call.args = a.to_owned();
                    }
                }
                "response.function_call_arguments.delta" => {
                    let index = v["item_id"].as_str().and_then(|id| index_of.get(id).copied()).or(v["output_index"].as_u64());
                    if let (Some(i), Some(d)) = (index, v["delta"].as_str()) {
                        calls.entry(i).or_default().args.push_str(d);
                    }
                }
                "response.completed" | "response.incomplete" => {
                    let r = &v["response"];
                    let u = &r["usage"];
                    if u.is_object() {
                        let n = |v: &Value| v.as_u64().unwrap_or(0);
                        yield StreamEvent::Usage(Tokens {
                            input: n(&u["input_tokens"]),
                            output: n(&u["output_tokens"]),
                            cache_read: n(&u["input_tokens_details"]["cached_tokens"]),
                            cache_write: 0,
                        });
                    }
                    if r["incomplete_details"]["reason"] == "max_output_tokens" {
                        stop = StopReason::MaxTokens;
                    } else if let Some(reason) = r["incomplete_details"]["reason"].as_str() {
                        stop = StopReason::Other(reason.to_owned());
                    }
                    completed = true;
                    break;
                }
                "response.failed" | "error" => Err::<(), _>(failure(&v))?,
                _ => {}
            }
        }
        if !completed {
            Err::<(), _>(LlmError::Transport("the stream ended before the response completed".into()))?;
        }
        if !calls.is_empty() && stop == StopReason::EndTurn {
            stop = StopReason::ToolUse;
        }
        for (index, call) in calls {
            yield call.finish(index);
        }
        yield StreamEvent::Done { stop };
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use sqwrt_llm::{Message, ToolSpec};

    use super::*;

    fn request() -> Request {
        Request {
            model: "gpt".into(),
            system: Some("be brief".into()),
            messages: vec![
                Message::user_text("hi"),
                Message {
                    role: Role::Assistant,
                    content: vec![
                        ContentBlock::Text { text: "looking".into() },
                        ContentBlock::ToolUse { id: "c1".into(), name: "bash".into(), input: json!({ "command": "ls" }) },
                    ],
                },
                Message {
                    role: Role::User,
                    content: vec![ContentBlock::ToolResult { tool_use_id: "c1".into(), content: "a.txt".into(), is_error: true }],
                },
            ].into(),
            tools: vec![ToolSpec { name: "bash".into(), description: "run".into(), input_schema: json!({ "type": "object" }) }],
            max_tokens: 100,
            effort: None,
            cache_key: Some("session-1".into()),
            web_search: false,
        }
    }

    #[test]
    fn api_and_plan_shapes() {
        let api = body(&request(), false);
        let kinds: Vec<_> = api["input"].as_array().unwrap().iter().map(|i| i["type"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["message", "message", "function_call", "function_call_output"]);
        assert_eq!(api["input"][2]["arguments"], r#"{"command":"ls"}"#);
        assert_eq!(api["input"][3]["output"], "[error] a.txt");
        assert_eq!((api["instructions"].as_str(), api["store"].as_bool()), (Some("be brief"), Some(false)));
        assert_eq!(api["max_output_tokens"], 100);
        assert_eq!(api["tools"][0]["name"], "bash");

        assert!(api.get("reasoning").is_none());

        let plan = body(&Request { effort: Some(sqwrt_llm::Effort::Max), ..request() }, true);
        assert_eq!(plan["reasoning"], json!({ "effort": "max", "summary": "auto" }));
        assert_eq!(body(&request(), true)["reasoning"], json!({ "summary": "auto" }), "asked for whatever the effort");
        assert!(plan.get("max_output_tokens").is_none());
        assert_eq!(plan["tools"][0]["type"], "namespace");
        assert_eq!(plan["tools"][0]["tools"][0]["name"], "bash");
        assert_eq!(plan["input"][2]["namespace"], NAMESPACE);
        assert!(plan["input"].as_array().unwrap().iter().all(|i| i["role"] != "system"));
    }

    #[test]
    fn failures_keep_their_code() {
        let v = json!({ "type": "response.failed", "response": { "error": { "code": "subscription_sharing_usage_limit_exceeded", "message": "limit" } } });
        let LlmError::Api { status, body } = failure(&v) else { panic!() };
        assert!(body.contains("subscription_sharing_usage_limit_exceeded"));
        // A plan's limit is what the next account or model is for.
        assert_eq!(status, 429);
        let v = json!({ "type": "error", "code": "server_error", "message": "oops" });
        assert!(matches!(failure(&v), LlmError::Api { status: 500, .. }));
    }

    #[test]
    fn reasoning_items_go_back_before_the_calls_with_include() {
        let thought = |model: &str, data: Option<&str>| {
            ContentBlock::Reasoning(Reasoning {
                format: ReasoningFormat::Responses,
                model: model.into(),
                text: "**Looking**".into(),
                data: data.map(str::to_owned),
                id: Some("rs_1".into()),
                issuer: None,
            })
        };
        let mut req = request();
        Arc::make_mut(&mut req.messages)[1].content.insert(0, thought("gpt", Some("enc")));
        for plan in [false, true] {
            let b = body(&req, plan);
            assert_eq!(b["include"], json!(["reasoning.encrypted_content"]));
            assert_eq!(b["prompt_cache_key"], "session-1");
            let kinds: Vec<_> = b["input"].as_array().unwrap().iter().map(|i| i["type"].as_str().unwrap()).collect();
            assert_eq!(kinds, ["message", "reasoning", "message", "function_call", "function_call_output"]);
            assert_eq!(
                b["input"][1],
                json!({ "type": "reasoning", "id": "rs_1", "summary": [{ "type": "summary_text", "text": "**Looking**" }], "encrypted_content": "enc" })
            );
        }

        // Another model's reasoning, or one with nothing to decrypt, stays out.
        Arc::make_mut(&mut req.messages)[1].content[0] = thought("other", Some("enc"));
        Arc::make_mut(&mut req.messages)[1].content.insert(0, thought("gpt", None));
        let b = body(&req, false);
        assert!(b["input"].as_array().unwrap().iter().all(|i| i["type"] != "reasoning"));
    }

    #[tokio::test]
    async fn parses_reasoning_items_and_cached_usage() {
        let sse = concat!(
            "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"reasoning\",\"id\":\"rs_1\",\"summary\":[]}}\n\n",
            "data: {\"type\":\"response.reasoning_summary_part.added\",\"summary_index\":0}\n\n",
            "data: {\"type\":\"response.reasoning_summary_text.delta\",\"summary_index\":0,\"delta\":\"a\"}\n\n",
            "data: {\"type\":\"response.reasoning_summary_part.added\",\"summary_index\":1}\n\n",
            "data: {\"type\":\"response.reasoning_summary_text.delta\",\"summary_index\":1,\"delta\":\"b\"}\n\n",
            "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"reasoning\",\"id\":\"rs_1\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"a\"},{\"type\":\"summary_text\",\"text\":\"b\"}],\"encrypted_content\":\"enc\"}}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":30,\"input_tokens_details\":{\"cached_tokens\":20},\"output_tokens\":4}}}\n\n",
        );
        let events = crate::collect(parse(crate::sse(sse).await, "gpt".into())).await;
        assert_eq!(
            events,
            vec![
                // The summary as it is written, its parts as paragraphs.
                Ok(StreamEvent::ReasoningDelta("a".into())),
                Ok(StreamEvent::ReasoningDelta("\n\n".into())),
                Ok(StreamEvent::ReasoningDelta("b".into())),
                Ok(StreamEvent::Reasoning(Reasoning {
                    format: ReasoningFormat::Responses,
                    model: "gpt".into(),
                    text: "a\n\nb".into(),
                    data: Some("enc".into()),
                    id: Some("rs_1".into()),
                    issuer: None,
                })),
                Ok(StreamEvent::TextDelta("hi".into())),
                Ok(StreamEvent::Usage(Tokens { input: 30, output: 4, cache_read: 20, cache_write: 0 })),
                Ok(StreamEvent::Done { stop: StopReason::EndTurn }),
            ]
        );
    }

    #[test]
    fn images_join_their_user_message() {
        let req = Request { messages: vec![Message::user("look", vec![sqwrt_llm::Image { media_type: "image/png".into(), data: "AAAA".into() }])].into(), ..request() };
        let b = body(&req, true);
        let content = &b["input"][0]["content"];
        assert_eq!((content[0]["type"].as_str(), content[1]["type"].as_str()), (Some("input_text"), Some("input_image")));
        assert_eq!(content[1]["image_url"], "data:image/png;base64,AAAA");
    }

    #[tokio::test]
    async fn its_own_search_goes_beside_the_functions_and_citations_come_back() {
        let tools = vec![ToolSpec { name: "bash".into(), description: "run".into(), input_schema: json!({}) }];
        let plan = body(&Request { web_search: true, tools, ..request() }, true);
        assert_eq!(plan["tools"][0]["type"], "namespace");
        assert_eq!(plan["tools"][1], json!({ "type": "web_search" }));
        assert_eq!(body(&Request { web_search: true, tools: vec![], ..request() }, false)["tools"], json!([{ "type": "web_search" }]));

        let stream = concat!(
            "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"web_search_call\",\"id\":\"ws\",\"status\":\"completed\",\"action\":{\"type\":\"search\",\"query\":\"htmd\"}}}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"A converter.\"}\n\n",
            "data: {\"type\":\"response.output_item.done\",\"output_index\":1,\"item\":{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"A converter.\",\"annotations\":[{\"type\":\"url_citation\",\"url\":\"https://docs.rs/htmd?utm_source=openai\",\"title\":\"htmd - Rust\",\"start_index\":0,\"end_index\":5}]}]}}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{}}\n\n",
        );
        let events = crate::collect(parse(crate::sse(stream).await, "gpt".into())).await;
        assert_eq!(untagged("https://a.dev/p?q=1&utm_source=openai"), "https://a.dev/p?q=1");
        assert_eq!(untagged("https://a.dev/p?utm_source=news"), "https://a.dev/p?utm_source=news");
        assert_eq!(
            events,
            vec![
                Ok(StreamEvent::TextDelta("A converter.".into())),
                Ok(StreamEvent::Source(Source { url: "https://docs.rs/htmd".into(), title: "htmd - Rust".into(), snippet: String::new() })),
                Ok(StreamEvent::Done { stop: StopReason::EndTurn }),
            ]
        );
    }
}
