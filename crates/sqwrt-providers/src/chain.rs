//! A chain of models tried in order: when one cannot take a request, the
//! next gets it. The same idea as a pool's accounts, one level up: a pool
//! moves past an account that is rate-limited or dead, a chain past a
//! whole provider that is.

use std::sync::Arc;

use async_stream::try_stream;
use futures::StreamExt;
use futures::stream::BoxStream;
use sqwrt_llm::{LlmError, Provider, Request, StreamEvent};

/// One link: who serves it, the model's id there, and its `provider/model`.
pub type Link = (Arc<dyn Provider>, String, String);

pub struct Chain {
    name: String,
    links: Vec<Link>,
}

impl Chain {
    pub fn new(name: impl Into<String>, links: Vec<Link>) -> Self {
        Self { name: name.into(), links }
    }
}

/// Whether the next model should get the request: the provider is out of
/// reach, out of quota or failing. A request it calls wrong is the
/// request's fault, and the next model would only be asked the same.
fn passes_on(e: &LlmError) -> bool {
    match e {
        LlmError::Transport(_) => true,
        LlmError::Api { status, .. } => matches!(status, 401 | 402 | 403 | 429) || *status >= 500,
        LlmError::Decode(_) => false,
    }
}

impl Provider for Chain {
    fn name(&self) -> &str {
        &self.name
    }

    /// Any link may end up answering, so every one must search.
    fn searches(&self, _model: &str) -> bool {
        !self.links.is_empty() && self.links.iter().all(|(provider, model, _)| provider.searches(model))
    }

    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, LlmError>> {
        let links = self.links.clone();
        Box::pin(try_stream! {
            let last = links.len().saturating_sub(1);
            for (i, (provider, model, model_ref)) in links.into_iter().enumerate() {
                let mut events = provider.stream(Request { model, ..request.clone() });
                // Which account answers and its limits come before the
                // answer (a pool tells them as soon as the request is
                // taken), so they are held until it is clear the answer
                // comes from here: a stream that fails before saying
                // anything still goes on to the next model.
                let mut held = Vec::new();
                let first = loop {
                    match events.next().await {
                        Some(Ok(e @ (StreamEvent::Account(_) | StreamEvent::Limits(_)))) => held.push(e),
                        first => break first,
                    }
                };
                // Only before anything was said: half an answer cannot be
                // taken back and started over elsewhere.
                let first = match first {
                    Some(Err(e)) if i < last && passes_on(&e) => {
                        log::debug!("chain: {model_ref} failed ({e}); the next model takes the request");
                        continue;
                    }
                    first => first,
                };
                // Says which model answered when it is not the first.
                let named = |event: StreamEvent| match event {
                    StreamEvent::Account(account) if i > 0 => StreamEvent::Account(format!("{account} · {model_ref}")),
                    event => event,
                };
                for event in held {
                    yield named(event);
                }
                if let Some(first) = first {
                    yield named(first?);
                }
                while let Some(event) = events.next().await {
                    yield named(event?);
                }
                break;
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use sqwrt_llm::StopReason;

    use super::*;

    /// Fails with `error` when it has one, else says its model's name.
    struct Fixed {
        error: Option<u16>,
        asked: Mutex<Vec<String>>,
    }

    impl Provider for Fixed {
        fn name(&self) -> &str {
            "fixed"
        }

        fn searches(&self, model: &str) -> bool {
            model.starts_with("search")
        }

        fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, LlmError>> {
            self.asked.lock().unwrap().push(request.model.clone());
            let events = match self.error {
                // As a pool does it: the account first, then what went wrong.
                Some(status) => vec![Ok(StreamEvent::Account("key".into())), Err(LlmError::Api { status, body: "no".into() })],
                None => vec![
                    Ok(StreamEvent::Account("key".into())),
                    Ok(StreamEvent::TextDelta(format!("from {}", request.model))),
                    Ok(StreamEvent::Done { stop: StopReason::EndTurn }),
                ],
            };
            futures::stream::iter(events).boxed()
        }
    }

    fn link(error: Option<u16>, model: &str) -> (Arc<Fixed>, Link) {
        let p = Arc::new(Fixed { error, asked: Mutex::default() });
        (p.clone(), (p, model.to_owned(), format!("p/{model}")))
    }

    fn request() -> Request {
        Request { model: "chain".into(), system: None, messages: vec![].into(), tools: vec![], max_tokens: 10, effort: None, cache_key: None, web_search: false }
    }

    async fn run(chain: &Chain) -> Vec<Result<StreamEvent, String>> {
        chain.stream(request()).map(|e| e.map_err(|e| e.to_string())).collect().await
    }

    #[tokio::test]
    async fn a_model_out_of_quota_hands_the_request_on() {
        let (limited, a) = link(Some(429), "first");
        let (works, b) = link(None, "second");
        let (spare, c) = link(None, "third");
        let events = run(&Chain::new("main", vec![a, b, c])).await;
        assert_eq!(
            events,
            [
                Ok(StreamEvent::Account("key · p/second".into())),
                Ok(StreamEvent::TextDelta("from second".into())),
                Ok(StreamEvent::Done { stop: StopReason::EndTurn }),
            ],
            "each is asked for its own model, and the answer says who gave it"
        );
        assert_eq!(*limited.asked.lock().unwrap(), ["first"]);
        assert_eq!(*works.asked.lock().unwrap(), ["second"]);
        assert!(spare.asked.lock().unwrap().is_empty(), "the rest are not bothered");
    }

    /// Says one thing and then never finishes.
    struct Slow;

    impl Provider for Slow {
        fn name(&self) -> &str {
            "slow"
        }

        fn stream(&self, _: Request) -> BoxStream<'static, Result<StreamEvent, LlmError>> {
            futures::stream::iter([Ok(StreamEvent::TextDelta("so far".into()))]).chain(futures::stream::pending()).boxed()
        }
    }

    #[tokio::test]
    async fn an_answer_is_passed_on_as_it_comes() {
        let chain = Chain::new("main", vec![(Arc::new(Slow), "m".into(), "p/m".into())]);
        let first = tokio::time::timeout(std::time::Duration::from_secs(2), chain.stream(request()).next()).await;
        assert_eq!(first.expect("held back until the answer ended").unwrap().unwrap(), StreamEvent::TextDelta("so far".into()));
    }

    #[tokio::test]
    async fn a_refused_request_and_the_last_models_failure_are_told() {
        let (_, bad) = link(Some(400), "first");
        let (spare, b) = link(None, "second");
        let events = run(&Chain::new("main", vec![bad, b])).await;
        assert_eq!(
            events,
            [Ok(StreamEvent::Account("key".into())), Err("api error 400: no".into())],
            "the request is at fault; the next would refuse it too"
        );
        assert!(spare.asked.lock().unwrap().is_empty());

        let (_, a) = link(Some(503), "first");
        let (_, b) = link(Some(429), "second");
        assert_eq!(run(&Chain::new("main", vec![a, b])).await, [Ok(StreamEvent::Account("key · p/second".into())), Err("api error 429: no".into())]);
    }

    #[test]
    fn a_chain_searches_only_when_whichever_link_answers_can() {
        let chain = |models: &[&str]| Chain::new("main", models.iter().map(|m| link(None, m).1).collect());
        assert!(chain(&["search-a", "search-b"]).searches("main"));
        assert!(!chain(&["search-a", "plain"]).searches("main"), "the second may end up answering");
        assert!(!chain(&[]).searches("main"));
    }
}
