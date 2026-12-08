//! Word wrapping for styled lines, so the transcript knows its exact height
//! and can scroll by visual line.

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Tab stops are this many columns apart.
const TAB: usize = 4;

/// Greedy word wrap. Continuation lines start with `indent` spaces.
pub fn wrap(line: Line<'static>, width: usize, indent: usize) -> Vec<Line<'static>> {
    let width = width.max(indent + 4);
    let line_style = line.style;

    // Split spans into alternating whitespace / word tokens. A tab, which
    // would draw as nothing, is the spaces to the next stop of the line.
    let mut tokens: Vec<(String, Style)> = Vec::new();
    let mut col = 0;
    for span in line.spans {
        let mut cur = String::new();
        let mut cur_ws = None;
        for ch in span.content.chars() {
            let ws = ch == ' ' || ch == '\t';
            if cur_ws.is_some_and(|w| w != ws) {
                tokens.push((std::mem::take(&mut cur), span.style));
            }
            cur_ws = Some(ws);
            if ch == '\t' {
                let spaces = TAB - col % TAB;
                cur.extend(std::iter::repeat_n(' ', spaces));
                col += spaces;
            } else {
                cur.push(ch);
                col += ch.width().unwrap_or(0);
            }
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
            // A word longer than a line: split it wherever it overflows,
            // between what shows as one character (an emoji of several,
            // a letter and its accent).
            for g in text.graphemes(true) {
                let gw = g.width();
                if w + gw > width && w > start {
                    break_line(&mut spans, &mut w, &mut start);
                }
                push(&mut spans, g, style);
                w += gw;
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

    #[test]
    fn a_long_word_splits_between_graphemes() {
        // A family is one emoji of three joined; a flag is two letters; é
        // here is an e and an accent.
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
        let flag = "\u{1F1FA}\u{1F1F8}";
        let word = format!("abc{family}{flag}e\u{301}e\u{301}e\u{301}xyz");
        let lines = plain(&wrap(Line::raw(word), 4, 0));
        assert_eq!(lines, ["abc", &format!("{family}{flag}"), "e\u{301}e\u{301}e\u{301}x", "yz"]);
        assert!(lines.iter().all(|l| l.width() <= 4));
    }

    #[test]
    fn tabs_go_to_the_next_stop() {
        assert_eq!(plain(&wrap(Line::raw("a\tbc\td"), 20, 0)), ["a   bc  d"]);
        assert_eq!(plain(&wrap(Line::from(vec![Span::raw("ab"), Span::raw("\tc")]), 20, 0)), ["ab  c"], "stops count from the line's start");
        // A tab is room to wrap at, like a space.
        assert_eq!(plain(&wrap(Line::raw("abcd\tefgh"), 6, 0)), ["abcd", "efgh"]);
    }
}
