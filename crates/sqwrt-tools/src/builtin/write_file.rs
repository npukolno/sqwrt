use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Risk, Tool, ToolContext, ToolOutput};

pub struct WriteFile;

#[derive(Deserialize)]
struct Input {
    path: String,
    content: String,
}

impl Tool for WriteFile {
    fn name(&self) -> &str {
        "write_file"
    }

    fn description(&self) -> &str {
        "Create a file or replace its whole content. Missing parent directories are created. \
         Prefer `edit` for changing part of an existing file."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Absolute path or path relative to the working directory" },
                "content": { "type": "string", "description": "The full new content of the file" }
            },
            "required": ["path", "content"]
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
            if let Some(dir) = path.parent()
                && let Err(e) = tokio::fs::create_dir_all(dir).await
            {
                return ToolOutput::err(format!("{}: {e}", dir.display()));
            }
            let existed = tokio::fs::try_exists(&path).await.unwrap_or(false);
            match tokio::fs::write(&path, &input.content).await {
                Ok(()) => {
                    let verb = if existed { "overwrote" } else { "created" };
                    let found = ctx.diagnostics(&path, &input.content, &input.path).await;
                    ToolOutput::ok(format!("{verb} {} ({} lines){found}", input.path, input.content.lines().count()))
                }
                Err(e) => ToolOutput::err(format!("{}: {e}", path.display())),
            }
        })
    }
}
