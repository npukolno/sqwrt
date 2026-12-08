//! The mouse: clicks, hover, the wheel, and selecting text in the transcript.

use unicode_width::UnicodeWidthStr;

use super::*;

impl App {
    pub(super) fn hit_at(&self, x: u16, y: u16) -> Option<Hit> {
        self.drawn.hits.iter().rev().find(|(r, _)| r.contains(Position { x, y })).map(|(_, h)| *h)
    }

    pub(super) fn on_mouse(&mut self, m: MouseEvent) {
        let in_popup = self.drawn.popup.is_some_and(|r| r.contains(Position { x: m.column, y: m.row }));
        let popup_open = self.overlay.is_some();
        // Under a popup only the popup itself is live.
        let hit = self.hit_at(m.column, m.row).filter(|_| in_popup || !popup_open);
        let scroll = match m.kind {
            MouseEventKind::ScrollUp => -1,
            MouseEventKind::ScrollDown => 1,
            _ => 0,
        };
        if scroll != 0 {
            // What was selected scrolls away from under the highlight.
            self.pointer.selection = None;
            match &mut self.overlay {
                Some(Overlay::Models(p)) => {
                    let n = p.filtered().len();
                    p.selected = p.selected.saturating_add_signed(scroll).min(n.saturating_sub(1));
                }
                Some(Overlay::Effort(p)) => p.step(scroll),
                Some(Overlay::Providers(d)) => d.select(d.selected.saturating_add_signed(scroll)),
                Some(Overlay::Screen(_)) => self.screen_wheel(scroll),
                Some(Overlay::Picture(_)) => {}
                Some(Overlay::Pager(p)) => p.scroll(scroll * 3),
                Some(Overlay::Palette(p)) => {
                    let n = p.matches().len();
                    p.selected = p.selected.saturating_add_signed(scroll).min(n.saturating_sub(1));
                }
                None if matches!(hit, Some(Hit::Command(_))) => {
                    let n = self.suggestions().len();
                    self.command_choice = self.command_choice.min(n.saturating_sub(1)).saturating_add_signed(scroll).min(n.saturating_sub(1));
                }
                None => self.scroll = self.scroll.saturating_add_signed(-scroll * 3),
            }
            return;
        }
        match m.kind {
            // Hovering a row selects it, like a menu.
            MouseEventKind::Moved => {
                if let Some(Hit::Command(i)) = hit {
                    self.command_choice = i;
                }
                if let Some(Hit::Approve(d)) = hit {
                    self.approval_choice = self.approval_choices().iter().position(|c| *c == d).unwrap_or(0);
                }
                if let Some(Hit::Row(i)) = hit {
                    match &mut self.overlay {
                        Some(Overlay::Models(p)) => p.selected = i,
                        Some(Overlay::Palette(p)) => p.selected = i,
                        Some(Overlay::Effort(p)) => p.choice = i.min(p.stops() - 1),
                        Some(Overlay::Providers(d)) if d.selected != i => d.select(i),
                        Some(Overlay::Screen(_)) => self.screen_hover(i),
                        _ => {}
                    }
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.pointer.selection = None;
                if popup_open && !in_popup {
                    self.overlay = None;
                    return;
                }
                let at = Position { x: m.column, y: m.row };
                if !popup_open && self.drawn.transcript.0.contains(at) {
                    // Pressing in the transcript may start a selection; the
                    // click it would be happens on release if nothing moved.
                    self.pointer.selection = Some(Selection { anchor: (m.column, m.row), head: (m.column, m.row), dragged: false });
                    self.pointer.pending_click = hit;
                    return;
                }
                if let Some(hit) = hit {
                    self.click(hit);
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let area = self.drawn.transcript.0;
                if let Some(s) = &mut self.pointer.selection {
                    let x = m.column.clamp(area.x, area.right().saturating_sub(1));
                    let y = m.row.clamp(area.y, area.bottom().saturating_sub(1));
                    s.head = (x, y);
                    s.dragged |= s.head != s.anchor;
                }
            }
            MouseEventKind::Up(MouseButton::Left) => match self.pointer.selection {
                Some(s) if s.dragged => {
                    self.pointer.pending_click = None;
                    let text = s.text(self.drawn.transcript.0, &self.transcript_rows());
                    if !text.trim().is_empty() {
                        if !cfg!(test) {
                            copy(&text);
                        }
                        self.toast(t!("copied selection to clipboard"), Level::Info);
                        self.pointer.copied = Some(text);
                    }
                }
                Some(_) => {
                    self.pointer.selection = None;
                    if let Some(hit) = self.pointer.pending_click.take() {
                        self.click(hit);
                    }
                }
                None => {}
            },
            _ => {}
        }
    }

    /// The text of the transcript's rows as the last frame showed them.
    fn transcript_rows(&self) -> Vec<String> {
        let line = |&(i, j): &(usize, usize)| self.cache.get(i).and_then(|c| c.lines.get(j));
        self.drawn.transcript.1.iter().map(|at| line(at).map(crate::tui::wrap::text_of).unwrap_or_default()).collect()
    }

    pub(super) fn click(&mut self, hit: Hit) {
        match hit {
            Hit::Row(i) => match &mut self.overlay {
                Some(Overlay::Screen(_)) => self.screen_click(i),
                Some(Overlay::Models(p)) => {
                    p.selected = i;
                    self.pick_model();
                }
                Some(Overlay::Palette(p)) => {
                    p.selected = i;
                    self.pick_from_palette();
                }
                Some(Overlay::Effort(p)) => {
                    p.choice = i.min(p.stops() - 1);
                    self.pick_effort();
                }
                Some(Overlay::Providers(d)) => {
                    if d.busy.is_some() {
                        return;
                    }
                    // Keep a pending confirmation when the same row is clicked again.
                    if d.selected != i {
                        d.select(i);
                    }
                    self.activate_row();
                }
                _ => {}
            },
            Hit::Attachment(i) => {
                if let Some((_, image)) = self.attachments.get(i) {
                    self.overlay = Some(Overlay::Picture(image.clone()));
                }
            }
            Hit::Picture(entry, i) => {
                if let Some(Entry { kind: EntryKind::Tool { images, .. }, .. }) = self.entries.get(entry)
                    && let Some(image) = images.get(i)
                {
                    self.overlay = Some(Overlay::Picture(image.clone()));
                }
            }
            Hit::Recent(i) => {
                if let Some(id) = self.recent.get(i).map(|s| s.id) {
                    self.resume(id);
                }
            }
            Hit::Tab(i) => {
                if let Some(Overlay::Screen(s)) = &mut self.overlay {
                    s.go(i);
                }
            }
            Hit::Field(i) => {
                if let Some(Providers { view: View::AddProvider(f, _) | View::AddKey(_, f), .. }) = self.providers() {
                    f.focus = i;
                }
            }
            Hit::Submit if matches!(self.overlay, Some(Overlay::Screen(_))) => self.screen_trust(),
            Hit::Submit => {
                if self.providers().is_some_and(|d| matches!(d.view, View::Risk(_))) {
                    self.activate_risk();
                } else if self.providers().is_some_and(|d| d.busy.is_none()) {
                    self.submit_form();
                }
            }
            Hit::Back => {
                if let Some(d) = self.providers() {
                    d.back();
                }
            }
            Hit::Close => self.overlay = None,
            Hit::Command(i) => self.run_suggestion(i),
            Hit::Approve(decision) => self.decide(decision),
            Hit::Tool(i) => {
                if let Some(Entry { kind: EntryKind::Tool { open, call_id, owner: None, .. }, rev }) = self.entries.get_mut(i) {
                    *open = !*open;
                    *rev += 1;
                    let task = call_id.clone();
                    self.touch_owned(&task);
                } else if let Some(Entry { kind: EntryKind::Tool { open, .. } | EntryKind::Thought { open, .. }, rev }) = self.entries.get_mut(i) {
                    *open = !*open;
                    *rev += 1;
                }
            }
            Hit::Mascot => self.sqwrtik.poked_at = Some(self.sqwrtik.tick),
            Hit::Mode => self.cycle_mode(),
            Hit::McpServer(i) => self.open_screen(Tab::Servers, |t| *t == Target::Server(i)),
            Hit::Fold(section) => self.fold(section),
            Hit::Effort => self.open_effort(),
            Hit::Model => {
                if self.has_providers {
                    self.open_models();
                } else {
                    self.open_providers();
                }
            }
        }
    }
}

/// A stretch of the transcript between where the mouse was pressed and
/// where it is now, in screen cells, in reading order once normalised.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub anchor: (u16, u16),
    pub head: (u16, u16),
    /// Whether the mouse moved; a press and release in place is a click.
    pub dragged: bool,
}

impl Selection {
    /// Start and end, start first (row, then column).
    pub fn ordered(&self) -> ((u16, u16), (u16, u16)) {
        let key = |p: (u16, u16)| (p.1, p.0);
        if key(self.anchor) <= key(self.head) { (self.anchor, self.head) } else { (self.head, self.anchor) }
    }

    /// Whether the cell at `(x, y)` is selected.
    pub fn covers(&self, x: u16, y: u16) -> bool {
        let ((sx, sy), (ex, ey)) = self.ordered();
        (sy..=ey).contains(&y) && (y != sy || x >= sx) && (y != ey || x <= ex)
    }

    /// The selected text of the transcript's rows, without the indent the
    /// transcript adds and without trailing blanks.
    pub fn text(&self, area: Rect, rows: &[String]) -> String {
        let ((sx, sy), (ex, ey)) = self.ordered();
        let mut lines = Vec::new();
        for y in sy..=ey {
            let row = rows.get(y.saturating_sub(area.y) as usize).map_or("", String::as_str);
            let from = if y == sy { (sx - area.x) as usize } else { 0 };
            let to = if y == ey { (ex - area.x) as usize + 1 } else { usize::MAX };
            // The first row counts from its own column, so the indent below
            // is measured against where the text really starts.
            let lead = " ".repeat(columns(row, 0, from).width());
            lines.push(format!("{lead}{}", columns(row, from, to)).trim_end().to_owned());
        }
        // Spaces only, so that the indent is as many bytes as columns.
        let indent = lines.iter().filter(|l| !l.is_empty()).map(|l| l.len() - l.trim_start_matches(' ').len()).min().unwrap_or(0);
        lines.iter().map(|l| l.get(indent..).unwrap_or("")).collect::<Vec<_>>().join("\n")
    }
}

/// The part of `s` between display columns `from` and `to`: what is
/// wholly in them, so a wide character half in the selection is left out,
/// and an accent goes with its letter.
fn columns(s: &str, from: usize, to: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    let mut out = String::new();
    let mut col = 0;
    for g in s.graphemes(true) {
        let w = g.width();
        if col + w > to {
            break;
        }
        if col >= from {
            out.push_str(g);
        }
        col += w;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(rows: &[&str], anchor: (u16, u16), head: (u16, u16)) -> String {
        let rows: Vec<String> = rows.iter().map(|r| r.to_string()).collect();
        Selection { anchor, head, dragged: true }.text(Rect { x: 0, y: 0, width: 20, height: 5 }, &rows)
    }

    #[test]
    fn a_selection_copies_whole_characters_by_their_columns() {
        // 日 takes columns 3 and 4, 本 5 and 6.
        assert_eq!(text(&["   日本語テキスト"], (4, 0), (8, 0)), "本語", "half of one at the start is left out");
        assert_eq!(text(&["   日本語テキスト"], (3, 0), (5, 0)), "日", "and at the end");
        // The first row's indent is counted in columns, not bytes.
        assert_eq!(text(&["日本 ab", "   cd"], (3, 0), (4, 1)), "ab\ncd");
    }
}
