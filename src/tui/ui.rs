//! Drawing. Everything here is a pure function of the app state plus the
//! frame; it records clickable regions into `hits`/`wheel` as it goes so
//! the mouse handler never has to re-derive the layout.

use ratatui::layout::{Alignment, Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph, Wrap};
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::core::Config;

use super::action::{Action, Hit, Section, WheelTarget};
use super::app::App;
use super::input::LineInput;
use super::log::LogView;
use super::modal::{
    ConfirmModal, CrashModal, ManageModal, Modal, ServerEditModal, ValueEditModal,
    SERVER_FIELD_LABELS,
};
use super::pane::{ModsSection, PaneFocus, PlayitPane, PropsSection, ServerPane, StatusKind};
use super::theme::{self, button_style, dim, input_style, parse_hex_color, Variant};

/// At this many terminal rows the main buttons switch to the 3-row size.
pub const TALL_TERMINAL_ROWS: u16 = 36;
/// Extra width of a tall button around its label (2 spaces each side).
const TALL_BUTTON_PAD: u16 = 4;

pub struct Ctx<'a> {
    pub hits: &'a mut Vec<Hit>,
    pub wheel: &'a mut Vec<(Rect, WheelTarget)>,
    pub cursor: &'a mut Option<Position>,
    pub focused: bool,
    /// Tall terminal: main control buttons get Textual's 3-row size.
    pub tall: bool,
}

impl Ctx<'_> {
    fn hit(&mut self, rect: Rect, action: Action) {
        if rect.width > 0 && rect.height > 0 {
            self.hits.push(Hit { rect, action });
        }
    }
}

fn width(text: &str) -> u16 {
    UnicodeWidthStr::width(text).min(u16::MAX as usize) as u16
}

fn cut(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = UnicodeWidthChar::width(c).unwrap_or(0);
        if used + w > max {
            break;
        }
        out.push(c);
        used += w;
    }
    out
}

fn pad_to(text: &str, columns: usize) -> String {
    let mut out = cut(text, columns);
    let used = UnicodeWidthStr::width(out.as_str());
    out.push_str(&" ".repeat(columns.saturating_sub(used)));
    out
}

fn sub(parent: Rect, x: u16, y: u16, w: u16, h: u16) -> Rect {
    Rect::new(x, y, w, h).intersection(parent)
}

pub fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    )
}

/// Left-to-right layout that wraps to a new row when an item doesn't fit.
fn flow(widths: &[u16], total: u16) -> (Vec<(u16, u16)>, u16) {
    let mut positions = Vec::with_capacity(widths.len());
    let (mut x, mut y) = (0u16, 0u16);
    for &w in widths {
        if x > 0 && x + w > total {
            x = 0;
            y += 1;
        }
        positions.push((x, y));
        x += w + 1;
    }
    (positions, y + 1)
}

// ===================================================================== app
pub fn draw(frame: &mut Frame, app: &mut App) {
    app.hits.clear();
    app.wheel.clear();
    app.cursor = None;
    app.modal_hit_start = 0;

    let area = frame.area();
    if area.width < 24 || area.height < 8 {
        frame.render_widget(
            Paragraph::new("Terminal too small").style(Style::new().fg(theme::WARNING)),
            area,
        );
        return;
    }
    frame.render_widget(
        Block::new().style(Style::new().bg(theme::BG).fg(theme::FG)),
        area,
    );
    let [header, tabs, body, bcast, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(area);

    let tall = area.height >= TALL_TERMINAL_ROWS;
    let pane_focused = app.modals.is_empty() && !app.broadcast_focus;
    let modal_open = !app.modals.is_empty();
    let active = app.active;
    let subtitle_alert = app.subtitle.starts_with("ATTENTION");
    let App {
        panes,
        playit_pane,
        hits,
        wheel,
        cursor,
        subtitle,
        modals,
        cfg,
        broadcast,
        broadcast_focus,
        toasts,
        quitting,
        ..
    } = app;

    {
        let mut ctx = Ctx {
            hits,
            wheel,
            cursor,
            focused: pane_focused,
            tall,
        };
        draw_header(frame, header, subtitle, subtitle_alert);
        draw_tabs(frame, tabs, panes, active, &mut ctx);
        if active == 0 {
            draw_playit(frame, body, playit_pane, &mut ctx);
        } else if let Some(pane) = panes.get_mut(active - 1) {
            draw_server(frame, body, pane, &mut ctx);
        }

        let bcast_focused = *broadcast_focus && !modal_open;
        ctx.focused = bcast_focused;
        frame.render_widget(
            Paragraph::new(Span::styled(" >> ", Style::new().fg(theme::ACCENT).bold())),
            sub(bcast, bcast.x, bcast.y, 4, 1),
        );
        let input_rect = sub(
            bcast,
            bcast.x + 4,
            bcast.y,
            bcast.width.saturating_sub(4),
            1,
        );
        draw_input(
            frame,
            &mut ctx,
            input_rect,
            broadcast,
            bcast_focused,
            Action::FocusBroadcast,
        );

        draw_footer(frame, footer, active, *quitting, &mut ctx);
        draw_toasts(frame, area, toasts);
    }

    // Modals sit on top (over a dimmed backdrop, like Textual's ModalScreen);
    // only their own hits may react to clicks.
    if modal_open {
        frame
            .buffer_mut()
            .set_style(area, Style::new().add_modifier(Modifier::DIM));
    }
    let mut modal_hits = Vec::new();
    let mut modal_wheel = Vec::new();
    let mut modal_cursor = None;
    {
        let mut ctx = Ctx {
            hits: &mut modal_hits,
            wheel: &mut modal_wheel,
            cursor: &mut modal_cursor,
            focused: true,
            tall,
        };
        // Only the top modal is painted: stacked ones (Add over Manage)
        // would otherwise bleed through each other.
        if let Some(top) = modals.last_mut() {
            draw_modal(frame, area, top, cfg, &mut ctx);
        }
    }
    if modal_open {
        app.modal_hit_start = app.hits.len();
        app.hits.extend(modal_hits);
        app.wheel.extend(modal_wheel);
        app.cursor = modal_cursor;
    }
    // Highlight the topmost clickable control beneath the pointer. Applying
    // only a background style preserves semantic foreground colours (status
    // indicators, shortcut keys, warnings, etc.).
    let first = if modal_open { app.modal_hit_start } else { 0 };
    if let Some(position) = app.hover {
        if let Some(hit) = app
            .hits
            .iter()
            .skip(first)
            .rev()
            .find(|hit| super::action::contains(hit.rect, position.x, position.y))
        {
            // Lift each cell's existing background slightly rather than
            // applying a single highlight colour. This stays neutral and
            // works even when the text is already bold or has semantic colors.
            let buffer = frame.buffer_mut();
            for y in hit.rect.y..hit.rect.bottom() {
                for x in hit.rect.x..hit.rect.right() {
                    if let Some(cell) = buffer.cell_mut((x, y)) {
                        let bg = cell.bg;
                        cell.set_bg(shade(bg, 12));
                    }
                }
            }
        }
    }

    if let Some(position) = app.cursor {
        frame.set_cursor_position(position);
    }
}

fn draw_header(frame: &mut Frame, area: Rect, subtitle: &str, alert: bool) {
    frame.render_widget(
        Block::new().style(Style::new().bg(theme::PANEL).fg(theme::FG)),
        area,
    );
    let sub_style = if alert {
        Style::new().fg(theme::ERROR).bold()
    } else {
        Style::new().fg(theme::FG)
    };
    let title = Line::from(vec![
        Span::styled("Minecraft Server Manager", Style::new().bold()),
        Span::styled(" — ", dim()),
        Span::styled(subtitle.to_string(), sub_style),
    ]);
    frame.render_widget(Paragraph::new(title).alignment(Alignment::Center), area);
    let clock = chrono::Local::now().format(" %H:%M:%S ").to_string();
    let clock_w = width(&clock);
    if area.width > clock_w + 56 {
        let rect = sub(area, area.right() - clock_w, area.y, clock_w, 1);
        frame.render_widget(
            Paragraph::new(Span::styled(clock, Style::new().bg(Color::Rgb(48, 54, 61)))),
            rect,
        );
    }
}

fn draw_tabs(
    frame: &mut Frame,
    area: Rect,
    panes: &[ServerPane],
    active: usize,
    ctx: &mut Ctx<'_>,
) {
    struct Tab {
        spans: Vec<Span<'static>>,
        w: u16,
    }
    let mut tabs: Vec<Tab> = Vec::new();
    let build = |dot: Option<(&'static str, ratatui::style::Color)>,
                 name: &str,
                 color: Option<ratatui::style::Color>,
                 is_active: bool| {
        let mut spans = vec![Span::raw(" ")];
        if let Some((glyph, c)) = dot {
            spans.push(Span::styled(format!("{glyph} "), Style::new().fg(c)));
        }
        let mut style = Style::new().fg(color.unwrap_or(theme::FG));
        if is_active {
            style = style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
        } else {
            style = style.add_modifier(Modifier::DIM);
        }
        spans.push(Span::styled(name.to_string(), style));
        spans.push(Span::raw(" "));
        let w = spans.iter().map(|s| width(&s.content)).sum();
        Tab { spans, w }
    };
    tabs.push(build(None, "playit", None, active == 0));
    for (i, pane) in panes.iter().enumerate() {
        let dot = match pane.status_text().1 {
            StatusKind::Running => ("●", theme::SUCCESS),
            StatusKind::Starting => ("●", theme::WARNING),
            StatusKind::Crashed => ("●", theme::ERROR),
            StatusKind::Stopped => ("○", theme::DIM),
        };
        tabs.push(build(
            Some(dot),
            pane.name(),
            parse_hex_color(&pane.spec.color),
            active == i + 1,
        ));
    }

    // Slide the window so the active tab is always visible.
    let mut first = 0;
    while first < active && tabs[first..=active].iter().map(|t| t.w + 1).sum::<u16>() > area.width {
        first += 1;
    }
    // Textual draws a rule under the strip with the active tab's span lit.
    frame.render_widget(
        Paragraph::new(Span::styled(
            "━".repeat(area.width as usize),
            Style::new().fg(theme::BORDER),
        )),
        sub(area, area.x, area.y + 1, area.width, 1),
    );
    let mut x = area.x;
    for (index, tab) in tabs.into_iter().enumerate().skip(first) {
        if x >= area.right() {
            break;
        }
        let rect = sub(area, x, area.y, tab.w, 1);
        frame.render_widget(Paragraph::new(Line::from(tab.spans)), rect);
        ctx.hit(rect, Action::SelectTab(index));
        if index == active {
            let bar = sub(area, x, area.y + 1, tab.w, 1);
            frame.render_widget(
                Paragraph::new(Span::styled(
                    "━".repeat(tab.w as usize),
                    Style::new().fg(theme::ACCENT),
                )),
                bar,
            );
        }
        let click_row = sub(area, x, area.y + 1, tab.w, 1);
        ctx.hit(click_row, Action::SelectTab(index));
        x += tab.w + 1;
    }
}

fn draw_footer(frame: &mut Frame, area: Rect, active: usize, quitting: bool, ctx: &mut Ctx<'_>) {
    frame.render_widget(
        Block::new().style(Style::new().bg(theme::PANEL).fg(theme::FG)),
        area,
    );
    if quitting {
        let text = " Stopping servers... press Ctrl+Q again to force-kill them and quit ";
        frame.render_widget(
            Paragraph::new(Span::styled(text, Style::new().fg(theme::WARNING).bold())),
            area,
        );
        return;
    }
    // Every hint is also a button: clicking it does exactly what its key does.
    let context: Vec<(&str, &str, Action)> = if active == 0 {
        vec![
            ("F5", "Start", Action::PlayitStart),
            ("F6", "Stop", Action::PlayitStop),
            ("F7", "Restart", Action::PlayitRestart),
            ("F8", "Status", Action::PlayitStatus),
            ("F9", "Attach", Action::PlayitAttach),
            ("F10", "Detach", Action::PlayitDetach),
        ]
    } else {
        vec![
            ("F5", "Start", Action::Start),
            ("F6", "Stop", Action::Stop),
            ("F7", "Restart", Action::Restart),
            ("F8", "/reload", Action::McReload),
            ("F9", "Kill", Action::Kill),
            ("^F", "Search", Action::FocusSearch),
            ("F4", "Sections", Action::CycleSections),
            ("^T", "Broadcast", Action::FocusBroadcast),
            ("^O", "Open folder", Action::OpenFolder),
        ]
    };
    let fixed = [
        ("F1", "Help", Action::Help),
        ("F2", "Servers", Action::Manage),
        ("^Q", "Quit", Action::Quit),
    ];
    let fixed_w: u16 = fixed.iter().map(|(k, d, _)| width(k) + width(d) + 3).sum();
    let budget = area.width.saturating_sub(fixed_w + 1);

    let key_style = Style::new().fg(theme::ACCENT).bold();
    let desc_style = Style::new().fg(theme::FG);
    let mut spans: Vec<Span<'static>> = vec![Span::raw(" ")];
    let mut used = 1u16;
    for (key, desc, action) in context {
        let w = width(key) + width(desc) + 3;
        if used + w > budget {
            break;
        }
        spans.push(Span::styled(key.to_string(), key_style));
        spans.push(Span::styled(format!(" {desc}  "), desc_style));
        ctx.hit(sub(area, area.x + used, area.y, w - 2, 1), action);
        used += w;
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);

    let mut right: Vec<Span<'static>> = Vec::new();
    let mut x = area.right().saturating_sub(fixed_w);
    for (key, desc, action) in fixed {
        let w = width(key) + width(desc) + 3;
        right.push(Span::styled(key.to_string(), key_style));
        right.push(Span::styled(format!(" {desc}  "), desc_style));
        ctx.hit(sub(area, x, area.y, w - 2, 1), action);
        x += w;
    }
    let rect = sub(
        area,
        area.right().saturating_sub(fixed_w),
        area.y,
        fixed_w,
        1,
    );
    frame.render_widget(Paragraph::new(Line::from(right)), rect);
}

fn draw_toasts(frame: &mut Frame, area: Rect, toasts: &super::toast::Toasts) {
    let mut bottom = area.bottom().saturating_sub(2);
    for toast in toasts.items.iter().rev() {
        let max_w = area.width.saturating_sub(2).min(48);
        let text_w = width(&toast.text);
        let w = (text_w + 4).clamp(14, max_w);
        let lines = (text_w / w.saturating_sub(4).max(1) + 1).min(4);
        let h = lines;
        if bottom < area.y + h {
            break;
        }
        let rect = Rect::new(area.right() - w - 1, bottom - h, w, h);
        bottom -= h + 1;
        frame.render_widget(Clear, rect);
        let block = Block::new()
            .borders(Borders::LEFT)
            .border_type(BorderType::Thick)
            .border_style(Style::new().fg(toast.severity.color()))
            .padding(Padding::horizontal(1))
            .style(Style::new().bg(theme::PANEL).fg(theme::FG));
        frame.render_widget(
            Paragraph::new(toast.text.as_str())
                .wrap(Wrap { trim: true })
                .block(block),
            rect,
        );
    }
}

// ============================================================== shared bits
fn draw_button(
    frame: &mut Frame,
    ctx: &mut Ctx<'_>,
    area: Rect,
    (x, y): (u16, u16),
    label: &str,
    variant: Variant,
    action: Action,
) {
    let rect = sub(area, x, y, width(label) + 2, 1);
    frame.render_widget(
        Paragraph::new(Span::styled(format!(" {label} "), button_style(variant))),
        rect,
    );
    ctx.hit(rect, action);
}

fn shade(color: Color, delta: i16) -> Color {
    match color {
        Color::Rgb(r, g, b) => {
            let f = |c: u8| (c as i16 + delta).clamp(0, 255) as u8;
            Color::Rgb(f(r), f(g), f(b))
        }
        other => other,
    }
}

/// A touch-sized button: 3 rows with a light hairline on top and a dark one
/// below, like Textual's raised buttons. Falls back to the 1-row button on
/// short terminals, so nothing that calls it needs to care which it got.
fn draw_tall_button(
    frame: &mut Frame,
    ctx: &mut Ctx<'_>,
    area: Rect,
    (x, y): (u16, u16),
    label: &str,
    variant: Variant,
    action: Action,
) {
    if !ctx.tall {
        return draw_button(frame, ctx, area, (x, y), label, variant, action);
    }
    let style = button_style(variant);
    let bg = style.bg.unwrap_or(theme::PANEL);
    let w = width(label) + TALL_BUTTON_PAD;
    let rect = sub(area, x, y, w, 3);
    let edge = |glyph: &str, delta: i16| {
        Line::from(Span::styled(
            glyph.repeat(w as usize),
            Style::new().fg(shade(bg, delta)).bg(bg),
        ))
    };
    let text = Paragraph::new(vec![
        edge("▔", 36),
        Line::from(Span::styled(format!("  {label}  "), style)),
        edge("▁", -36),
    ]);
    frame.render_widget(text, rect);
    ctx.hit(rect, action);
}

fn draw_input(
    frame: &mut Frame,
    ctx: &mut Ctx<'_>,
    rect: Rect,
    input: &LineInput,
    focused: bool,
    action: Action,
) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    frame.render_widget(Block::new().style(input_style(focused)), rect);
    let (text, col, placeholder) = input.view(rect.width as usize);
    let style = if placeholder {
        input_style(focused).fg(theme::DIM)
    } else {
        input_style(focused)
    };
    frame.render_widget(Paragraph::new(Span::styled(text, style)), rect);
    if focused {
        *ctx.cursor = Some(Position::new(rect.x + col as u16, rect.y));
    }
    ctx.hit(rect, action);
}

fn draw_log(
    frame: &mut Frame,
    ctx: &mut Ctx<'_>,
    area: Rect,
    log: &mut LogView,
    highlight: Option<usize>,
) {
    let mut block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(theme::BORDER));
    let inner = block.inner(area);
    log.viewport_h = inner.height as usize;
    log.viewport_w = inner.width as usize;
    log.scroll = log.scroll.min(log.max_scroll());
    if log.scroll > 0 {
        block = block.title_bottom(
            Line::from(Span::styled(
                format!(" {} lines below - Ctrl+End to follow ", log.scroll),
                Style::new().fg(theme::WARNING),
            ))
            .right_aligned(),
        );
    }
    frame.render_widget(block, area);

    let (start, end) = log.visible_range();
    let lines: Vec<Line<'static>> = (start..end)
        .map(|i| {
            let line = log.lines[i].line.clone();
            if highlight == Some(i) {
                line.patch_style(Style::new().bg(theme::MATCH_BG))
            } else {
                line
            }
        })
        .collect();
    frame.render_widget(Paragraph::new(lines).scroll((0, log.hscroll)), inner);
    ctx.wheel.push((area, WheelTarget::Log));
}

// ================================================================= playit
fn draw_playit(frame: &mut Frame, area: Rect, pane: &mut PlayitPane, ctx: &mut Ctx<'_>) {
    let buttons: [(&str, Variant, Action); 6] = [
        ("Start", Variant::Success, Action::PlayitStart),
        ("Stop", Variant::Warning, Action::PlayitStop),
        ("Restart", Variant::Default, Action::PlayitRestart),
        ("Status", Variant::Default, Action::PlayitStatus),
        ("Attach (live)", Variant::Primary, Action::PlayitAttach),
        ("Detach", Variant::Default, Action::PlayitDetach),
    ];
    let widths: Vec<u16> = buttons
        .iter()
        .map(|(l, ..)| width(l) + if ctx.tall { TALL_BUTTON_PAD } else { 2 })
        .collect();
    let (positions, flow_rows) = flow(&widths, area.width);
    let row_h = if ctx.tall { 3 } else { 1 };
    let rows = flow_rows * row_h;
    for ((label, variant, action), (x, y)) in buttons.into_iter().zip(positions) {
        draw_tall_button(
            frame,
            ctx,
            area,
            (area.x + x, area.y + y * row_h),
            label,
            variant,
            action,
        );
    }
    let log_rect = sub(
        area,
        area.x,
        area.y + rows,
        area.width,
        area.height.saturating_sub(rows),
    );
    draw_log(frame, ctx, log_rect, &mut pane.log, None);
}

// ================================================================= server
enum Body {
    Props { rows: u16 },
    Mods { rows: u16 },
}

fn section_desired_rows(pane: &ServerPane, section: Section) -> u16 {
    match section {
        Section::Props => pane
            .props
            .as_ref()
            .map_or(1, |p| p.rows.len().clamp(1, 10) as u16),
        Section::Mods => pane
            .mods
            .as_ref()
            .map_or(1, |p| p.entries.len().clamp(1, 8) as u16),
        Section::Plugins => pane
            .plugins
            .as_ref()
            .map_or(1, |p| p.entries.len().clamp(1, 8) as u16),
    }
}

fn draw_server(frame: &mut Frame, area: Rect, pane: &mut ServerPane, ctx: &mut Ctx<'_>) {
    // ---- controls row (buttons + status + resources), wrapping if narrow
    let (status, kind) = pane.status_text();
    let status_color = match kind {
        StatusKind::Crashed => theme::ERROR,
        StatusKind::Running => theme::SUCCESS,
        StatusKind::Starting => theme::WARNING,
        StatusKind::Stopped => theme::DIM,
    };
    let resources = pane.resources_text();
    let buttons: [(&str, Variant, Action); 5] = [
        ("Start", Variant::Success, Action::Start),
        ("Stop", Variant::Warning, Action::Stop),
        ("Restart", Variant::Default, Action::Restart),
        ("Reload", Variant::Default, Action::McReload),
        ("Force kill", Variant::Error, Action::Kill),
    ];
    let mut widths: Vec<u16> = buttons
        .iter()
        .map(|(l, ..)| width(l) + if ctx.tall { TALL_BUTTON_PAD } else { 2 })
        .collect();
    widths.push(width(&status));
    if !resources.is_empty() {
        widths.push(width(&resources));
    }
    let (positions, flow_rows) = flow(&widths, area.width);
    let row_h = if ctx.tall { 3 } else { 1 };
    let ctrl_rows = flow_rows * row_h;

    let companion = pane.companion_text();
    let comp_rows = u16::from(!companion.is_empty());
    let crash_rows = u16::from(pane.crash_report.is_some());
    let sections: Vec<Section> = [Section::Props, Section::Mods, Section::Plugins]
        .into_iter()
        .filter(|s| pane.has_section(*s))
        .collect();

    let fixed =
        ctrl_rows + comp_rows + crash_rows + 1 /*search*/ + 1 /*console*/ + sections.len() as u16;
    let min_log = 5;
    let mut spare = area.height.saturating_sub(fixed + min_log);

    // ---- size the expanded sections (hint + list + button row each)
    let mut bodies: Vec<Option<Body>> = Vec::new();
    for section in &sections {
        if !pane.is_expanded(*section) {
            bodies.push(None);
            continue;
        }
        let chrome = if *section == Section::Props { 3 } else { 2 }; // hint (+ table header) + buttons
        let want = section_desired_rows(pane, *section);
        let have = spare.saturating_sub(chrome).min(want);
        if have == 0 {
            bodies.push(None);
            continue;
        }
        spare -= chrome + have;
        bodies.push(Some(match section {
            Section::Props => Body::Props { rows: have },
            _ => Body::Mods { rows: have },
        }));
    }
    let bodies_h: u16 = bodies
        .iter()
        .zip(&sections)
        .map(|(b, s)| match b {
            Some(Body::Props { rows }) => rows + 3,
            Some(Body::Mods { rows }) => rows + 2,
            None => {
                let _ = s;
                0
            }
        })
        .sum();

    let mut y = area.y;
    let right = area.x;

    // controls
    let label_count = buttons.len();
    for (i, (label, variant, action)) in buttons.into_iter().enumerate() {
        let (x, row) = positions[i];
        draw_tall_button(
            frame,
            ctx,
            area,
            (right + x, y + row * row_h),
            label,
            variant,
            action,
        );
    }
    let (sx, srow) = positions[label_count];
    frame.render_widget(
        Paragraph::new(Span::styled(status, Style::new().fg(status_color).bold())),
        sub(
            area,
            right + sx,
            y + srow * row_h + row_h / 2,
            widths[label_count],
            1,
        ),
    );
    if !resources.is_empty() {
        let (rx, rrow) = positions[label_count + 1];
        frame.render_widget(
            Paragraph::new(Span::styled(resources, dim())),
            sub(
                area,
                right + rx,
                y + rrow * row_h + row_h / 2,
                widths[label_count + 1],
                1,
            ),
        );
    }
    y += ctrl_rows;

    if comp_rows == 1 {
        frame.render_widget(
            Paragraph::new(Span::styled(companion, Style::new().fg(theme::FG))),
            sub(area, right, y, area.width, 1),
        );
        y += 1;
    }
    if crash_rows == 1 {
        draw_button(
            frame,
            ctx,
            area,
            (right, y),
            "View crash report  (Ctrl+E)",
            Variant::Error,
            Action::ShowCrashReport,
        );
        y += 1;
    }

    // search row
    {
        let status_text = pane.search_status.clone();
        let prev_w = width("Prev") + 4;
        let next_w = width("Next") + 4;
        let status_w = if status_text.is_empty() {
            0
        } else {
            width(&status_text) + 1
        };
        let input_w = area
            .width
            .saturating_sub(prev_w + next_w + status_w + 2)
            .max(8);
        let input_rect = sub(area, right, y, input_w, 1);
        let focused = ctx.focused && pane.focus == PaneFocus::Search;
        draw_input(
            frame,
            ctx,
            input_rect,
            &pane.search,
            focused,
            Action::FocusSearch,
        );
        let mut x = right + input_w + 1;
        draw_button(
            frame,
            ctx,
            area,
            (x, y),
            "↑ Prev",
            Variant::Default,
            Action::SearchPrev,
        );
        x += prev_w + 1;
        draw_button(
            frame,
            ctx,
            area,
            (x, y),
            "↓ Next",
            Variant::Default,
            Action::SearchNext,
        );
        x += next_w + 1;
        if status_w > 0 {
            frame.render_widget(
                Paragraph::new(Span::styled(status_text, dim())),
                sub(area, x, y, status_w, 1),
            );
        }
        y += 1;
    }

    // log
    let log_h = area
        .height
        .saturating_sub(y - area.y + 1 + sections.len() as u16 + bodies_h);
    let log_rect = sub(area, right, y, area.width, log_h);
    let highlight = pane.current_match();
    draw_log(frame, ctx, log_rect, &mut pane.log, highlight);
    y += log_h;

    // console
    {
        frame.render_widget(
            Paragraph::new(Span::styled(" ❯ ", Style::new().fg(theme::SUCCESS).bold())),
            sub(area, right, y, 3, 1),
        );
        let rect = sub(area, right + 3, y, area.width.saturating_sub(3), 1);
        let focused = ctx.focused && pane.focus == PaneFocus::Console;
        draw_input(frame, ctx, rect, &pane.cmd, focused, Action::FocusConsole);
        y += 1;
    }

    // sections
    let running = pane.running;
    for (section, body) in sections.iter().zip(bodies) {
        let expanded = pane.is_expanded(*section);
        let focused = pane.focus == PaneFocus::Section(*section) && ctx.focused;
        let header_style = if focused {
            Style::new().fg(theme::ACCENT).bold()
        } else {
            Style::new().fg(theme::FG).bold()
        };
        let arrow = if expanded { "▼" } else { "▶" };
        let rect = sub(area, right, y, area.width, 1);
        frame.render_widget(
            Paragraph::new(Line::from(vec![Span::styled(
                format!(" {arrow} {}", section.title()),
                header_style,
            )])),
            rect,
        );
        ctx.hit(rect, Action::ToggleSection(*section));
        y += 1;
        match body {
            Some(Body::Props { rows }) => {
                if let Some(props) = &mut pane.props {
                    draw_props(frame, ctx, area, y, rows, props, focused);
                }
                y += rows + 3;
            }
            Some(Body::Mods { rows }) => {
                let list = match section {
                    Section::Mods => pane.mods.as_mut(),
                    _ => pane.plugins.as_mut(),
                };
                if let Some(list) = list {
                    draw_mods(frame, ctx, area, y, rows, *section, list, running, focused);
                }
                y += rows + 2;
            }
            None => {}
        }
    }
}

fn draw_props(
    frame: &mut Frame,
    ctx: &mut Ctx<'_>,
    area: Rect,
    y: u16,
    rows: u16,
    props: &mut PropsSection,
    focused: bool,
) {
    let hint = "Enter/double-click: toggle, adjust numbers with ↑/↓, or edit text. Then Save.";
    frame.render_widget(
        Paragraph::new(Span::styled(format!("   {hint}"), dim())),
        sub(area, area.x, y, area.width, 1),
    );

    let key_w = props
        .rows
        .iter()
        .map(|(k, _)| width(k))
        .max()
        .unwrap_or(3)
        .clamp(8, (area.width * 2 / 5).max(8));
    let value_w = area.width.saturating_sub(key_w + 3);
    let head = Style::new()
        .fg(theme::DIM)
        .add_modifier(Modifier::UNDERLINED);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::raw(" "),
            Span::styled(pad_to("Key", key_w as usize), head),
            Span::raw(" "),
            Span::styled(pad_to("Value", value_w as usize), head),
        ])),
        sub(area, area.x, y + 1, area.width, 1),
    );

    let visible = rows as usize;
    // Treat the entire properties section (hint, table header, rows and
    // buttons) as its scroll target. This is more forgiving than restricting
    // wheel hit-testing to the data rows alone.
    ctx.wheel.push((
        sub(area, area.x, y, area.width, rows + 3),
        WheelTarget::Props(visible),
    ));
    if props.row < props.scroll {
        props.scroll = props.row;
    } else if props.row >= props.scroll + visible {
        props.scroll = props.row + 1 - visible;
    }
    for (offset, (index, (key, value))) in props
        .rows
        .iter()
        .enumerate()
        .skip(props.scroll)
        .take(visible)
        .enumerate()
    {
        let row_y = y + 2 + offset as u16;
        let cell_style = |col: usize| {
            let numeric_here = props
                .numeric
                .as_ref()
                .is_some_and(|n| n.row == index && n.col == col);
            if index == props.row && col == props.col && focused {
                if numeric_here {
                    Style::new()
                        .bg(theme::WARNING)
                        .fg(ratatui::style::Color::Black)
                        .bold()
                } else {
                    Style::new()
                        .bg(theme::SELECT_BG)
                        .fg(ratatui::style::Color::White)
                }
            } else {
                Style::new().fg(theme::FG)
            }
        };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::raw(" "),
                Span::styled(pad_to(key, key_w as usize), cell_style(0)),
                Span::raw(" "),
                Span::styled(pad_to(value, value_w as usize), cell_style(1)),
            ])),
            sub(area, area.x, row_y, area.width, 1),
        );
        ctx.hit(
            sub(area, area.x + 1, row_y, key_w, 1),
            Action::PropsCell { row: index, col: 0 },
        );
        ctx.hit(
            sub(area, area.x + 2 + key_w, row_y, value_w, 1),
            Action::PropsCell { row: index, col: 1 },
        );
    }
    if props.rows.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled("   (no properties)", dim())),
            sub(area, area.x, y + 2, area.width, 1),
        );
    }
    let button_y = y + 2 + rows;
    draw_button(
        frame,
        ctx,
        area,
        (area.x + 1, button_y),
        "Reload",
        Variant::Default,
        Action::PropsReload,
    );
    draw_button(
        frame,
        ctx,
        area,
        (area.x + 10, button_y),
        "Save",
        Variant::Primary,
        Action::PropsSave,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_mods(
    frame: &mut Frame,
    ctx: &mut Ctx<'_>,
    area: Rect,
    y: u16,
    rows: u16,
    section: Section,
    list: &mut ModsSection,
    running: bool,
    focused: bool,
) {
    let hint = "Space/click to toggle a mod on or off. Only editable while the server is stopped.";
    frame.render_widget(
        Paragraph::new(Span::styled(format!("   {hint}"), dim())),
        sub(area, area.x, y, area.width, 1),
    );
    let visible = rows as usize;
    // Include the hint and reload row so scrolling anywhere in the section
    // consistently targets this list.
    ctx.wheel.push((
        sub(area, area.x, y, area.width, rows + 2),
        WheelTarget::Mods(section, visible),
    ));
    if list.cursor < list.scroll {
        list.scroll = list.cursor;
    } else if list.cursor >= list.scroll + visible {
        list.scroll = list.cursor + 1 - visible;
    }
    for (offset, (index, entry)) in list
        .entries
        .iter()
        .enumerate()
        .skip(list.scroll)
        .take(visible)
        .enumerate()
    {
        let row_y = y + 1 + offset as u16;
        let mark = if entry.enabled { "[x]" } else { "[ ]" };
        let mut style = if entry.enabled {
            Style::new().fg(theme::FG)
        } else {
            Style::new().fg(theme::DIM)
        };
        if running {
            style = style.add_modifier(Modifier::DIM);
        }
        if index == list.cursor && focused {
            style = style.bg(theme::SELECT_BG).fg(ratatui::style::Color::White);
        }
        let rect = sub(area, area.x + 1, row_y, area.width.saturating_sub(1), 1);
        frame.render_widget(
            Paragraph::new(Span::styled(
                pad_to(&format!("{mark} {}", entry.name), rect.width as usize),
                style,
            )),
            rect,
        );
        ctx.hit(rect, Action::ModRow(section, index));
    }
    if list.entries.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled("   (no .jar files)", dim())),
            sub(area, area.x, y + 1, area.width, 1),
        );
    }
    draw_button(
        frame,
        ctx,
        area,
        (area.x + 1, y + 1 + rows),
        "Reload",
        Variant::Default,
        Action::ModsReload(section),
    );
}

// ================================================================= modals
fn modal_block(title: &str, color: ratatui::style::Color) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Thick)
        .border_style(Style::new().fg(color))
        .title(Line::from(Span::styled(
            format!(" {title} "),
            Style::new().fg(color).bold(),
        )))
        .style(Style::new().bg(theme::SURFACE).fg(theme::FG))
}

fn draw_modal(frame: &mut Frame, area: Rect, modal: &mut Modal, cfg: &Config, ctx: &mut Ctx<'_>) {
    match modal {
        Modal::Help => draw_help(frame, area, ctx),
        Modal::Confirm(m) => draw_confirm(frame, area, m, ctx),
        Modal::ValueEdit(m) => draw_value_edit(frame, area, m, ctx),
        Modal::ServerEdit(m) => draw_server_edit(frame, area, m, ctx),
        Modal::Manage(m) => draw_manage(frame, area, m, cfg, ctx),
        Modal::CrashReport(m) => draw_crash(frame, area, m, ctx),
    }
}

fn button_row(
    frame: &mut Frame,
    ctx: &mut Ctx<'_>,
    inner: Rect,
    y: u16,
    buttons: &[(&str, Variant)],
    selected: Option<usize>,
) {
    let total: u16 = buttons
        .iter()
        .map(|(l, _)| width(l) + 3)
        .sum::<u16>()
        .saturating_sub(1);
    let mut x = inner.x + inner.width.saturating_sub(total) / 2;
    for (i, (label, variant)) in buttons.iter().enumerate() {
        let rect = sub(inner, x, y, width(label) + 2, 1);
        let mut style = button_style(*variant);
        if selected == Some(i) {
            style = style.add_modifier(Modifier::REVERSED | Modifier::UNDERLINED);
        }
        frame.render_widget(
            Paragraph::new(Span::styled(format!(" {label} "), style)),
            rect,
        );
        ctx.hit(rect, Action::ModalButton(i));
        x += width(label) + 3;
    }
}

fn draw_help(frame: &mut Frame, area: Rect, ctx: &mut Ctx<'_>) {
    let rows: [(&str, &str); 24] = [
        ("GLOBAL", ""),
        ("F1", "this help"),
        ("F2", "manage servers (add / edit / remove)"),
        ("Ctrl+N / Ctrl+P", "next / previous tab (Alt+←/→ too)"),
        ("Ctrl+T", "broadcast a command to every running server"),
        (
            "Ctrl+Q",
            "quit - stops servers first; press twice to force-kill",
        ),
        ("SERVER TAB", ""),
        ("F5 F6 F7", "start, stop, restart"),
        ("F8 / F9", "send /reload / force-kill (asks first)"),
        ("Ctrl+O", "open server folder in tmux, or copy its path"),
        ("Enter, Tab, ↑↓", "send, complete (companion mod), history"),
        (
            "Ctrl+F or F3",
            "search the log (Enter next, ↑↓ prev/next, Esc back)",
        ),
        ("F4", "cycle properties / mods / plugins"),
        ("Ctrl+E", "view the latest crash report"),
        ("PgUp PgDn", "scroll the log"),
        ("Ctrl+Home/End", "jump to the top / follow the tail"),
        ("Shift+←/→", "scroll the log sideways"),
        (
            "PROPERTIES",
            "↑↓←→ move, Enter edit/toggle, r reload, s save, Esc close",
        ),
        ("MODS/PLUGINS", "↑↓ move, Space toggle, r reload, Esc close"),
        ("PLAYIT TAB", ""),
        ("F5 F6 F7 F8", "start, stop, restart, status"),
        ("F9 / F10", "attach (live) / detach"),
        ("MOUSE", "click tabs, buttons, sections; wheel scrolls logs"),
        (
            "Shift+drag",
            "select log text in the terminal; Ctrl+Shift+C copies it",
        ),
    ];
    let w = 74.min(area.width);
    let h = (rows.len() as u16 + 4).min(area.height);
    let rect = centered(area, w, h);
    frame.render_widget(Clear, rect);
    let block = modal_block("Keys", theme::PRIMARY);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let key_w = 19usize;
    let lines: Vec<Line<'static>> = rows
        .iter()
        .map(|(k, d)| {
            if d.is_empty() {
                Line::from(Span::styled(
                    k.to_string(),
                    Style::new().fg(theme::ACCENT).bold(),
                ))
            } else if k.chars().all(|c| c.is_uppercase() || c == ' ' || c == '/') {
                Line::from(vec![
                    Span::styled(pad_to(k, key_w), Style::new().fg(theme::ACCENT).bold()),
                    Span::styled(d.to_string(), Style::new().fg(theme::FG)),
                ])
            } else {
                Line::from(vec![
                    Span::styled(
                        format!("  {}", pad_to(k, key_w - 2)),
                        Style::new().fg(theme::WARNING),
                    ),
                    Span::styled(d.to_string(), Style::new().fg(theme::FG)),
                ])
            }
        })
        .collect();
    frame.render_widget(
        Paragraph::new(lines),
        sub(
            inner,
            inner.x,
            inner.y,
            inner.width,
            inner.height.saturating_sub(1),
        ),
    );
    button_row(
        frame,
        ctx,
        inner,
        inner.bottom().saturating_sub(1),
        &[("Close", Variant::Primary)],
        None,
    );
}

fn draw_confirm(frame: &mut Frame, area: Rect, m: &ConfirmModal, ctx: &mut Ctx<'_>) {
    let lines = m.message.lines().count() as u16;
    let rect = centered(area, 54.min(area.width), (lines + 5).min(area.height));
    frame.render_widget(Clear, rect);
    let block = modal_block("Confirm", theme::ERROR);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    frame.render_widget(
        Paragraph::new(m.message.as_str()).wrap(Wrap { trim: true }),
        sub(
            inner,
            inner.x + 1,
            inner.y,
            inner.width.saturating_sub(2),
            inner.height.saturating_sub(2),
        ),
    );
    let selected = if m.yes_selected { 0 } else { 1 };
    button_row(
        frame,
        ctx,
        inner,
        inner.bottom().saturating_sub(1),
        &[
            (m.confirm_label.as_str(), Variant::Error),
            ("Cancel", Variant::Default),
        ],
        Some(selected),
    );
}

fn draw_value_edit(frame: &mut Frame, area: Rect, m: &ValueEditModal, ctx: &mut Ctx<'_>) {
    let rect = centered(area, 60.min(area.width), 7.min(area.height));
    frame.render_widget(Clear, rect);
    let block = modal_block(&m.label, theme::PRIMARY);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let input_rect = sub(
        inner,
        inner.x + 1,
        inner.y + 1,
        inner.width.saturating_sub(2),
        1,
    );
    draw_input(
        frame,
        ctx,
        input_rect,
        &m.input,
        true,
        Action::ModalField(0),
    );
    button_row(
        frame,
        ctx,
        inner,
        inner.bottom().saturating_sub(1),
        &[("Save", Variant::Primary), ("Cancel", Variant::Default)],
        None,
    );
}

fn draw_server_edit(frame: &mut Frame, area: Rect, m: &ServerEditModal, ctx: &mut Ctx<'_>) {
    let rect = centered(area, 70.min(area.width), 14.min(area.height));
    frame.render_widget(Clear, rect);
    let block = modal_block(m.title(), theme::PRIMARY);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let short = ["Name", "Command", "Directory", "Stop cmd", "Color", "Type"];
    let label_w = 11u16;
    for (i, field) in m.fields.iter().enumerate() {
        let y = inner.y + 1 + i as u16;
        let style = if m.focus == i {
            Style::new().fg(theme::ACCENT).bold()
        } else {
            dim()
        };
        frame.render_widget(
            Paragraph::new(Span::styled(format!(" {}", short[i]), style)),
            sub(inner, inner.x, y, label_w, 1),
        );
        let rect = sub(
            inner,
            inner.x + label_w,
            y,
            inner.width.saturating_sub(label_w + 1),
            1,
        );
        draw_input(frame, ctx, rect, field, m.focus == i, Action::ModalField(i));
    }
    let hint = format!("{} · {}", SERVER_FIELD_LABELS[1], SERVER_FIELD_LABELS[2]);
    frame.render_widget(
        Paragraph::new(Span::styled(format!(" {hint}"), dim())),
        sub(
            inner,
            inner.x,
            inner.y + 1 + m.fields.len() as u16,
            inner.width,
            1,
        ),
    );
    button_row(
        frame,
        ctx,
        inner,
        inner.bottom().saturating_sub(1),
        &[
            ("OK  (Ctrl+S)", Variant::Primary),
            ("Cancel", Variant::Default),
        ],
        None,
    );
}

fn draw_manage(frame: &mut Frame, area: Rect, m: &ManageModal, cfg: &Config, ctx: &mut Ctx<'_>) {
    let rows = cfg.servers.len().clamp(1, 10) as u16;
    let rect = centered(area, 76.min(area.width), (rows + 6).min(area.height));
    frame.render_widget(Clear, rect);
    let block = modal_block("Manage servers", theme::PRIMARY);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    frame.render_widget(
        Paragraph::new(Span::styled(
            " a add · e/Enter edit · d remove · Esc close",
            dim(),
        )),
        sub(inner, inner.x, inner.y, inner.width, 1),
    );
    let visible = rows as usize;
    let first = m.cursor.saturating_sub(visible.saturating_sub(1));
    for (offset, (index, entry)) in cfg
        .servers
        .iter()
        .enumerate()
        .skip(first)
        .take(visible)
        .enumerate()
    {
        let y = inner.y + 1 + offset as u16;
        let selected = index == m.cursor;
        let style = if selected {
            Style::new()
                .bg(theme::SELECT_BG)
                .fg(ratatui::style::Color::White)
        } else {
            Style::new().fg(theme::FG)
        };
        let color = entry
            .color
            .as_deref()
            .and_then(parse_hex_color)
            .unwrap_or(theme::FG);
        let rect = sub(inner, inner.x, y, inner.width, 1);
        let name_w = 14usize;
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" ● ", Style::new().fg(color)),
                Span::styled(
                    pad_to(&entry.name, name_w),
                    style.add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    pad_to(
                        &entry.cwd,
                        (inner.width as usize).saturating_sub(name_w + 4),
                    ),
                    style,
                ),
            ]))
            .style(style),
            rect,
        );
        ctx.hit(rect, Action::ModalRow(index));
    }
    if cfg.servers.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled(
                "  (no servers yet - press a to add one)",
                dim(),
            )),
            sub(inner, inner.x, inner.y + 1, inner.width, 1),
        );
    }
    button_row(
        frame,
        ctx,
        inner,
        inner.bottom().saturating_sub(1),
        &[
            ("Add", Variant::Success),
            ("Edit", Variant::Default),
            ("Remove", Variant::Error),
            ("Close", Variant::Primary),
        ],
        None,
    );
}

pub fn wrap_text(text: &str, columns: usize) -> Vec<String> {
    let columns = columns.max(1);
    let mut out = Vec::new();
    for raw in text.lines() {
        let raw = raw.replace('\t', "    ");
        if raw.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut used = 0;
        for c in raw.chars() {
            let w = UnicodeWidthChar::width(c).unwrap_or(0);
            if used + w > columns {
                out.push(std::mem::take(&mut current));
                used = 0;
            }
            current.push(c);
            used += w;
        }
        out.push(current);
    }
    out
}

fn draw_crash(frame: &mut Frame, area: Rect, m: &mut CrashModal, ctx: &mut Ctx<'_>) {
    let rect = Rect::new(
        area.x + 1,
        area.y + 1,
        area.width.saturating_sub(2),
        area.height.saturating_sub(2),
    );
    frame.render_widget(Clear, rect);
    let block = modal_block(&format!("Crash report: {}", m.title), theme::ERROR);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let text_rect = sub(
        inner,
        inner.x + 1,
        inner.y,
        inner.width.saturating_sub(2),
        inner.height.saturating_sub(2),
    );
    let wrapped = wrap_text(&m.text, text_rect.width as usize);
    m.viewport_h = text_rect.height as usize;
    m.max_scroll = wrapped.len().saturating_sub(m.viewport_h);
    m.scroll = m.scroll.min(m.max_scroll);
    let shown: Vec<Line<'static>> = wrapped
        .into_iter()
        .skip(m.scroll)
        .take(m.viewport_h)
        .map(Line::from)
        .collect();
    frame.render_widget(Paragraph::new(shown), text_rect);
    ctx.wheel.push((rect, WheelTarget::CrashText));
    let hint = format!(
        "↑/↓ PgUp/PgDn scroll · {}/{}",
        m.scroll + 1,
        m.max_scroll + 1
    );
    frame.render_widget(
        Paragraph::new(Span::styled(hint, dim())),
        sub(
            inner,
            inner.x + 1,
            inner.bottom().saturating_sub(1),
            inner.width.saturating_sub(12),
            1,
        ),
    );
    let close = sub(
        inner,
        inner.right().saturating_sub(9),
        inner.bottom().saturating_sub(1),
        8,
        1,
    );
    frame.render_widget(
        Paragraph::new(Span::styled(" Close ", button_style(Variant::Primary))),
        close,
    );
    ctx.hit(close, Action::ModalButton(0));
}
