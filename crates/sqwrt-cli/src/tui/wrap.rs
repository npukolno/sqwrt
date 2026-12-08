//! Word wrapping for styled lines, so the transcript knows its exact height
//! and can scroll by visual line.

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Greedy word wrap. Continuation lines start with `indent` spaces.
pub fn wrap(line: Line<'static>, width: usize, indent: usize) -> Vec<Line<'static>> {
    let width = width.max(indent + 4);
    let line_style = line.style;

    // Split spans into alternating whitespace / word tokens.
    let mut tokens: Vec<(String, Style)> = Vec::new();
    for span in line.spans {
        let mut cur = String::new();
        let mut cur_ws = None;
        for ch in span.content.chars() {
            let ws = ch == ' ';
            if cur_ws.is_some_and(|w| w != ws) {
                tokens.push((std::mem::take(&mut cur), span.style));
            }
            cur_ws = Some(ws);
            cur.push(ch);
        }
        if !cur.is_empty() {
            tokens.push((cur, span.style));
        }
    }

    let mut out = Vec::new();
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut w = 0;
    let mut start = 0; // width taken by the indent on this line

    let mut break_line = |spans: &mut Vec<Span<'static>>, w: &mut usize, start: &mut usize| {
        trim_end(spans);
        out.push(Line::from(std::mem::take(spans)).style(line_style));
        spans.push(Span::raw(" ".repeat(indent)));
        *w = indent;
        *start = indent;
    };

    for (text, style) in tokens {
        let tw = text.width();
        if w + tw <= width {
            push(&mut spans, &text, style);
            w += tw;
        } else if text.starts_with(' ') {
            // Wrap at whitespace and drop it.
            break_line(&mut spans, &mut w, &mut start);
        } else if tw <= width - indent && w > start {
            break_line(&mut spans, &mut w, &mut start);
            push(&mut spans, &text, style);
            w += tw;
        } else {
            // A word longer than a line: split it wherever it overflows.
            for ch in text.chars() {
                let cw = ch.width().unwrap_or(0);
                if w + cw > width && w > start {
                    break_line(&mut spans, &mut w, &mut start);
                }
                push(&mut spans, ch.encode_utf8(&mut [0; 4]), style);
                w += cw;
            }
        }
    }
    out.push(Line::from(spans).style(line_style));
    out
}

/// The text of `line`, without its styles.
pub fn text_of(line: &Line) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

fn trim_end(spans: &mut Vec<Span<'static>>) {
    while let Some(last) = spans.last_mut() {
        let trimmed = last.content.trim_end_matches(' ').len();
        if trimmed > 0 {
            last.content.to_mut().truncate(trimmed);
            return;
        }
        spans.pop();
    }
}

fn push(spans: &mut Vec<Span<'static>>, text: &str, style: Style) {
    match spans.last_mut() {
        Some(last) if last.style == style => last.content.to_mut().push_str(text),
        _ => spans.push(Span::styled(text.to_owned(), style)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect()).collect()
    }

    #[test]
    fn wraps_on_words_with_hanging_indent() {
        let line = Line::from(vec![Span::raw("› "), Span::raw("the quick brown fox jumps")]);
        assert_eq!(plain(&wrap(line, 12, 2)), ["› the quick", "  brown fox", "  jumps"]);
    }

    #[test]
    fn splits_long_words_and_keeps_empty_lines() {
        assert_eq!(plain(&wrap(Line::raw("abcdefghij"), 4, 0)), ["abcd", "efgh", "ij"]);
        assert_eq!(plain(&wrap(Line::raw(""), 10, 0)), [""]);
    }
}
