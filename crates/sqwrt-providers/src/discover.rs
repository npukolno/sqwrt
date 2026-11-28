//! Turn "a URL and a key" into a working provider: find the right base URL,
//! detect the protocol and fetch the model list.

use anyhow::{Result, bail};
use sqwrt_llm::LlmError;
use serde_json::Value;

use crate::{ModelInfo, Protocol, authorize};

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
            Some(ModelInfo { id, name, context })
        })
        .collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    Ok(models)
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
        assert_eq!(parse_models(anthropic).unwrap()[0].context, None);

        assert!(parse_models("<html>nope</html>").is_err());

        let plan = r#"{"models":[{"slug":"gpt-6.1","display_name":"GPT-6.1"},{"slug":"hidden","visibility":"hide"}]}"#;
        let found = parse_models(plan).unwrap();
        assert_eq!((found.len(), found[0].id.as_str(), found[0].name.as_deref()), (1, "gpt-6.1", Some("GPT-6.1")));
    }
}
