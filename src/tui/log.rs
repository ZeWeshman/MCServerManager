//! A scrollback log with ANSI colours, follow-the-tail behaviour and
//! line-index search support (Textual's `RichLog`).

use std::collections::VecDeque;

use ratatui::text::Line;

use super::ansi::{parse_ansi_line, plain_text};

pub const MAX_LINES: usize = 5000;

pub struct LogLine {
    pub plain: String,
    pub line: Line<'static>,
}

pub struct LogView {
    pub lines: VecDeque<LogLine>,
    max_lines: usize,
    /// How many lines the view is scrolled up from the bottom (0 = following).
    pub scroll: usize,
    pub hscroll: u16,
    /// Set by the renderer so paging and jumps know the viewport size.
    pub viewport_h: usize,
    pub viewport_w: usize,
}

impl Default for LogView {
    fn default() -> Self {
        Self::new(MAX_LINES)
    }
}

impl LogView {
    pub fn new(max_lines: usize) -> Self {
        Self {
            lines: VecDeque::new(),
            max_lines,
            scroll: 0,
            hscroll: 0,
            viewport_h: 20,
            viewport_w: 80,
        }
    }

    /// Append a raw (possibly ANSI-coloured) line. Returns how many old
    /// lines fell off the front, so index-based state (search matches) can
    /// be shifted to match.
    pub fn push(&mut self, raw: &str) -> usize {
        let line = parse_ansi_line(raw);
        let plain = plain_text(&line);
        self.lines.push_back(LogLine { plain, line });
        if self.scroll > 0 {
            self.scroll += 1; // keep what the reader is looking at in place
        }
        let mut dropped = 0;
        while self.lines.len() > self.max_lines {
            self.lines.pop_front();
            dropped += 1;
        }
        self.scroll = self.scroll.min(self.max_scroll());
        dropped
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    pub fn max_scroll(&self) -> usize {
        self.lines.len().saturating_sub(self.viewport_h)
    }

    pub fn scroll_up(&mut self, n: usize) {
        self.scroll = (self.scroll + n).min(self.max_scroll());
    }

    pub fn scroll_down(&mut self, n: usize) {
        self.scroll = self.scroll.saturating_sub(n);
    }

    pub fn page(&self) -> usize {
        self.viewport_h.saturating_sub(1).max(1)
    }

    pub fn to_bottom(&mut self) {
        self.scroll = 0;
    }

    pub fn to_top(&mut self) {
        self.scroll = self.max_scroll();
    }

    pub fn scroll_left(&mut self, n: u16) {
        self.hscroll = self.hscroll.saturating_sub(n);
    }

    pub fn scroll_right(&mut self, n: u16) {
        self.hscroll = self.hscroll.saturating_add(n);
    }

    /// Scroll so line `index` sits at the top of the viewport.
    pub fn jump_to_line(&mut self, index: usize) {
        let from_bottom = self.lines.len().saturating_sub(index + self.viewport_h);
        self.scroll = from_bottom.min(self.max_scroll());
    }

    /// Index range of the lines currently on screen.
    pub fn visible_range(&self) -> (usize, usize) {
        let end = self.lines.len().saturating_sub(self.scroll);
        (end.saturating_sub(self.viewport_h), end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filled(n: usize, viewport: usize) -> LogView {
        let mut log = LogView::new(100);
        log.viewport_h = viewport;
        for i in 0..n {
            log.push(&format!("line {i}"));
        }
        log
    }

    #[test]
    fn follows_the_tail_until_scrolled_then_stays_put() {
        let mut log = filled(30, 10);
        assert_eq!(log.visible_range(), (20, 30));
        log.scroll_up(5);
        assert_eq!(log.visible_range(), (15, 25));
        log.push("new");
        assert_eq!(
            log.visible_range(),
            (15, 25),
            "view is anchored while scrolled"
        );
        log.to_bottom();
        assert_eq!(log.visible_range(), (21, 31));
    }

    #[test]
    fn drops_oldest_beyond_the_cap_and_reports_it() {
        let mut log = LogView::new(3);
        for i in 0..3 {
            assert_eq!(log.push(&format!("{i}")), 0);
        }
        assert_eq!(log.push("3"), 1);
        assert_eq!(log.lines.front().unwrap().plain, "1");
    }

    #[test]
    fn jump_puts_the_line_at_the_top_and_clamps_near_the_end() {
        let mut log = filled(50, 10);
        log.jump_to_line(5);
        assert_eq!(log.visible_range().0, 5);
        log.jump_to_line(48);
        assert_eq!(log.scroll, 0, "can't scroll past the bottom");
        log.jump_to_line(0);
        assert_eq!(log.visible_range(), (0, 10));
    }

    #[test]
    fn short_logs_never_scroll() {
        let mut log = filled(3, 10);
        log.scroll_up(5);
        assert_eq!(log.scroll, 0);
        assert_eq!(log.visible_range(), (0, 3));
    }
}
