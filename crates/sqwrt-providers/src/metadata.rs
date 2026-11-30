//! What a provider's own model list leaves out, from the models.dev
//! catalogue: most lists are ids and little else, so context windows,
//! whether a model takes pictures, the efforts it knows and its price come
//! from there. What the provider's list did say is never overruled.

use std::collections::HashMap;

use serde_json::Value;
use sqwrt_llm::Effort;

use crate::{ModelInfo, Price};

/// Where the catalogue is published.
pub const CATALOGUE_URL: &str = "https://models.dev/api.json";

/// The catalogue's names for providers it lists without an API address,
/// and for the hosts signed-in accounts talk to.
const HOSTS: [(&str, &str); 11] = [
    ("api.openai.com", "openai"),
    ("chatgpt.com", "openai"),
    ("api.anthropic.com", "anthropic"),
    ("generativelanguage.googleapis.com", "google"),
    ("cloudcode-pa.googleapis.com", "google"),
    ("api.x.ai", "xai"),
    ("api.mistral.ai", "mistral"),
    ("api.groq.com", "groq"),
    ("api.cerebras.ai", "cerebras"),
    ("api.together.xyz", "togetherai"),
    ("api.perplexity.ai", "perplexity"),
];

fn host(url: &str) -> Option<String> {
    reqwest::Url::parse(url).ok()?.host_str().map(str::to_lowercase)
}

/// Everyone's local server is on localhost: the address says nothing, and
/// what it runs a model with is its own setting.
pub fn local(base_url: &str) -> bool {
    host(base_url).is_none_or(|h| matches!(h.as_str(), "localhost" | "127.0.0.1" | "::1" | "[::1]"))
}

/// The catalogue's entry for the provider at `base_url`: the one whose own
/// address is this one, else one on the same host, else one known by host.
fn provider<'a>(catalogue: &'a Value, base_url: &str) -> Option<&'a Value> {
    let ours = host(base_url)?;
    let listed = catalogue.as_object()?.values().filter(|p| p["api"].as_str().and_then(host).as_deref() == Some(ours.as_str()));
    let same = |p: &&Value| p["api"].as_str().is_some_and(|api| api.trim_end_matches('/') == base_url.trim_end_matches('/'));
    listed.clone().find(same).or_else(|| listed.clone().next()).or_else(|| {
        let (_, name) = HOSTS.iter().find(|(h, _)| ours == *h || ours.ends_with(&format!("-{h}")))?;
        catalogue.get(name)
    })
}

/// Fill in what `models` do not say about themselves. `priced` is false
/// for accounts that pay by plan, where a price per token would mislead.
/// A provider the catalogue does not know, or a model it does not list
/// there, still gets the window and vision that others serving the same
/// model say it has.
pub fn fill(models: &mut [ModelInfo], catalogue: &Value, base_url: &str, priced: bool) {
    if local(base_url) {
        return;
    }
    let known = provider(catalogue, base_url).map(|p| &p["models"]);
    let mut elsewhere = None;
    for m in models {
        let Some(k) = known.and_then(|known| known.get(&m.id)).filter(|k| k.is_object()) else {
            let guess = elsewhere.get_or_insert_with(|| Index::new(catalogue)).guess(&m.id);
            m.context = m.context.or(guess.context);
            m.vision = m.vision.or(guess.vision);
            continue;
        };
        if m.context.is_none() {
            m.context = k["limit"]["context"].as_u64().filter(|n| *n > 0);
        }
        if m.vision.is_none() {
            m.vision = k["modalities"]["input"].as_array().map(|kinds| kinds.iter().any(|kind| kind == "image"));
        }
        if m.efforts.is_none() {
            m.efforts = efforts(k);
        }
        if m.price.is_none() && priced {
            m.price = price(&k["cost"]);
        }
    }
}

/// Every model of the catalogue by its id alone, whoever serves it: what
/// to go by for a provider the catalogue does not list.
#[derive(Default)]
/// Each entry is what one provider says of the model.
pub struct Index(HashMap<String, Vec<Guess>>);

/// What the providers that serve a model mostly say of it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Guess {
    pub context: Option<u64>,
    pub vision: Option<bool>,
}

impl Index {
    pub fn new(catalogue: &Value) -> Self {
        let mut index: HashMap<String, Vec<_>> = HashMap::new();
        let providers = catalogue.as_object().into_iter().flat_map(|c| c.values());
        for (id, k) in providers.filter_map(|p| p["models"].as_object()).flatten() {
            let context = k["limit"]["context"].as_u64().filter(|n| *n > 0);
            let vision = k["modalities"]["input"].as_array().map(|kinds| kinds.iter().any(|kind| kind == "image"));
            index.entry(key(id)).or_default().push(Guess { context, vision });
        }
        Self(index)
    }

    /// What most of those who list `model` say: a relay that cuts the
    /// window short, or one that rounds it, is outvoted; a tie goes to
    /// the smaller window, which is safe to assume.
    pub fn guess(&self, model: &str) -> Guess {
        let Some(seen) = self.0.get(&key(model)) else { return Guess::default() };
        Guess { context: most(seen.iter().filter_map(|s| s.context)), vision: most(seen.iter().filter_map(|s| s.vision)) }
    }
}

/// `deepseek-ai/DeepSeek-V4-Flash-0731` and `deepseek-v4-flash-0731` are one model.
fn key(id: &str) -> String {
    id.rsplit('/').next().unwrap_or(id).to_lowercase()
}

/// The value seen most often, the least of those on a tie.
fn most<T: Ord + Copy>(values: impl Iterator<Item = T>) -> Option<T> {
    let mut counts: Vec<(T, usize)> = Vec::new();
    for v in values {
        match counts.iter_mut().find(|(seen, _)| *seen == v) {
            Some((_, n)) => *n += 1,
            None => counts.push((v, 1)),
        }
    }
    counts.into_iter().max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0))).map(|(v, _)| v)
}

/// The efforts the catalogue lists for a model, in ours; an empty list for
/// one it says does not reason, None when it does not say.
fn efforts(k: &Value) -> Option<Vec<Effort>> {
    if k["reasoning"] == false {
        return Some(Vec::new());
    }
    let options = k["reasoning_options"].as_array()?;
    let values = options.iter().find(|o| o["type"] == "effort")?["values"].as_array()?;
    let known: Vec<Effort> = values.iter().filter_map(|v| v.as_str()?.parse().ok()).collect();
    (!known.is_empty()).then_some(known)
}

/// The catalogue prices a million tokens; sqwrt keeps the price of one.
fn price(cost: &Value) -> Option<Price> {
    let per_token = |k: &str| cost[k].as_f64().map(|usd| usd / 1e6);
    Some(Price {
        prompt: per_token("input")?,
        completion: per_token("output")?,
        cache_read: per_token("cache_read"),
        cache_write: per_token("cache_write"),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn catalogue() -> Value {
        json!({
            "openai": { "id": "openai", "models": {
                "gpt-big": {
                    "reasoning": true,
                    "reasoning_options": [{ "type": "effort", "values": ["none", "low", "high", "xhigh"] }],
                    "modalities": { "input": ["text", "image"], "output": ["text"] },
                    "limit": { "context": 400000, "output": 128000 },
                    "cost": { "input": 0.75, "output": 4.5, "cache_read": 0.075 }
                },
                "gpt-plain": { "reasoning": false, "modalities": { "input": ["text"] }, "limit": { "context": 16000 } }
            } },
            "relay": { "id": "relay", "api": "https://relay.example/v1/", "models": { "m": { "limit": { "context": 1000 } } } },
            "relay-plan": { "id": "relay-plan", "api": "https://relay.example/plan/v1", "models": { "m": { "limit": { "context": 2000 } } } },
            "local": { "id": "local", "api": "http://127.0.0.1:1234/v1", "models": { "m": { "limit": { "context": 3000 } } } }
        })
    }

    fn models(ids: &[&str]) -> Vec<ModelInfo> {
        ids.iter().map(|id| ModelInfo { id: (*id).into(), ..Default::default() }).collect()
    }

    #[test]
    fn fills_what_the_list_left_out_and_nothing_else() {
        let mut list = models(&["gpt-big", "gpt-plain", "gpt-unknown"]);
        list[0].context = Some(123);
        fill(&mut list, &catalogue(), "https://api.openai.com/v1", true);
        assert_eq!(list[0].context, Some(123), "what the provider said stands");
        assert_eq!(list[0].vision, Some(true));
        assert_eq!(list[0].efforts, Some(vec![Effort::Low, Effort::High, Effort::XHigh]), "the levels sqwrt knows");
        let price = list[0].price.unwrap();
        assert!((price.prompt - 7.5e-7).abs() < 1e-12 && (price.completion - 4.5e-6).abs() < 1e-12);
        assert!(price.cache_read.is_some() && price.cache_write.is_none());
        assert_eq!((list[1].context, list[1].vision, list[1].efforts.clone()), (Some(16000), Some(false), Some(vec![])));
        assert!(list[1].price.is_none(), "no price listed, none made up");
        assert_eq!(list[2], models(&["gpt-unknown"])[0], "a model the catalogue does not know stays as it was");

        // A plan pays by the month: no price per token.
        let mut plan = models(&["gpt-big"]);
        fill(&mut plan, &catalogue(), "https://chatgpt.com/backend-api/codex", false);
        assert!(plan[0].context == Some(400000) && plan[0].price.is_none());
    }

    #[test]
    fn the_provider_is_found_by_its_address() {
        let context = |url: &str| {
            let mut list = models(&["m"]);
            fill(&mut list, &catalogue(), url, true);
            list[0].context
        };
        assert_eq!(context("https://relay.example/plan/v1"), Some(2000), "the entry with this very address");
        assert_eq!(context("https://relay.example/v1"), Some(1000));
        assert_eq!(context("https://relay.example/other"), Some(1000), "else one on the host");
        assert_eq!(context("http://127.0.0.1:1234/v1"), None, "a local server could be anything");
        assert_eq!(context("https://nobody.example/v1"), Some(1000), "else what those who list it say");
    }

    #[test]
    fn a_provider_it_does_not_list_goes_by_those_serving_the_same_model() {
        let catalogue = json!({
            "a": { "models": { "deepseek-v4-flash-0731": { "limit": { "context": 1000000 }, "modalities": { "input": ["text"] } } } },
            "b": { "models": { "deepseek-ai/DeepSeek-V4-Flash-0731": { "limit": { "context": 1000000 } } } },
            "c": { "models": { "deepseek-v4-flash-0731": { "limit": { "context": 131072 } } } },
            "d": { "models": { "tie": { "limit": { "context": 8000 } } } },
            "e": { "models": { "tie": { "limit": { "context": 4000 } } } }
        });
        let index = Index::new(&catalogue);
        assert_eq!(index.guess("DeepSeek-V4-Flash-0731"), Guess { context: Some(1000000), vision: Some(false) }, "the relay that cuts it short is outvoted");
        assert_eq!(index.guess("tie").context, Some(4000));
        assert_eq!(index.guess("nobody"), Guess::default());

        let mut list = models(&["DeepSeek-V4-Flash-0731", "tie"]);
        list[1].context = Some(9);
        fill(&mut list, &catalogue, "https://api.a6api.com/v1", true);
        assert_eq!((list[0].context, list[0].vision, list[0].price), (Some(1000000), Some(false), None), "no price: that is the provider's own");
        assert_eq!(list[1].context, Some(9), "what the provider said stands");
    }
}
