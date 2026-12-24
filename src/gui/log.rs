//! A scrollback log: ANSI-coloured lines, capped length, follows the tail
//! until you scroll up, and can scroll to a given line (search).

use std::collections::VecDeque;

use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{self, Color32, FontId, Label, ScrollArea, TextStyle, TextWrapMode, Ui};

use crate::ansi::{self, AnsiSpan};

use super::theme;

pub const MAX_LINES: usize = 5000;

pub struct LogLine {
    pub spans: Vec<AnsiSpan>,
    pub plain: String,
}

pub struct LogBuffer {
    lines: VecDeque<LogLine>,
    max_lines: usize,
}

impl Default for LogBuffer {
    fn default() -> Self {
        Self::new(MAX_LINES)
    }
}

impl LogBuffer {
    pub fn new(max_lines: usize) -> Self {
        Self {
            lines: VecDeque::new(),
            max_lines,
        }
    }

    /// Append a raw (possibly ANSI-coloured) line. Returns how many old
    /// lines fell off the front, so index-based state (search matches) can
    /// be shifted to match.
    pub fn push(&mut self, raw: &str) -> usize {
        let spans = ansi::parse(raw);
        let plain = ansi::plain_text(&spans);
        self.lines.push_back(LogLine { spans, plain });
        let mut dropped = 0;
        while self.lines.len() > self.max_lines {
            self.lines.pop_front();
            dropped += 1;
        }
        dropped
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&LogLine> {
        self.lines.get(index)
    }

    pub fn iter(&self) -> impl Iterator<Item = &LogLine> {
        self.lines.iter()
    }

    /// Indices of every line containing `needle` (case-insensitive).
    pub fn find_all(&self, needle: &str) -> Vec<usize> {
        let needle = needle.to_lowercase();
        self.lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.plain.to_lowercase().contains(&needle))
            .map(|(i, _)| i)
            .collect()
    }

    pub fn to_text(&self) -> String {
        self.lines
            .iter()
            .map(|l| l.plain.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn line_job(line: &LogLine, default: Color32, highlight: bool, font: &FontId) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    if line.spans.is_empty() {
        // An empty line still needs its height.
        job.append(" ", 0.0, TextFormat::simple(font.clone(), default));
        return job;
    }
    for span in &line.spans {
        let style = span.style;
        let mut fg = style.fg.map_or(default, theme::ansi);
        let mut bg = style.bg.map(theme::ansi);
        if style.reverse {
            let swapped = bg.unwrap_or(theme::LOG_BG);
            bg = Some(fg);
            fg = swapped;
        }
        if style.dim {
            fg = fg.gamma_multiply(0.6);
        }
        let mut format = TextFormat::simple(font.clone(), fg);
        format.background = if highlight {
            theme::MATCH_BG
        } else {
            bg.unwrap_or(Color32::TRANSPARENT)
        };
        format.italics = style.italic;
        if style.underline {
            format.underline = egui::Stroke::new(1.0_f32, fg);
        }
        if style.strike {
            format.strikethrough = egui::Stroke::new(1.0_f32, fg);
        }
        job.append(&span.text, 0.0, format);
    }
    job
}

/// Draw the log filling the available space. `scroll_to` puts that line at
/// the top of the view (used by search); otherwise the view follows the tail
/// until the user scrolls away from it.
pub fn show(
    ui: &mut Ui,
    id: egui::Id,
    buffer: &LogBuffer,
    default_color: Color32,
    highlight: Option<usize>,
    scroll_to: Option<usize>,
) {
    egui::Frame::new()
        .fill(theme::LOG_BG)
        .inner_margin(4.0)
        .show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            let font = TextStyle::Monospace.resolve(ui.style());
            let row_height = ui.text_style_height(&TextStyle::Monospace);
            let stride = row_height + ui.spacing().item_spacing.y;
            let mut area = ScrollArea::both()
                .id_salt(id)
                .auto_shrink([false, false])
                .stick_to_bottom(true);
            if let Some(index) = scroll_to {
                area = area.vertical_scroll_offset(index as f32 * stride);
            }
            area.show_rows(ui, row_height, buffer.len(), |ui, range| {
                for index in range {
                    if let Some(line) = buffer.get(index) {
                        let job = line_job(line, default_color, highlight == Some(index), &font);
                        ui.add(
                            Label::new(job)
                                .wrap_mode(TextWrapMode::Extend)
                                .selectable(true),
                        );
                    }
                }
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_length_and_reports_what_fell_off() {
        let mut log = LogBuffer::new(3);
        for i in 0..3 {
            assert_eq!(log.push(&format!("line {i}")), 0);
        }
        assert_eq!(log.push("line 3"), 1);
        assert_eq!(log.get(0).unwrap().plain, "line 1");
        assert_eq!(log.len(), 3);
    }

    #[test]
    fn search_is_case_insensitive_and_ignores_colour_codes() {
        let mut log = LogBuffer::default();
        log.push("\x1b[31mERROR\x1b[0m: Boom");
        log.push("fine");
        log.push("another error here");
        assert_eq!(log.find_all("error"), vec![0, 2]);
        assert_eq!(log.find_all("zzz"), Vec::<usize>::new());
        assert_eq!(log.to_text(), "ERROR: Boom\nfine\nanother error here");
    }
}
