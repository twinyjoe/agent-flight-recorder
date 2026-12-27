//! Fits texts into the room that there is.

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::report::number;

/// Says how far the user has scrolled, if not everything fits.
pub fn place(first: usize, height: usize, all: usize) -> Option<String> {
    let last = all.min(first + height);
    let [first, last, count] = [first + 1, last, all].map(|value| number(value as u64));
    (all > height).then(|| format!("{first}-{last} of {count}"))
}

pub fn plain<'t>(lines: Vec<String>) -> Paragraph<'t> {
    Paragraph::new(lines.into_iter().map(Line::from).collect::<Vec<_>>())
}

pub fn width(text: &str) -> usize {
    Span::raw(text).width()
}

/// The parts of a text that may be separated, with their widths.
fn parts(span: &Span) -> Vec<(String, usize)> {
    let parts = span.styled_graphemes(Style::new());
    parts
        .map(|part| (part.symbol.to_owned(), width(part.symbol)))
        .collect()
}

/// Cuts the end of a text that is too wide.
pub fn keep_start(text: &str, room: usize) -> String {
    if width(text) <= room {
        return text.to_owned();
    }
    let mut left = room.saturating_sub(1);
    let parts = parts(&Span::raw(text)).into_iter();
    let kept = parts.map_while(|(part, width)| {
        left = left.checked_sub(width)?;
        Some(part)
    });
    kept.chain(["…".to_owned()]).collect()
}

/// Cuts the beginning of a text that is too wide.
pub fn keep_end(text: &str, room: usize) -> String {
    if width(text) <= room {
        return text.to_owned();
    }
    let mut left = room.saturating_sub(1);
    let parts = parts(&Span::raw(text)).into_iter().rev();
    let kept = parts.map_while(|(part, width)| {
        left = left.checked_sub(width)?;
        Some(part)
    });
    let mut kept: Vec<String> = kept.chain(["…".to_owned()]).collect();
    kept.reverse();
    kept.concat()
}

/// Breaks a text into lines at its spaces, and within words that are too long.
pub fn wrap(text: &str, room: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    let mut used = 0;
    for word in text.split(' ') {
        let mut wide = width(word);
        if used > 0 && used + 1 + wide > room {
            lines.push(String::new());
            used = 0;
        }
        let mut parts = parts(&Span::raw(word));
        if used > 0 {
            parts.insert(0, (" ".into(), 1));
            wide += 1;
        }
        let breaks = wide > room;
        for (part, width) in parts {
            if breaks && used + width > room {
                lines.push(String::new());
                used = 0;
            }
            if let Some(line) = lines.last_mut() {
                line.push_str(&part);
            }
            used += width;
        }
    }
    lines
}
