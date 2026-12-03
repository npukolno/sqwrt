use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use sqwrt_llm::Image;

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
"Read a text file. Returns lines prefixed with their 1-based line numbers. \
         A PNG, JPEG, GIF or WebP file is shown to you as a picture instead."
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
            // A file read is often a file about to be edited.
            if let Some(lsp) = &ctx.lsp {
                lsp.warm(&path);
            }
            let bytes = match tokio::fs::read(&path).await {
                Ok(b) => b,
                Err(e) => return ToolOutput::err(format!("{}: {e}", path.display())),
            };
            // A picture is shown, not printed.
            if let Some(kind) = Image::kind(&bytes) {
                return match Image::from_bytes(&bytes) {
                    Ok(image) => ToolOutput::ok(format!("[{kind}, {} kB: the picture follows]", bytes.len().div_ceil(1024))).with_image(image),
                    Err(e) => ToolOutput::err(format!("{}: {e}", path.display())),
                };
            }
            let Ok(text) = String::from_utf8(bytes) else {
                return ToolOutput::err(format!("{}: neither text nor a PNG, JPEG, GIF or WebP image", path.display()));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn text_is_numbered_and_a_picture_is_handed_over() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let out = ReadFile.run(json!({ "path": "a.txt", "offset": 2, "limit": 1 }), &ctx).await;
        assert_eq!(out, ToolOutput::ok("     2\ttwo\n"));

        // The file's name does not matter, its first bytes do.
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3];
        std::fs::write(dir.path().join("shot.dat"), png).unwrap();
        let out = ReadFile.run(json!({ "path": "shot.dat" }), &ctx).await;
        assert_eq!(out.content, "[image/png, 1 kB: the picture follows]");
        assert_eq!(out.images, [Image::from_bytes(&png).unwrap()]);

        std::fs::write(dir.path().join("blob"), [0xFF, 0xFE, 0x00, 0x80]).unwrap();
        let out = ReadFile.run(json!({ "path": "blob" }), &ctx).await;
        assert!(out.is_error && out.content.contains("neither text nor"), "{}", out.content);
    }
}
