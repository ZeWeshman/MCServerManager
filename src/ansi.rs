//! ANSI SGR escape sequences to plain styled spans - no UI toolkit in sight,
//! so the terminal front-end (ratatui) and the graphical one (egui) both
//! convert from the same parse. Everything that isn't a colour/attribute
//! (cursor movement, OSC titles...) is dropped, which is what you want for a
//! scrollback log.

use unicode_width::UnicodeWidthChar;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnsiColor {
    /// The 16 standard colours: 0-7 normal, 8-15 bright.
    Basic(u8),
    /// The 256-colour palette (`38;5;n`).
    Indexed(u8),
    Rgb(u8, u8, u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AnsiStyle {
    pub fg: Option<AnsiColor>,
    pub bg: Option<AnsiColor>,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub reverse: bool,
    pub strike: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnsiSpan {
    pub text: String,
    pub style: AnsiStyle,
}

/// Parse one line (no trailing newline) into styled spans.
pub fn parse(input: &str) -> Vec<AnsiSpan> {
    let mut spans: Vec<AnsiSpan> = Vec::new();
    let mut style = AnsiStyle::default();
    let mut buf = String::new();
    let mut col = 0usize;

    let flush = |buf: &mut String, spans: &mut Vec<AnsiSpan>, style: AnsiStyle| {
        if !buf.is_empty() {
            spans.push(AnsiSpan {
                text: std::mem::take(buf),
                style,
            });
        }
    };

    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    let mut params = String::new();
                    let mut final_byte = None;
                    for next in chars.by_ref() {
                        if ('\x40'..='\x7e').contains(&next) {
                            final_byte = Some(next);
                            break;
                        }
                        params.push(next);
                    }
                    if final_byte == Some('m') {
                        flush(&mut buf, &mut spans, style);
                        style = apply_sgr(style, &params);
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(next) = chars.next() {
                        if next == '\x07' {
                            break;
                        }
                        if next == '\x1b' {
                            if chars.peek() == Some(&'\\') {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            },
            '\t' => {
                let n = 8 - (col % 8);
                buf.extend(std::iter::repeat_n(' ', n));
                col += n;
            }
            c if c.is_control() => {}
            c => {
                buf.push(c);
                col += UnicodeWidthChar::width(c).unwrap_or(0);
            }
        }
    }
    flush(&mut buf, &mut spans, style);
    spans
}

/// The text of a parsed line with all styling removed (what searches match on).
pub fn plain_text(spans: &[AnsiSpan]) -> String {
    spans.iter().map(|s| s.text.as_str()).collect()
}

fn apply_sgr(mut style: AnsiStyle, params: &str) -> AnsiStyle {
    let codes: Vec<u32> = if params.is_empty() {
        vec![0]
    } else {
        params
            .split([';', ':'])
            .map(|p| p.parse().unwrap_or(0))
            .collect()
    };
    let mut i = 0;
    while i < codes.len() {
        match codes[i] {
            0 => style = AnsiStyle::default(),
            1 => style.bold = true,
            2 => style.dim = true,
            3 => style.italic = true,
            4 => style.underline = true,
            7 => style.reverse = true,
            9 => style.strike = true,
            22 => {
                style.bold = false;
                style.dim = false;
            }
            23 => style.italic = false,
            24 => style.underline = false,
            27 => style.reverse = false,
            29 => style.strike = false,
            n @ 30..=37 => style.fg = Some(AnsiColor::Basic((n - 30) as u8)),
            n @ 90..=97 => style.fg = Some(AnsiColor::Basic((n - 90 + 8) as u8)),
            n @ 40..=47 => style.bg = Some(AnsiColor::Basic((n - 40) as u8)),
            n @ 100..=107 => style.bg = Some(AnsiColor::Basic((n - 100 + 8) as u8)),
            39 => style.fg = None,
            49 => style.bg = None,
            n @ (38 | 48) => {
                let (color, used) = extended_color(&codes[i + 1..]);
                if let Some(color) = color {
                    if n == 38 {
                        style.fg = Some(color);
                    } else {
                        style.bg = Some(color);
                    }
                }
                i += used;
            }
            _ => {}
        }
        i += 1;
    }
    style
}

/// Parses what follows a `38`/`48`: `5;n` (256-colour) or `2;r;g;b`.
/// Returns the colour and how many parameters it consumed.
fn extended_color(rest: &[u32]) -> (Option<AnsiColor>, usize) {
    match rest {
        [5, n, ..] => (Some(AnsiColor::Indexed((*n).min(255) as u8)), 2),
        [2, r, g, b, ..] => (
            Some(AnsiColor::Rgb(
                (*r).min(255) as u8,
                (*g).min(255) as u8,
                (*b).min(255) as u8,
            )),
            4,
        ),
        [5] => (None, 1),
        _ => (None, rest.len()),
    }
}

/// The classic xterm 256-colour palette as RGB, for toolkits that have no
/// notion of "terminal colour 208". `Basic`/low `Indexed` colours use the
/// common VS Code terminal palette.
pub fn palette_rgb(index: u8) -> (u8, u8, u8) {
    const BASIC: [(u8, u8, u8); 16] = [
        (0, 0, 0),
        (205, 49, 49),
        (13, 188, 121),
        (229, 229, 16),
        (36, 114, 200),
        (188, 63, 188),
        (17, 168, 205),
        (229, 229, 229),
        (102, 102, 102),
        (241, 76, 76),
        (35, 209, 139),
        (245, 245, 67),
        (59, 142, 234),
        (214, 112, 214),
        (41, 184, 219),
        (255, 255, 255),
    ];
    match index {
        0..=15 => BASIC[index as usize],
        16..=231 => {
            let n = index - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            (level(n / 36), level((n / 6) % 6), level(n % 6))
        }
        232..=255 => {
            let v = 8 + (index - 232) * 10;
            (v, v, v)
        }
    }
}

impl AnsiColor {
    pub fn rgb(self) -> (u8, u8, u8) {
        match self {
            AnsiColor::Basic(i) | AnsiColor::Indexed(i) => palette_rgb(i),
            AnsiColor::Rgb(r, g, b) => (r, g, b),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_has_no_escapes() {
        let spans = parse("\x1b[31mERROR\x1b[0m at net\x1b[2K\x1b]0;title\x07!");
        assert_eq!(plain_text(&spans), "ERROR at net!");
    }

    #[test]
    fn colours_and_attributes_become_styles() {
        let spans = parse("\x1b[1;32mok\x1b[0m \x1b[38;5;208mfn\x1b[48;2;1;2;3m!\x1b[39m?");
        assert_eq!(spans[0].style.fg, Some(AnsiColor::Basic(2)));
        assert!(spans[0].style.bold);
        assert_eq!(spans[1].style, AnsiStyle::default());
        assert_eq!(spans[2].style.fg, Some(AnsiColor::Indexed(208)));
        assert_eq!(spans[3].style.bg, Some(AnsiColor::Rgb(1, 2, 3)));
        assert_eq!(spans[4].style.fg, None, "39 resets only the foreground");
        assert_eq!(spans[4].style.bg, Some(AnsiColor::Rgb(1, 2, 3)));
    }

    #[test]
    fn bright_colours_map_to_the_upper_half_of_the_basic_palette() {
        assert_eq!(parse("\x1b[91mx")[0].style.fg, Some(AnsiColor::Basic(9)));
        assert_eq!(parse("\x1b[102mx")[0].style.bg, Some(AnsiColor::Basic(10)));
    }

    #[test]
    fn tabs_stop_at_multiples_of_eight_and_carriage_returns_vanish() {
        assert_eq!(plain_text(&parse("ab\tc")), "ab      c");
        assert_eq!(plain_text(&parse("a\rb")), "ab");
    }

    #[test]
    fn truncated_escape_does_not_panic() {
        assert_eq!(plain_text(&parse("x\x1b[3")), "x");
        assert_eq!(plain_text(&parse("x\x1b")), "x");
        assert_eq!(plain_text(&parse("")), "");
    }

    #[test]
    fn the_256_colour_palette_matches_xterm() {
        assert_eq!(palette_rgb(16), (0, 0, 0));
        assert_eq!(palette_rgb(196), (255, 0, 0));
        assert_eq!(palette_rgb(231), (255, 255, 255));
        assert_eq!(palette_rgb(232), (8, 8, 8));
        assert_eq!(palette_rgb(255), (238, 238, 238));
        assert_eq!(AnsiColor::Rgb(1, 2, 3).rgb(), (1, 2, 3));
    }
}
