//! Context compaction: when the conversation nears the model's context
//! window, the model writes a summary of it and the summary replaces the
//! history. Everything here is pure; the session drives it.

use sqwrt_llm::{ContentBlock, LlmError, Message, Role};

/// Assumed when the model list did not say.
pub const DEFAULT_WINDOW: u64 = 128_000;
/// Compact once this share of the window is used.
pub const THRESHOLD: f64 = 0.8;
/// The context size past which to compact: `THRESHOLD` of the window, or
/// less when the reply may take more than the rest of it, since the prompt
/// and the reply share the window. Never under half the window: a reply
/// limit that large is a ceiling, not what replies need.
pub fn limit(window: u64, max_tokens: u64) -> u64 {
    let share = (window as f64 * THRESHOLD) as u64;
    share.min(window.saturating_sub(max_tokens)).max(window / 2)
}

/// Tool output longer than this is clipped in the summary request; the
/// summary needs what was learned, not every line.
const CLIP: usize = 2_000;

pub const SYSTEM: &str = "You are summarizing a coding session so that it can continue in a fresh \
context. The summary replaces the whole conversation: anything you leave out is lost.";

pub const PROMPT: &str = "Write a summary of the conversation so far that lets you continue the work \
without it. Use these sections:\n\
1. Request: what the user asked for, in their words where it matters, and every constraint or \
preference they stated.\n\
2. Done: what has been done, the decisions made and why.\n\
3. Files: each file read or changed, with the important details (functions, signatures, snippets that \
matter later).\n\
4. Errors: problems met and how they were solved; approaches that failed.\n\
5. State: exactly where the work stopped, and what is in progress.\n\
6. Next: the remaining steps, in order.\n\
Be specific: names, paths, commands, numbers. Do not call tools.";

const INTRO: &str = "This session continues an earlier conversation that ran out of context. \
Its summary:";

/// About four characters a token; good enough to decide when to compact.
pub fn estimate(messages: &[Message]) -> u64 {
    let chars: usize = messages.iter().flat_map(|m| &m.content).map(block_len).sum();
    (chars / 4) as u64
}

fn block_len(b: &ContentBlock) -> usize {
    match b {
        ContentBlock::Text { text } => text.len(),
        ContentBlock::ToolUse { name, input, .. } => name.len() + input.to_string().len(),
        ContentBlock::ToolResult { content, .. } => content.len(),
        ContentBlock::Reasoning(r) => r.text.len(),
        // Providers count an image as a fixed number of tokens, roughly this.
        ContentBlock::Image(_) => 6_000,
    }
}

/// Whether an API error means the prompt did not fit.
pub fn is_overflow(e: &LlmError) -> bool {
    let LlmError::Api { status, body } = e else { return false };
    let body = body.to_lowercase();
    matches!(status, 400 | 413 | 422 | 200)
        && [
            "context length",
            "context_length",
            "context window",
            "maximum context",
            "prompt is too long",
            "too many tokens",
            "reduce the length",
            "input is too long",
            "exceeds the context",
        ]
        .iter()
        .any(|p| body.contains(p))
}

/// A plain prompt the user typed, not tool results.
fn is_prompt(m: &Message) -> bool {
    m.role == Role::User && m.content.iter().all(|b| matches!(b, ContentBlock::Text { .. } | ContentBlock::Image(_)))
}

/// What the summary request sends: long tool output clipped, reasoning left
/// out (the summary needs what was done, not how it was thought through),
/// and when that is still too much, the oldest turns dropped. Cuts land on
/// a typed prompt so no tool result is left without its call.
pub fn for_summary(history: &[Message], budget: u64) -> Vec<Message> {
    let clipped: Vec<Message> = history
        .iter()
        .map(|m| Message {
            role: m.role,
            content: m
                .content
                .iter()
                // A summary is text; pictures would only cost tokens there.
                .filter(|b| !matches!(b, ContentBlock::Reasoning(_) | ContentBlock::Image(_)))
                .map(|b| match b {
                    ContentBlock::ToolResult { tool_use_id, content, is_error } if content.len() > CLIP => {
                        let mut cut = CLIP;
                        while !content.is_char_boundary(cut) {
                            cut -= 1;
                        }
                        ContentBlock::ToolResult {
                            tool_use_id: tool_use_id.clone(),
                            content: format!("{}\n… [clipped {} bytes]", &content[..cut], content.len() - cut),
                            is_error: *is_error,
                        }
                    }
                    b => b.clone(),
                })
                .collect(),
        })
        .filter(|m| !m.content.is_empty())
        .collect();
    let starts: Vec<usize> = (0..clipped.len()).filter(|&i| is_prompt(&clipped[i])).collect();
    let fits = starts.iter().find(|&&i| estimate(&clipped[i..]) <= budget);
    // Nothing fits: keep the last turn and let the provider decide.
    let from = fits.or(starts.last()).copied().unwrap_or(0);
    clipped[from..].to_vec()
}

/// The history that replaces the conversation. Mid-turn it ends on a user
/// message, so the model picks the task up again; between turns it ends on
/// an assistant reply, so the next prompt alternates properly.
pub fn replacement(summary: &str, old: &[Message], mid_turn: bool) -> Vec<Message> {
    let mut note = format!("{INTRO}\n\n{}", summary.trim());
    if !mid_turn {
        return vec![
            Message::user_text(note),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text { text: "Understood. I will continue from this summary.".into() }],
            },
        ];
    }
    if let Some(Message { content, .. }) = old.iter().rev().find(|m| is_prompt(m)) {
        let text: Vec<&str> =
            content.iter().filter_map(|b| if let ContentBlock::Text { text } = b { Some(text.as_str()) } else { None }).collect();
        note.push_str(&format!("\n\nThe user's latest request, verbatim:\n<request>\n{}\n</request>", text.join("\n")));
    }
    note.push_str("\n\nContinue the task from where it stopped.");
    vec![Message::user_text(note)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(n: usize) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult { tool_use_id: "t".into(), content: "x".repeat(n), is_error: false }],
        }
    }

    fn call() -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse { id: "t".into(), name: "bash".into(), input: serde_json::json!({}) }],
        }
    }

    #[test]
    fn summary_request_clips_output_and_cuts_at_prompts() {
        let history = vec![Message::user_text("first"), call(), result(50_000), Message::user_text("second"), call(), result(10)];
        let all = for_summary(&history, u64::MAX);
        assert_eq!(all.len(), 6);
        assert!(estimate(&all) < 1_000, "the big output is clipped");
        let tail = for_summary(&history, 100);
        assert_eq!(tail[0], Message::user_text("second"), "dropped the oldest turn at a prompt");
    }

    #[test]
    fn summary_request_leaves_reasoning_out() {
        let thought = ContentBlock::Reasoning(sqwrt_llm::Reasoning {
            format: sqwrt_llm::ReasoningFormat::AnthropicThinking,
            model: "m".into(),
            text: "hmm".into(),
            data: Some("sig".into()),
            id: None,
            issuer: None,
        });
        let mut thinking = call();
        thinking.content.insert(0, thought.clone());
        let only = Message { role: Role::Assistant, content: vec![thought] };
        let history = vec![Message::user_text("go"), only, thinking, result(5)];
        let sent = for_summary(&history, u64::MAX);
        assert_eq!(sent, vec![Message::user_text("go"), call(), result(5)]);
    }

    #[test]
    fn replacement_keeps_the_latest_request_mid_turn() {
        let old = vec![Message::user_text("fix the parser"), call(), result(5)];
        let mid = replacement("did things", &old, true);
        assert_eq!(mid.len(), 1);
        let ContentBlock::Text { text } = &mid[0].content[0] else { panic!() };
        assert!(text.contains("did things") && text.contains("<request>\nfix the parser\n</request>"));
        let between = replacement("did things", &old, false);
        assert_eq!(between.iter().map(|m| m.role).collect::<Vec<_>>(), [Role::User, Role::Assistant]);
    }

    #[test]
    fn the_limit_leaves_room_for_the_reply() {
        assert_eq!(limit(200_000, 8_192), 160_000, "a small reply fits in the spare fifth");
        assert_eq!(limit(128_000, 65_536), 64_000, "a long one needs more than that");
        assert_eq!(limit(1_000, 1_024), 500, "but never more than half");
    }

    #[test]
    fn recognises_overflow_errors() {
        let e = |status, body: &str| LlmError::Api { status, body: body.into() };
        assert!(is_overflow(&e(400, r#"{"error":{"message":"prompt is too long: 210000 tokens > 200000 maximum"}}"#)));
        assert!(is_overflow(&e(400, "This model's maximum context length is 128000 tokens")));
        assert!(!is_overflow(&e(429, "rate limited")));
        assert!(!is_overflow(&LlmError::Transport("context length".into())));
    }
}
