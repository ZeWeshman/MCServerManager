//! Colours and small conversions between the toolkit-neutral types and egui.

use eframe::egui::Color32;

use crate::ansi::AnsiColor;

/// Log background, same as the Python GUI's `#1e1e1e`.
pub const LOG_BG: Color32 = Color32::from_rgb(0x1e, 0x1e, 0x1e);
pub const MUTED: Color32 = Color32::from_rgb(0xAA, 0xAA, 0xAA);
pub const OK: Color32 = Color32::from_rgb(0x57, 0xC1, 0x5A);
pub const WARN: Color32 = Color32::from_rgb(0xE8, 0xC2, 0x4A);
pub const ERROR: Color32 = Color32::from_rgb(0xE0, 0x55, 0x61);
pub const MATCH_BG: Color32 = Color32::from_rgb(0x4a, 0x42, 0x14);

pub fn ansi(color: AnsiColor) -> Color32 {
    let (r, g, b) = color.rgb();
    Color32::from_rgb(r, g, b)
}

/// `#RRGGBB` (what the config uses for server colours).
pub fn parse_hex(text: &str) -> Option<Color32> {
    let hex = text.trim().strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let value = u32::from_str_radix(hex, 16).ok()?;
    Some(Color32::from_rgb(
        (value >> 16) as u8,
        (value >> 8) as u8,
        value as u8,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_colours_parse_or_are_rejected() {
        assert_eq!(parse_hex("#57C15A"), Some(OK));
        assert_eq!(parse_hex(" #E05561 "), Some(ERROR));
        assert_eq!(parse_hex("57C15A"), None);
        assert_eq!(parse_hex("#12"), None);
        assert_eq!(parse_hex("#ZZZZZZ"), None);
    }
}
