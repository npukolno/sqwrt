//! `script`: a Lua program the model writes that calls its other tools, for
//! work that takes many calls whose results it does not need to read one by
//! one. Every call goes through the session, so a script can do no more
//! than the model could call by call; only what the script prints and
//! returns enters the conversation.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use mlua::{HookTriggers, Lua, LuaOptions, LuaSerdeExt, MultiValue, StdLib, Value as LuaValue, VmState};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Risk, Tool, ToolContext, ToolOutput, truncate};

/// A script that is not done by then is stopped, calls and all.
const TIME_LIMIT: Duration = Duration::from_secs(600);
/// How many tool calls one script may make.
const MAX_CALLS: usize = 200;
const MAX_MEMORY: usize = 64 << 20;
const MAX_BYTES: usize = 30_000;
/// Pictures of the tools it called that a script may pass on.
const MAX_IMAGES: usize = 4;

/// `tools.NAME{…}` in terms of the one function the host provides.
const GLUE: &str = "tools = setmetatable({}, { __index = function(_, name) return function(input) return __call(name, input) end end })";

pub struct Script;

#[derive(Deserialize)]
struct Input {
    code: String,
}

impl Tool for Script {
    fn name(&self) -> &str {
        "script"
    }

    fn description(&self) -> &str {
        "Run a Lua 5.4 script that calls your other tools, for work that takes many calls whose results you do not \
         need to read one by one: going through files in a loop, filtering, counting, chaining one call's result \
         into the next. `tools.NAME{ … }` calls the tool NAME with the input a direct call takes, as a table, and \
         returns its text; when the call fails or is refused it returns `nil, message`. Each call is announced and \
         permitted like a call of your own. What the script prints and what it returns come back to you, so return \
         the answer, not the raw material. The string, table, math and utf8 libraries are there; io, os and \
         require are not. Example: `local n = 0 for path in tools.glob{ pattern = \"src/**/*.rs\" }:gmatch(\"[^\\n]+\") \
         do if tools.read_file{ path = path }:find(\"TODO\", 1, true) then n = n + 1 end end return n`."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": { "code": { "type": "string", "description": "The Lua script" } },
            "required": ["code"]
        })
    }

    /// Its own calls ask for permission themselves.
    fn risk(&self) -> Risk {
        Risk::ReadOnly
    }

    fn run<'a>(&'a self, input: Value, ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let input: Input = match serde_json::from_value(input) {
                Ok(i) => i,
                Err(e) => return ToolOutput::err(format!("invalid input: {e}")),
            };
            let Some(link) = ctx.session.clone() else {
                return ToolOutput::err("scripts need a running session");
            };
            let printed = Arc::new(Mutex::new(String::new()));
            let images = Arc::new(Mutex::new(Vec::new()));
            let result = run(&input.code, link, printed.clone(), images.clone()).await;
            let mut text = std::mem::take(&mut *printed.lock().unwrap());
            let mut out = match result {
                Ok(returned) => {
                    text.push_str(&returned);
                    ToolOutput::ok(truncate(text, MAX_BYTES))
                }
                Err(e) => {
                    if !text.is_empty() && !text.ends_with('\n') {
                        text.push('\n');
                    }
                    text.push_str(&e);
                    ToolOutput::err(truncate(text, MAX_BYTES))
                }
            };
            out.images = std::mem::take(&mut *images.lock().unwrap());
            out
        })
    }
}

/// Run the script; what it returned, as text.
async fn run(
    code: &str,
    link: crate::SessionLink,
    printed: Arc<Mutex<String>>,
    images: Arc<Mutex<Vec<crate::Image>>>,
) -> Result<String, String> {
    let said = |e: mlua::Error| e.to_string();
    let lua = machine(Instant::now() + TIME_LIMIT).map_err(said)?;
    let globals = lua.globals();
    let out = printed.clone();
    let print = lua.create_function(move |_, values: MultiValue| {
        let line = values.iter().map(show).collect::<Vec<_>>().join("\t");
        let mut out = out.lock().unwrap();
        out.push_str(&line);
        out.push('\n');
        Ok(())
    });
    globals.set("print", print.map_err(said)?).map_err(said)?;

    let calls = Arc::new(AtomicUsize::new(0));
    let call = lua.create_async_function(move |lua, (name, input): (String, LuaValue)| {
        let (link, calls, images) = (link.clone(), calls.clone(), images.clone());
        async move {
            if calls.fetch_add(1, Ordering::Relaxed) >= MAX_CALLS {
                return Err(mlua::Error::runtime(format!("a script may make {MAX_CALLS} tool calls; this one wanted more")));
            }
            // No input, or an empty table, is an input without fields.
            let input: Value = match &input {
                LuaValue::Nil => json!({}),
                LuaValue::Table(t) if t.is_empty() => json!({}),
                _ => lua.from_value(input)?,
            };
            let out = link.call(&name, input).await;
            let mut kept = images.lock().unwrap();
            let room = MAX_IMAGES.saturating_sub(kept.len());
            kept.extend(out.images.into_iter().take(room));
            // Lua's way of saying no: nothing, and why.
            Ok(if out.is_error { (LuaValue::Nil, Some(out.content)) } else { (LuaValue::String(lua.create_string(&out.content)?), None) })
        }
    });
    globals.set("__call", call.map_err(said)?).map_err(said)?;
    lua.load(GLUE).exec().map_err(said)?;

    let returned: MultiValue = lua.load(code).set_name("script").eval_async().await.map_err(|e| brief(&e))?;
    Ok(returned.iter().map(show).collect::<Vec<_>>().join("\t"))
}

/// A Lua that can compute and nothing else, and not past `deadline`.
fn machine(deadline: Instant) -> mlua::Result<Lua> {
    // No io, os or package: the script's only way out is the tools.
    let lua = Lua::new_with(StdLib::TABLE | StdLib::STRING | StdLib::MATH | StdLib::UTF8 | StdLib::COROUTINE, LuaOptions::default())?;
    lua.set_memory_limit(MAX_MEMORY)?;
    // A loop that never calls a tool never yields; only this stops it.
    lua.set_global_hook(HookTriggers::new().every_nth_instruction(100_000), move |_, _| {
        if Instant::now() > deadline {
            return Err(mlua::Error::runtime(format!("the script ran for more than {}s and was stopped", TIME_LIMIT.as_secs())));
        }
        Ok(VmState::Continue)
    })?;
    for gone in ["dofile", "loadfile", "load", "require", "collectgarbage"] {
        lua.globals().set(gone, LuaValue::Nil)?;
    }
    Ok(lua)
}

/// A value as the model reads it: strings as they are, tables as JSON.
fn show(value: &LuaValue) -> String {
    match value {
        LuaValue::String(s) => s.to_string_lossy(),
        LuaValue::Table(_) => serde_json::to_string(value).unwrap_or_else(|_| "table".into()),
        other => other.to_string().unwrap_or_else(|_| other.type_name().to_owned()),
    }
}

/// A Lua error without the traceback of sqwrt's own frames.
fn brief(e: &mlua::Error) -> String {
    let text = e.to_string();
    text.split("\nstack traceback:").next().unwrap_or(&text).trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_script_that_never_ends_is_stopped() {
        let lua = machine(Instant::now() + Duration::from_millis(200)).unwrap();
        let started = Instant::now();
        let stopped = lua.load("while true do end").exec().unwrap_err();
        assert!(brief(&stopped).contains("was stopped"), "{stopped}");
        assert!(started.elapsed() < Duration::from_secs(5));

        // Memory is bounded too.
        let lua = machine(Instant::now() + Duration::from_secs(30)).unwrap();
        let full = lua.load("local t = {} while true do t[#t + 1] = string.rep('x', 1000000) end").exec().unwrap_err();
        assert!(full.to_string().contains("not enough memory"), "{full}");
    }
}
