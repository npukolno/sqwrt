use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Risk, Tool, ToolContext, ToolOutput};

pub struct Edit;

#[derive(Deserialize)]
struct Input {
    path: String,
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}

impl Tool for Edit {
    fn name(&self) -> &str {
        "edit"
    }

    fn description(&self) -> &str {
        "Replace exact text in a file. `old_string` must match the file exactly, whitespace included, \
         and be unique unless `replace_all` is set; include surrounding lines to make it unique. \
         Read the file first."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Absolute path or path relative to the working directory" },
                "old_string": { "type": "string", "description": "Exact text to replace" },
                "new_string": { "type": "string", "description": "Text to put in its place" },
                "replace_all": { "type": "boolean", "description": "Replace every occurrence instead of exactly one" }
            },
            "required": ["path", "old_string", "new_string"]
        })
    }

    fn risk(&self) -> Risk {
        Risk::Write
    }

    fn run<'a>(&'a self, input: Value, ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let input: Input = match serde_json::from_value(input) {
                Ok(i) => i,
                Err(e) => return ToolOutput::err(format!("invalid input: {e}")),
            };
            let path = ctx.cwd.join(&input.path);
            let text = match tokio::fs::read_to_string(&path).await {
                Ok(t) => t,
                Err(e) => return ToolOutput::err(format!("{}: {e}", path.display())),
            };
            match apply(&text, &input.old_string, &input.new_string, input.replace_all) {
                Ok((new, count)) => match tokio::fs::write(&path, &new).await {
                    Ok(()) => {
                        let s = if count == 1 { "" } else { "s" };
                        let found = ctx.diagnostics(&path, &new, &input.path).await;
                        ToolOutput::ok(format!("edited {}: {count} replacement{s}{found}", input.path))
                    }
                    Err(e) => ToolOutput::err(format!("{}: {e}", path.display())),
                },
                Err(e) => ToolOutput::err(format!("{}: {e}", input.path)),
            }
        })
    }
}

/// The edited text and how many places changed.
fn apply(text: &str, old: &str, new: &str, all: bool) -> Result<(String, usize), String> {
    if old.is_empty() {
        return Err("old_string is empty; use write_file to create a file".into());
    }
    if old == new {
        return Err("old_string and new_string are the same".into());
    }
    match text.matches(old).count() {
        0 => Err("old_string not found; read the file and copy the text exactly".into()),
        n if n > 1 && !all => {
            Err(format!("old_string appears {n} times; add surrounding lines to make it unique, or set replace_all"))
        }
        n => Ok((if all { text.replace(old, new) } else { text.replacen(old, new, 1) }, n)),
    }
}

#[cfg(test)]
mod tests {
    use super::apply;

    #[test]
    fn replaces_unique_text_and_refuses_ambiguity() {
        assert_eq!(apply("a b a", "b", "c", false).unwrap(), ("a c a".into(), 1));
        assert!(apply("a b a", "a", "c", false).unwrap_err().contains("2 times"));
        assert_eq!(apply("a b a", "a", "c", true).unwrap(), ("c b c".into(), 2));
        assert!(apply("abc", "x", "y", false).unwrap_err().contains("not found"));
        assert!(apply("abc", "", "y", false).is_err());
    }
}
