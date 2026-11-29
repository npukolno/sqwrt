//! The model's task list for long work. Each call sends the whole list, so
//! the latest call is the list: frontends read it from the call's input and
//! nothing needs to be kept here.

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Risk, Tool, ToolContext, ToolOutput};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Todo {
    pub content: String,
    pub status: TodoStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

#[derive(Deserialize)]
struct Input {
    todos: Vec<Todo>,
}

/// The list a `todo_write` call sets, or None when the input is not one.
pub fn todos(input: &Value) -> Option<Vec<Todo>> {
    Input::deserialize(input).ok().map(|i| i.todos)
}

pub struct TodoWrite;

impl Tool for TodoWrite {
    fn name(&self) -> &str {
        "todo_write"
    }

    fn description(&self) -> &str {
        "Keep a task list for multi-step work, shown to the user. Send the whole list each time; it replaces \
         the previous one. Keep exactly one item in_progress, and mark each completed as soon as it is done."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "todos": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "content": { "type": "string", "description": "What to do, in a few words" },
                            "status": { "type": "string", "enum": ["pending", "in_progress", "completed"] }
                        },
                        "required": ["content", "status"]
                    }
                }
            },
            "required": ["todos"]
        })
    }

    fn risk(&self) -> Risk {
        Risk::ReadOnly
    }

    fn run<'a>(&'a self, input: Value, _ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(list) = todos(&input) else {
                return ToolOutput::err("invalid input: expected {\"todos\": [{\"content\", \"status\": pending|in_progress|completed}]}");
            };
            let count = |s| list.iter().filter(|t| t.status == s).count();
            let (done, doing, open) = (count(TodoStatus::Completed), count(TodoStatus::InProgress), count(TodoStatus::Pending));
            let mut text = format!("todo list updated: {done} completed, {doing} in progress, {open} pending");
            if doing > 1 {
                text.push_str(". Keep only one item in progress at a time");
            } else if doing == 0 && open > 0 {
                text.push_str(". Mark the item you work on next in_progress");
            }
            ToolOutput::ok(text)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn replaces_the_list_and_nudges_toward_one_in_progress() {
        let ctx = ToolContext::new(".");
        let input = json!({ "todos": [
            { "content": "read", "status": "completed" },
            { "content": "write", "status": "in_progress" },
            { "content": "test", "status": "pending" },
        ] });
        let out = TodoWrite.run(input.clone(), &ctx).await;
        assert_eq!(out, ToolOutput::ok("todo list updated: 1 completed, 1 in progress, 1 pending"));
        assert_eq!(todos(&input).unwrap()[1], Todo { content: "write".into(), status: TodoStatus::InProgress });

        let two = json!({ "todos": [{ "content": "a", "status": "in_progress" }, { "content": "b", "status": "in_progress" }] });
        assert!(TodoWrite.run(two, &ctx).await.content.ends_with("Keep only one item in progress at a time"));
        assert!(TodoWrite.run(json!({ "todos": [{ "content": "a", "status": "maybe" }] }), &ctx).await.is_error);
    }
}
