//! The colours, for terminals that can show many or few of them.

use std::env;

use ratatui::style::{Color, Modifier, Style};
use recorder_core::diff::LineKind;

use super::paint::Token;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd)]
pub enum Depth {
    /// Everything can be read without colours as well.
    None,
    /// The colours of the terminal itself.
    Few,
    /// 256 colours.
    Many,
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub depth: Depth,
    /// Whether the terminal has a light background.
    pub light: bool,
}

/// For a dark and for a light background, and for a terminal with few colours.
struct Shade(u32, u32, Color);

const TEXT: Shade = Shade(0xc0caf5, 0x343b58, Color::Reset);
const DIM: Shade = Shade(0x848cb5, 0x5a6385, Color::Reset);
const BLUE: Shade = Shade(0x7aa2f7, 0x2a62c9, Color::Blue);
const CYAN: Shade = Shade(0x7dcfff, 0x00688b, Color::Cyan);
const GREEN: Shade = Shade(0x9ece6a, 0x48691f, Color::Green);
const RED: Shade = Shade(0xf7768e, 0xb42a45, Color::Red);
const YELLOW: Shade = Shade(0xe0af68, 0x86600f, Color::Yellow);
const ORANGE: Shade = Shade(0xff9e64, 0xa34e08, Color::Yellow);
const PURPLE: Shade = Shade(0xbb9af7, 0x7a3fd0, Color::Magenta);
const BORDER: Shade = Shade(0x4a5178, 0xa3abc9, Color::Reset);
const SELECTED: Shade = Shade(0x283457, 0xcfddf8, Color::Reset);
const BUTTON: Shade = Shade(0x292e42, 0xdde2f0, Color::Reset);
const ON_BLUE: Shade = Shade(0x11131c, 0xffffff, Color::Black);
const ADDED: Shade = Shade(0x1c3329, 0xe0f2dc, Color::Reset);
const ADDED_PART: Shade = Shade(0x2f5c42, 0xb2dfae, Color::Reset);
const REMOVED: Shade = Shade(0x3b2230, 0xfbe4e6, Color::Reset);
const REMOVED_PART: Shade = Shade(0x6e3145, 0xf3b9c1, Color::Reset);

impl Theme {
    /// What the terminal says about itself.
    pub fn of_terminal() -> Self {
        Self::from(|name| env::var(name).ok())
    }

    fn from(get: impl Fn(&str) -> Option<String>) -> Self {
        let get = |name| get(name).unwrap_or_default();
        let term = get("TERM");
        let depth = if !get("NO_COLOR").is_empty() {
            Depth::None
        } else if ["truecolor", "24bit"].contains(&get("COLORTERM").as_str())
            || term.ends_with("-direct")
        {
            Depth::All
        } else if term.contains("256color") {
            Depth::Many
        } else {
            Depth::Few
        };
        // Some terminals name their background as one of the 16 colours.
        let named = get("COLORFGBG");
        let light = match get("RECORDER_THEME").as_str() {
            "light" => true,
            "dark" => false,
            _ => matches!(named.rsplit(';').next(), Some("7" | "15")),
        };
        Self { depth, light }
    }

    fn colour(self, shade: &Shade) -> Color {
        let value = if self.light { shade.1 } else { shade.0 };
        let [_, red, green, blue] = value.to_be_bytes();
        match self.depth {
            Depth::None => Color::Reset,
            Depth::Few => shade.2,
            Depth::Many => Color::Indexed(nearest([red, green, blue])),
            Depth::All => Color::Rgb(red, green, blue),
        }
    }

    fn text(self, shade: &Shade) -> Style {
        match self.colour(shade) {
            Color::Reset => Style::new(),
            colour => Style::new().fg(colour),
        }
    }

    /// Always with a colour for the text, because the one of the terminal may not
    /// be readable on it.
    fn on(self, text: &Shade, ground: &Shade) -> Style {
        self.text(text).bg(self.colour(ground))
    }

    /// Whether there are enough colours for backgrounds.
    pub fn is_rich(self) -> bool {
        self.depth >= Depth::Many
    }

    /// Whether code gets colours.
    pub fn has_tokens(self) -> bool {
        self.depth != Depth::None
    }

    pub fn dim(self) -> Style {
        match self.depth {
            Depth::None => Style::new(),
            Depth::Few => Style::new().add_modifier(Modifier::DIM),
            _ => self.text(&DIM),
        }
    }

    pub fn accent(self) -> Style {
        self.text(&BLUE)
    }

    pub fn good(self) -> Style {
        self.text(&GREEN)
    }

    pub fn bad(self) -> Style {
        self.text(&RED)
    }

    pub fn warning(self) -> Style {
        self.text(&YELLOW)
    }

    pub fn border(self, active: bool) -> Style {
        match (active, self.depth) {
            (true, Depth::None) => Style::new().add_modifier(Modifier::BOLD),
            (true, _) => self.accent(),
            (false, Depth::Few) => self.dim(),
            (false, _) => self.text(&BORDER),
        }
    }

    pub fn scrollbar(self) -> Style {
        self.text(&CYAN)
    }

    /// Goes over a row that has its own colours.
    pub fn selected(self) -> Style {
        if self.is_rich() {
            Style::new().bg(self.colour(&SELECTED))
        } else {
            Style::new().add_modifier(Modifier::REVERSED)
        }
    }

    pub fn plain(self) -> Style {
        self.text(&TEXT)
    }

    /// The button that Enter presses, or the open tab.
    pub fn active_button(self) -> Style {
        let style = match self.depth {
            Depth::None => Style::new().add_modifier(Modifier::REVERSED),
            _ => self.on(&ON_BLUE, &BLUE),
        };
        style.add_modifier(Modifier::BOLD)
    }

    /// The same if it destroys something.
    pub fn active_danger(self) -> Style {
        let style = match self.depth {
            Depth::None => Style::new().add_modifier(Modifier::REVERSED),
            _ => self.on(&ON_BLUE, &RED),
        };
        style.add_modifier(Modifier::BOLD)
    }

    pub fn button(self) -> Style {
        if self.is_rich() {
            self.on(&TEXT, &BUTTON)
        } else {
            Style::new().add_modifier(Modifier::REVERSED)
        }
    }

    pub fn danger(self) -> Style {
        if self.is_rich() {
            self.on(&RED, &BUTTON)
        } else {
            self.button()
        }
    }

    pub fn badge(self) -> Style {
        if self.is_rich() {
            self.on(&BLUE, &BUTTON).add_modifier(Modifier::BOLD)
        } else {
            self.accent().add_modifier(Modifier::BOLD)
        }
    }

    /// The dark or light green and red among the 256 colours. The closest ones to
    /// ours are both grey.
    fn many(self, kind: LineKind) -> Color {
        Color::Indexed(match (kind, self.light) {
            (LineKind::Removed, false) => 52,
            (LineKind::Removed, true) => 224,
            (_, false) => 22,
            (_, true) => 194,
        })
    }

    /// A line of a diff, and its sign.
    pub fn line(self, kind: LineKind) -> [Style; 2] {
        let (sign, ground) = match kind {
            LineKind::Same => return [self.plain(), self.dim()],
            LineKind::Added => (&GREEN, &ADDED),
            LineKind::Removed => (&RED, &REMOVED),
        };
        match self.depth {
            Depth::All => [self.on(&TEXT, ground), self.on(sign, ground)],
            // These are too strong for whole lines.
            Depth::Many => [self.plain(), self.text(sign).bg(self.many(kind))],
            _ => [self.text(sign); 2],
        }
    }

    /// The part of a line that is different.
    pub fn changed(self, kind: LineKind) -> Style {
        match (kind, self.depth) {
            (LineKind::Added, Depth::All) => Style::new().bg(self.colour(&ADDED_PART)),
            (LineKind::Removed, Depth::All) => Style::new().bg(self.colour(&REMOVED_PART)),
            (_, Depth::Many) => Style::new().bg(self.many(kind)),
            _ => Style::new().add_modifier(Modifier::BOLD),
        }
    }

    /// Goes over the style of the line. With few colours, those of a changed line
    /// say that it has changed.
    pub fn token(self, token: Token, kind: LineKind) -> Style {
        if self.depth == Depth::None || (!self.is_rich() && kind != LineKind::Same) {
            return Style::new();
        }
        match token {
            Token::Text => Style::new(),
            Token::Comment => self.dim().add_modifier(Modifier::ITALIC),
            Token::Keyword => self.text(&PURPLE),
            Token::Type | Token::Link => self.text(&CYAN),
            Token::Function => self.text(&BLUE),
            Token::String => self.text(&GREEN),
            Token::Escape | Token::Operator => self.text(&CYAN),
            Token::Constant => self.text(&ORANGE),
            Token::Property => self.text(&RED),
            Token::Parameter => self.text(&YELLOW),
            Token::Punctuation => self.dim(),
            Token::Heading => self.accent().add_modifier(Modifier::BOLD),
            Token::Strong => Style::new().add_modifier(Modifier::BOLD),
        }
    }
}

/// The closest of the 256 colours, without the first 16, which every terminal
/// chooses for itself.
fn nearest(wanted: [u8; 3]) -> u8 {
    let level = |step: u8| if step == 0 { 0 } else { 55 + 40 * step };
    let distance = |index: &u8| -> u32 {
        let colour = match index - 16 {
            cube @ 0..216 => [cube / 36, cube / 6 % 6, cube % 6].map(level),
            grey => [8 + 10 * (grey - 216); 3],
        };
        let parts = colour.iter().zip(wanted);
        parts.map(|(a, b)| u32::from(a.abs_diff(b)).pow(2)).sum()
    };
    (16..=255).min_by_key(distance).unwrap_or(16)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme(variables: &[(&str, &str)]) -> (Depth, bool) {
        let get = |name: &str| {
            let found = variables.iter().find(|(other, _)| *other == name);
            found.map(|(_, value)| (*value).to_owned())
        };
        let theme = Theme::from(get);
        (theme.depth, theme.light)
    }

    #[test]
    fn the_terminal_decides_on_the_colours() {
        let xterm = ("TERM", "xterm-256color");
        assert_eq!(theme(&[("TERM", "linux")]), (Depth::Few, false));
        assert_eq!(theme(&[xterm]), (Depth::Many, false));
        let full = ("COLORTERM", "truecolor");
        assert_eq!(theme(&[xterm, full]), (Depth::All, false));
        assert_eq!(theme(&[full, ("NO_COLOR", "1")]), (Depth::None, false));
        assert_eq!(theme(&[full, ("NO_COLOR", "")]), (Depth::All, false));
        let light = ("COLORFGBG", "0;default;15");
        assert_eq!(theme(&[full, light]), (Depth::All, true));
        assert!(!theme(&[light, ("RECORDER_THEME", "dark")]).1);
        assert!(theme(&[("RECORDER_THEME", "light")]).1);
    }

    #[test]
    fn colours_are_replaced_by_similar_ones() {
        assert_eq!(nearest([0, 0, 0]), 16);
        assert_eq!(nearest([255, 255, 255]), 231);
        assert_eq!(nearest([0x7a, 0xa2, 0xf7]), 111);
        assert_eq!(nearest([0x28, 0x28, 0x28]), 235);
    }

    /// The contrast between two colours, from 1 to 21, as defined by the WCAG.
    fn contrast(a: u32, b: u32) -> f64 {
        let light = |colour: u32| {
            let [_, red, green, blue] = colour.to_be_bytes();
            let part = |value: u8| {
                let value = f64::from(value) / 255.0;
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * part(red) + 0.7152 * part(green) + 0.0722 * part(blue)
        };
        let (a, b) = (light(a), light(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn everything_can_be_read_on_its_background() {
        let texts = [TEXT, DIM, BLUE, CYAN, GREEN, RED, YELLOW, ORANGE, PURPLE];
        for text in &texts {
            for ground in [&SELECTED, &BUTTON, &ADDED, &REMOVED] {
                assert!(
                    contrast(text.0, ground.0) > 3.0,
                    "{:x} {:x}",
                    text.0,
                    ground.0
                );
                assert!(
                    contrast(text.1, ground.1) > 4.0,
                    "{:x} {:x}",
                    text.1,
                    ground.1
                );
            }
            assert!(contrast(text.0, 0x1a1b26) > 4.5, "{:x}", text.0);
            assert!(contrast(text.1, 0xffffff) > 4.5, "{:x}", text.1);
        }
        for ground in [&BLUE, &RED] {
            assert!(contrast(ON_BLUE.0, ground.0) > 4.5);
            assert!(contrast(ON_BLUE.1, ground.1) > 4.5);
        }
    }
}
