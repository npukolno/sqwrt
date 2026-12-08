//! Tools held back: when the tools of MCP servers would take more of the
//! context than a request should give them, only their names are offered,
//! in [`TOOL_SEARCH`]'s description. The model loads the ones it needs by
//! name or by words, and from then on they go with every request like the
//! rest.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use serde_json::{Value, json};
use sqwrt_llm::ToolSpec;

use crate::{Risk, Tool, ToolContext, ToolOutput};

/// The tool that loads held-back tools.
pub const TOOL_SEARCH: &str = "tool_search";

/// Tools a search loads when it does not name them.
const FOUND: usize = 5;

/// How many characters of the context a tool's definition takes.
pub fn size(spec: &ToolSpec) -> usize {
    spec.name.len() + spec.description.len() + spec.input_schema.to_string().len()
}

/// The names of held-back tools in loaded state, shared by a registry's clones.
pub type Loaded = Arc<Mutex<HashSet<String>>>;

pub struct ToolSearch {
    pub(crate) held: Vec<Arc<dyn Tool>>,
    pub(crate) loaded: Loaded,
}

/// `mcp__github__search_issues` → (`github`, `search_issues`).
fn server(name: &str) -> (&str, &str) {
    name.strip_prefix("mcp__").and_then(|rest| rest.split_once("__")).unwrap_or(("other", name))
}

/// The spec of [`TOOL_SEARCH`], which names the tools still held back.
pub(crate) fn spec(held: &[&ToolSpec]) -> ToolSpec {
    let mut by_server: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for t in held {
        let (server, tool) = server(&t.name);
        by_server.entry(server).or_default().push(tool);
    }
    let list: String = by_server.iter().map(|(s, tools)| format!("\n- {s}: {}", tools.join(", "))).collect();
    ToolSpec {
        name: TOOL_SEARCH.into(),
        description: format!(
            "The tools of these MCP servers are held back to keep the context small; their definitions are \
             sent only once loaded. Load the ones you need with `select:` and their full names, comma-separated \
             (`select:mcp__server__tool`), or find them with a few words that may be in their names or \
             descriptions. A loaded tool can be called from your next step on. Held back:{list}"
        ),
        input_schema: json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "`select:` and full tool names, or words to search for" }
            },
            "required": ["query"]
        }),
    }
}

impl ToolSearch {
    /// The held tools `query` asks for: those it names, or the best matches
    /// for its words.
    fn pick(&self, query: &str) -> Vec<&Arc<dyn Tool>> {
        if let Some(names) = query.trim().strip_prefix("select:") {
            let names: Vec<&str> = names.split(',').map(str::trim).collect();
            return self.held.iter().filter(|t| names.contains(&t.name())).collect();
        }
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let mut scored: Vec<(usize, &Arc<dyn Tool>)> = self
            .held
            .iter()
            .map(|t| {
                let (name, about) = (t.name().to_lowercase(), t.description().to_lowercase());
                (words.iter().map(|w| 2 * usize::from(name.contains(w.as_str())) + usize::from(about.contains(w.as_str()))).sum(), t)
            })
            .filter(|(score, _)| *score > 0)
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name().cmp(b.1.name())));
        scored.into_iter().take(FOUND).map(|(_, t)| t).collect()
    }
}

impl Tool for ToolSearch {
    fn name(&self) -> &str {
        TOOL_SEARCH
    }

    fn description(&self) -> &str {
        "Load held-back tools."
    }

    fn input_schema(&self) -> Value {
        spec(&[]).input_schema
    }

    fn risk(&self) -> Risk {
        Risk::ReadOnly
    }

    fn run<'a>(&'a self, input: Value, _: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let query = input.get("query").and_then(Value::as_str).unwrap_or_default();
            let found = self.pick(query);
            if found.is_empty() {
                return ToolOutput::err(format!("no held-back tool matches `{query}`; the list is in this tool's description"));
            }
            let mut loaded = self.loaded.lock().unwrap();
            let mut out = String::from("Loaded; call them from your next step on:");
            for t in found {
                loaded.insert(t.name().to_owned());
                let about = t.description().lines().find(|l| !l.trim().is_empty()).unwrap_or_default();
                let about: String = about.chars().take(200).collect();
                out.push_str(&format!("\n- {}: {about}", t.name()));
            }
            ToolOutput::ok(out)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ToolRegistry, ToolSource};

    struct Named(&'static str, &'static str);

    impl Tool for Named {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            self.1
        }
        fn input_schema(&self) -> Value {
            json!({})
        }
        fn risk(&self) -> Risk {
            Risk::ReadOnly
        }
        fn run<'a>(&'a self, _: Value, _: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
            Box::pin(async { ToolOutput::ok("") })
        }
    }

    struct Source;

    impl ToolSource for Source {
        fn tools(&self) -> Vec<Arc<dyn Tool>> {
            vec![
                Arc::new(Named("mcp__unity__create_scene", "Create a new scene.")),
                Arc::new(Named("mcp__unity__delete_scene", "Delete a scene.")),
                Arc::new(Named("mcp__blender__render", "Render the scene to an image.")),
            ]
        }
    }

    #[tokio::test]
    async fn names_and_words_load_what_they_point_at() {
        let mut reg = ToolRegistry::new();
        reg.add_source(Arc::new(Source));
        assert_eq!(reg.offer(usize::MAX).len(), 3, "what fits goes out whole");
        let held = reg.offer(10);
        assert_eq!(held.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), [TOOL_SEARCH]);
        assert!(held[0].description.ends_with("Held back:\n- blender: render\n- unity: create_scene, delete_scene"), "{}", held[0].description);

        let search = reg.get(TOOL_SEARCH).unwrap();
        let ctx = ToolContext::new(".");
        let out = search.run(json!({ "query": "select:mcp__unity__delete_scene, mcp__nope" }), &ctx).await;
        assert_eq!(out.content, "Loaded; call them from your next step on:\n- mcp__unity__delete_scene: Delete a scene.");
        let out = search.run(json!({ "query": "render image" }), &ctx).await;
        assert!(out.content.contains("mcp__blender__render") && !out.content.contains("create"), "{}", out.content);
        assert!(search.run(json!({ "query": "physics" }), &ctx).await.is_error);

        let offered: Vec<String> = reg.offer(10).into_iter().map(|t| t.name).collect();
        assert_eq!(offered, ["mcp__unity__delete_scene", "mcp__blender__render", TOOL_SEARCH]);
        reg.load(["mcp__unity__create_scene"]);
        assert!(!reg.offer(10).iter().any(|t| t.name == TOOL_SEARCH), "nothing left to hold back");
    }

    /// A source that tells when its tools change.
    struct Counted(std::sync::atomic::AtomicU64);

    impl ToolSource for Counted {
        fn tools(&self) -> Vec<Arc<dyn Tool>> {
            Vec::new()
        }
        fn revision(&self) -> Option<u64> {
            Some(self.0.load(std::sync::atomic::Ordering::Relaxed))
        }
    }

    #[test]
    fn the_revision_grows_with_whatever_changes_the_offer() {
        let mut reg = ToolRegistry::new();
        let mut last = reg.revision().unwrap();
        let mut grew = |reg: &ToolRegistry, what: &str| {
            let now = reg.revision().unwrap();
            assert!(now > last, "{what}");
            last = now;
        };
        let source = Arc::new(Counted(Default::default()));
        reg.add_source(source.clone());
        grew(&reg, "a source added");
        source.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        grew(&reg, "the source's tools changed");
        reg.load(["mcp__unity__render"]);
        grew(&reg, "a tool loaded");
        reg.add_source(Arc::new(Source));
        assert_eq!(reg.revision(), None, "a source that cannot tell");
    }
}
