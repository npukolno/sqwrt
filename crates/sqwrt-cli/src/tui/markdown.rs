//! Just enough markdown for chat: fenced code, headings, lists, quotes,
//! `inline code` and **bold**. Tolerates half-streamed input.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::theme::{self, CODE, MUTED, TEXT};

pub fn render(text: &str) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let mut in_code = false;

    for raw in text.lines() {
        let trimmed = raw.trim_start();
        if trimmed.starts_with("```") {
            in_code = !in_code;
            let lang = trimmed.trim_start_matches('`').trim();
            if in_code && !lang.is_empty() {
                out.push(Line::from(Span::styled(lang.to_owned(), theme::fg(MUTED))));
            }
            continue;
        }
        if in_code {
            out.push(Line::from(vec![
                Span::styled("│ ", theme::fg(MUTED)),
                Span::styled(raw.to_owned(), theme::fg(TEXT)),
            ]));
            continue;
        }

        let indent = &raw[..raw.len() - trimmed.len()];
        if let Some(h) = trimmed.strip_prefix('#') {
            let h = h.trim_start_matches('#').trim();
            out.push(Line::from(inline(h, theme::bold(TEXT))));
        } else if let Some(item) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")) {
            let mut spans = vec![Span::raw(indent.to_owned()), Span::styled("• ", theme::fg(MUTED))];
            spans.extend(inline(item, theme::fg(TEXT)));
            out.push(Line::from(spans));
        } else if let Some(q) = trimmed.strip_prefix('>') {
            let mut spans = vec![Span::styled("│ ", theme::fg(MUTED))];
            spans.extend(inline(q.trim_start(), theme::fg(MUTED)));
            out.push(Line::from(spans));
        } else if trimmed.len() >= 3 && trimmed.chars().all(|c| c == '-' || c == '*' || c == '_') {
            out.push(Line::from(Span::styled("───", theme::fg(MUTED))));
        } else {
            out.push(Line::from(inline(raw, theme::fg(TEXT))));
        }
    }
    out
}

fn inline(text: &str, base: Style) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut buf = String::new();
    let (mut bold, mut code) = (false, false);
    let style = |bold: bool, code: bool| {
        let s = if code { base.fg(CODE) } else { base };
        if bold { s.add_modifier(Modifier::BOLD) } else { s }
    };

    let mut rest = text;
    while let Some(ch) = rest.chars().next() {
        if !code && rest.starts_with("**") {
            flush(&mut spans, &mut buf, style(bold, code));
            bold = !bold;
            rest = &rest[2..];
        } else if ch == '`' {
            flush(&mut spans, &mut buf, style(bold, code));
            code = !code;
            rest = &rest[1..];
        } else {
            buf.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    flush(&mut spans, &mut buf, style(bold, code));
    spans
}

fn flush(spans: &mut Vec<Span<'static>>, buf: &mut String, style: Style) {
    if !buf.is_empty() {
        spans.push(Span::styled(std::mem::take(buf), style));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect()).collect()
    }

    #[test]
    fn renders_blocks_and_inline() {
        let md = "# Title\nsome **bold** and `code`\n- item\n```rust\nfn x() {}\n```\nafter";
        assert_eq!(
            plain(&render(md)),
            ["Title", "some bold and code", "• item", "rust", "│ fn x() {}", "after"]
        );
    }

    #[test]
    fn unterminated_code_fence_still_renders_as_code() {
        assert_eq!(plain(&render("```\nlet a = 1;")), ["│ let a = 1;"]);
    }
}
