//! ANSI to ratatui styles: a thin converter over the toolkit-neutral
//! [`crate::ansi`] parser (which the graphical front-end shares).

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::ansi::{self, AnsiColor, AnsiStyle};

pub fn parse_ansi_line(input: &str) -> Line<'static> {
    Line::from(
        ansi::parse(input)
            .into_iter()
            .map(|span| Span::styled(span.text, to_style(span.style)))
            .collect::<Vec<_>>(),
    )
}

/// The text of a line with all styling removed (what searches match on).
pub fn plain_text(line: &Line<'_>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

fn to_style(style: AnsiStyle) -> Style {
    let mut out = Style {
        fg: style.fg.map(to_color),
        bg: style.bg.map(to_color),
        ..Style::default()
    };
    for (on, modifier) in [
        (style.bold, Modifier::BOLD),
        (style.dim, Modifier::DIM),
        (style.italic, Modifier::ITALIC),
        (style.underline, Modifier::UNDERLINED),
        (style.reverse, Modifier::REVERSED),
        (style.strike, Modifier::CROSSED_OUT),
    ] {
        if on {
            out = out.add_modifier(modifier);
        }
    }
    out
}

fn to_color(color: AnsiColor) -> Color {
    match color {
        AnsiColor::Basic(i) => match i {
            0 => Color::Black,
            1 => Color::Red,
            2 => Color::Green,
            3 => Color::Yellow,
            4 => Color::Blue,
            5 => Color::Magenta,
            6 => Color::Cyan,
            7 => Color::Gray,
            8 => Color::DarkGray,
            9 => Color::LightRed,
            10 => Color::LightGreen,
            11 => Color::LightYellow,
            12 => Color::LightBlue,
            13 => Color::LightMagenta,
            14 => Color::LightCyan,
            _ => Color::White,
        },
        AnsiColor::Indexed(n) => Color::Indexed(n),
        AnsiColor::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_has_no_escapes_and_tabs_expand() {
        let line =
            parse_ansi_line("\x1b[31mERROR\x1b[0m\tat net.minecraft\x1b[2K\x1b]0;title\x07!");
        assert_eq!(
            plain_text(&line),
            "ERROR   \tat net.minecraft!".replace('\t', "")
        );
    }

    #[test]
    fn colours_and_attributes_become_ratatui_styles() {
        let line =
            parse_ansi_line("\x1b[1;32mok\x1b[0m \x1b[38;5;208mfn\x1b[48;2;1;2;3m!\x1b[39m?");
        let spans = &line.spans;
        assert_eq!(spans[0].style.fg, Some(Color::Green));
        assert!(spans[0].style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(spans[1].style, Style::default());
        assert_eq!(spans[2].style.fg, Some(Color::Indexed(208)));
        assert_eq!(spans[3].style.bg, Some(Color::Rgb(1, 2, 3)));
        assert_eq!(spans[4].style.fg, None);
        assert_eq!(spans[4].style.bg, Some(Color::Rgb(1, 2, 3)));
    }
}
