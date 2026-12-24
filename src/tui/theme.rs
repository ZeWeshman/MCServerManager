//! Colours - Textual's stock dark theme, so the Rust TUI reads like the
//! Python one. Truecolor everywhere (Termux, tmux with Tc, modern terminals).

use ratatui::style::{Color, Modifier, Style};

/// Screen background (`$background`).
pub const BG: Color = Color::Rgb(18, 18, 18);
/// Dialog background (`$surface`).
pub const SURFACE: Color = Color::Rgb(30, 30, 30);
/// Header/footer/toast background (`$panel`).
pub const PANEL: Color = Color::Rgb(36, 41, 47);
/// Section titles and similar slightly-raised strips (`$boost`).
pub const BOOST: Color = Color::Rgb(40, 40, 40);
pub const FG: Color = Color::Rgb(224, 224, 224);
pub const DIM: Color = Color::Rgb(140, 140, 140);
/// Faint outline, like `border: round $panel` on a dark background.
pub const BORDER: Color = Color::Rgb(56, 64, 72);
pub const INPUT_BG: Color = Color::Rgb(34, 34, 34);
pub const INPUT_FOCUS_BG: Color = Color::Rgb(44, 48, 58);
pub const PRIMARY: Color = Color::Rgb(1, 120, 212);
pub const ACCENT: Color = Color::Rgb(255, 166, 43);
pub const SUCCESS: Color = Color::Rgb(78, 191, 113);
pub const WARNING: Color = Color::Rgb(255, 166, 43);
pub const ERROR: Color = Color::Rgb(186, 60, 91);
/// Highlighted row/cell (`$block-cursor`).
pub const SELECT_BG: Color = PRIMARY;
pub const MATCH_BG: Color = Color::Rgb(70, 62, 20);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Variant {
    Default,
    Success,
    Warning,
    Error,
    Primary,
}

pub fn button_style(variant: Variant) -> Style {
    let (bg, fg) = match variant {
        Variant::Default => (Color::Rgb(58, 58, 58), FG),
        Variant::Success => (SUCCESS, Color::Black),
        Variant::Warning => (WARNING, Color::Black),
        Variant::Error => (ERROR, Color::White),
        Variant::Primary => (PRIMARY, Color::White),
    };
    Style::new().bg(bg).fg(fg).add_modifier(Modifier::BOLD)
}

pub fn input_style(focused: bool) -> Style {
    Style::new()
        .bg(if focused { INPUT_FOCUS_BG } else { INPUT_BG })
        .fg(FG)
}

pub fn dim() -> Style {
    Style::new().fg(DIM)
}

/// `#RRGGBB` (what the config uses for server colours) to a colour.
pub fn parse_hex_color(text: &str) -> Option<Color> {
    let hex = text.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let value = u32::from_str_radix(hex, 16).ok()?;
    Some(Color::Rgb(
        (value >> 16) as u8,
        (value >> 8) as u8,
        value as u8,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_config_colours() {
        assert_eq!(
            parse_hex_color("#57C15A"),
            Some(Color::Rgb(0x57, 0xC1, 0x5A))
        );
        assert_eq!(parse_hex_color("57C15A"), None);
        assert_eq!(parse_hex_color("#12"), None);
        assert_eq!(parse_hex_color("#GGGGGG"), None);
    }
}
