//! Turn "a URL and a key" into a working provider: find the right base URL,
//! detect the protocol and fetch the model list.

use anyhow::{Result, bail};
use sqwrt_llm::{Effort, LlmError};
use serde_json::Value;

use crate::{ModelInfo, Price, Protocol, authorize};

#[derive(Debug, Clone)]
pub struct Discovered {
    pub protocol: Protocol,
    pub base_url: String,
    pub models: Vec<ModelInfo>,
}

/// Probe `url` with `key`. Tries the URL as given and with `/v1` appended,
/// under each protocol (or only `protocol` when the caller knows it).
pub async fn discover(
    client: &reqwest::Client,
    url: &str,
    key: &str,
    protocol: Option<Protocol>,
) -> Result<Discovered> {
    let base = url.trim().trim_end_matches('/');
    let base = if base.contains("://") { base.to_owned() } else { format!("https://{base}") };

    let mut bases = vec![base.clone()];
    if !base.ends_with("/v1") {
        bases.push(format!("{base}/v1"));
    }
    let protocols = match protocol {
        Some(p) => vec![p],
        None if base.contains("anthropic") => vec![Protocol::Anthropic, Protocol::OpenAi],
        None => vec![Protocol::OpenAi, Protocol::Anthropic],
    };

    let mut failures = Vec::new();
    for protocol in &protocols {
        for base in &bases {
            match list_models(client, *protocol, base, key, "").await {
                Ok(models) => {
                    return Ok(Discovered { protocol: *protocol, base_url: base.clone(), models });
                }
                Err(e) => failures.push(format!("  {protocol} @ {base}: {e}")),
            }
        }
    }
    bail!("could not reach a model API:\n{}", failures.join("\n"))
}

pub async fn list_models(
    client: &reqwest::Client,
    protocol: Protocol,
    base_url: &str,
    key: &str,
    project: &str,
) -> Result<Vec<ModelInfo>, LlmError> {
    if protocol == Protocol::Google {
        return crate::google::models(client, base_url, key, project).await;
    }
    let url = match protocol {
        Protocol::OpenAi | Protocol::Responses => format!("{base_url}/models"),
        Protocol::Anthropic => format!("{base_url}/models?limit=1000"),
        Protocol::Google => unreachable!("handled above"),
    };
    let resp = authorize(client.get(url), protocol, key)
        .send()
        .await
        .map_err(|e| LlmError::Transport(e.to_string()))?;

    let status = resp.status();
    let text = resp.text().await.map_err(|e| LlmError::Transport(e.to_string()))?;
    if !status.is_success() {
        return Err(LlmError::Api { status: status.as_u16(), body: snippet(&text) });
    }
    parse_models(&text)
}

/// Both protocols answer `{"data": [{"id": …}, …]}`; Anthropic adds
/// `display_name`, OpenRouter adds `name`. ollama's native API uses `models`,
/// and so does a ChatGPT plan, with `slug` and a `visibility` to honour.
fn parse_models(text: &str) -> Result<Vec<ModelInfo>, LlmError> {
    let v: Value = serde_json::from_str(text).map_err(|_| LlmError::Decode(format!("not JSON: {}", snippet(text))))?;
    let Some(items) = v["data"].as_array().or_else(|| v["models"].as_array()) else {
        return Err(LlmError::Decode(format!("no model list in response: {}", snippet(text))));
    };
    let mut models: Vec<ModelInfo> = items
        .iter()
        .filter(|m| m["visibility"].as_str().is_none_or(|v| v == "list"))
        .filter_map(|m| {
            let id = m["id"].as_str().or_else(|| m["slug"].as_str()).or_else(|| m["name"].as_str())?.to_owned();
            let name = m["display_name"]
                .as_str()
                .or_else(|| m["name"].as_str())
                .filter(|n| *n != id)
                .map(str::to_owned);
            // OpenRouter and many gateways say `context_length`, Anthropic
            // `max_input_tokens`, Groq `context_window`.
            let context = ["context_length", "max_input_tokens", "context_window", "max_context_length"]
                .iter()
                .find_map(|k| m[*k].as_u64())
                .filter(|n| *n > 0);
            let (efforts, default_effort) = efforts(m);
            // OpenRouter lists what a model reads; no list means no word on it.
            let vision = m["architecture"]["input_modalities"].as_array().map(|kinds| kinds.iter().any(|k| k == "image"));
            Some(ModelInfo { id, name, context, efforts, default_effort, price: price(&m["pricing"]), vision })
        })
        .collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    Ok(models)
}

/// The efforts a model list entry declares, and its default. Anthropic says
/// `capabilities.effort.{supported, low: {supported}, …}`; OpenRouter
/// `reasoning.supported_efforts` and `default_effort`, and leaves
/// `reasoning` out of `supported_parameters` for a model that cannot think.
/// None when the entry does not say (most servers).
fn efforts(m: &Value) -> (Option<Vec<Effort>>, Option<Effort>) {
    let parse = |v: &Value| v.as_str().and_then(|s| s.parse::<Effort>().ok());
    let anthropic = &m["capabilities"]["effort"];
    if let Some(supported) = anthropic["supported"].as_bool() {
        let levels = Effort::ALL.into_iter().filter(|e| anthropic[e.name()]["supported"].as_bool() == Some(true));
        return (Some(if supported { levels.collect() } else { Vec::new() }), None);
    }
    if let Some(listed) = m["reasoning"]["supported_efforts"].as_array() {
        let mut levels: Vec<Effort> = listed.iter().filter_map(parse).collect();
        levels.sort();
        levels.dedup();
        return (Some(levels), parse(&m["reasoning"]["default_effort"]));
    }
    if let Some(params) = m["supported_parameters"].as_array() {
        let thinks = params.iter().any(|p| matches!(p.as_str(), Some("reasoning" | "reasoning_effort")));
        if !thinks {
            return (Some(Vec::new()), None);
        }
    }
    (None, None)
}

/// OpenRouter's `pricing`: USD per token, as strings. A model priced per
/// request (`-1`, the router itself) has no price to count by.
fn price(p: &Value) -> Option<Price> {
    let usd = |k: &str| {
        let v = &p[k];
        v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()).filter(|n: &f64| *n >= 0.0)
    };
    Some(Price {
        prompt: usd("prompt")?,
        completion: usd("completion")?,
        cache_read: usd("input_cache_read"),
        cache_write: usd("input_cache_write"),
    })
}

fn snippet(s: &str) -> String {
    let s = s.trim();
    match s.char_indices().nth(200) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_openai_anthropic_and_openrouter_lists() {
        let openai = r#"{"object":"list","data":[{"id":"gpt-b"},{"id":"gpt-a"}]}"#;
        let ids: Vec<_> = parse_models(openai).unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(ids, ["gpt-a", "gpt-b"]);

        let anthropic = r#"{"data":[{"type":"model","id":"claude-x","display_name":"Claude X"}],"has_more":false}"#;
        assert_eq!(parse_models(anthropic).unwrap()[0].name.as_deref(), Some("Claude X"));

        let openrouter = r#"{"data":[{"id":"a/b","name":"A: B","context_length":1000}]}"#;
        assert_eq!(parse_models(openrouter).unwrap()[0].name.as_deref(), Some("A: B"));
        assert_eq!(parse_models(openrouter).unwrap()[0].context, Some(1000));
        assert_eq!(parse_models(openrouter).unwrap()[0].vision, None, "not said");
        let eyes = r#"{"data":[{"id":"a/sees","architecture":{"input_modalities":["text","image"]}},
            {"id":"a/blind","architecture":{"input_modalities":["text"]}}]}"#;
        let vision: Vec<_> = parse_models(eyes).unwrap().iter().map(|m| m.vision).collect();
        assert_eq!(vision, [Some(false), Some(true)], "sorted by id: blind, sees");
        assert_eq!(parse_models(anthropic).unwrap()[0].context, None);

        assert!(parse_models("<html>nope</html>").is_err());

        let plan = r#"{"models":[{"slug":"gpt-6.1","display_name":"GPT-6.1"},{"slug":"hidden","visibility":"hide"}]}"#;
        let found = parse_models(plan).unwrap();
        assert_eq!((found.len(), found[0].id.as_str(), found[0].name.as_deref()), (1, "gpt-6.1", Some("GPT-6.1")));
        assert_eq!(found[0].efforts, None, "a list that does not say leaves it open");
    }

    #[test]
    fn prices_come_from_openrouter_pricing() {
        let text = r#"{"data":[
            {"id":"a/claude","pricing":{"prompt":"0.000003","completion":"0.000015","request":"0",
                "input_cache_read":"0.0000003","input_cache_write":"0.00000375"}},
            {"id":"b/free","pricing":{"prompt":"0","completion":"0"}},
            {"id":"c/auto","pricing":{"prompt":"-1","completion":"-1"}},
            {"id":"d/plain"}]}"#;
        let prices: Vec<_> = parse_models(text).unwrap().into_iter().map(|m| m.price).collect();
        assert_eq!(
            prices,
            [
                Some(Price { prompt: 3e-6, completion: 1.5e-5, cache_read: Some(3e-7), cache_write: Some(3.75e-6) }),
                Some(Price { prompt: 0.0, completion: 0.0, cache_read: None, cache_write: None }),
                None,
                None,
            ]
        );
    }

    #[test]
    fn efforts_come_from_lists_that_declare_them() {
        use Effort::*;
        let of = |text: &str| {
            let m = &parse_models(text).unwrap()[0];
            (m.efforts.clone(), m.default_effort)
        };
        let anthropic = r#"{"data":[{"id":"claude-x","capabilities":{"effort":{"supported":true,
            "low":{"supported":true},"medium":{"supported":true},"high":{"supported":true},
            "xhigh":null,"max":{"supported":true}}}}]}"#;
        assert_eq!(of(anthropic), (Some(vec![Low, Medium, High, Max]), None));
        let old = r#"{"data":[{"id":"claude-old","capabilities":{"effort":{"supported":false,"low":{"supported":false}}}}]}"#;
        assert_eq!(of(old), (Some(vec![]), None));

        let router = r#"{"data":[{"id":"deepseek/v4","supported_parameters":["reasoning","tools"],
            "reasoning":{"supported_efforts":["none","high","low","max"],"default_effort":"high"}}]}"#;
        assert_eq!(of(router), (Some(vec![Low, High, Max]), Some(High)));
        let plain = r#"{"data":[{"id":"qwen/coder","supported_parameters":["tools","top_p"]}]}"#;
        assert_eq!(of(plain), (Some(vec![]), None));
        let vague = r#"{"data":[{"id":"cohere/n","supported_parameters":["reasoning"],"reasoning":{"mandatory":false}}]}"#;
        assert_eq!(of(vague), (None, None));
    }
}
