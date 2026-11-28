use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Risk, Tool, ToolContext, ToolOutput, truncate};

const DEFAULT_LIMIT: usize = 2000;
const MAX_BYTES: usize = 100_000;

pub struct ReadFile;

#[derive(Deserialize)]
struct Input {
    path: String,
    /// 1-based line to start from.
    offset: Option<usize>,
    limit: Option<usize>,
}

impl Tool for ReadFile {
    fn name(&self) -> &str {
        "read_file"
    }

    fn description(&self) -> &str {
        "Read a text file. Returns lines prefixed with their 1-based line numbers."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Absolute path or path relative to the working directory" },
                "offset": { "type": "integer", "minimum": 1, "description": "1-based line to start from" },
                "limit": { "type": "integer", "minimum": 1, "description": "Number of lines to read" }
            },
            "required": ["path"]
        })
    }

    fn risk(&self) -> Risk {
        Risk::ReadOnly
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

            let start = input.offset.unwrap_or(1).max(1);
            let limit = input.limit.unwrap_or(DEFAULT_LIMIT);
            let out: String = text
                .lines()
                .enumerate()
                .skip(start - 1)
                .take(limit)
                .map(|(i, line)| format!("{:>6}\t{line}\n", i + 1))
                .collect();
            ToolOutput::ok(truncate(out, MAX_BYTES))
        })
    }
}
