//! What is on the screen, and what the keys do. Knows nothing about terminals or
//! files, so that tests can draw into memory.

use std::collections::HashMap;
use std::ops::Range;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use recorder_core::changes::Kind;
use recorder_core::diff::LineKind;

use super::detail::{self, Detail, Done, Wanted};
use super::{Answer, Subject};
use crate::commands::duration;
use crate::report::{self, Label, letter, number};

/// A smaller window cannot show the question.
pub const WIDTH_MIN: u16 = 64;
pub const HEIGHT_MIN: u16 = 14;
/// From here on, the list and the diff are next to each other.
const WIDTH_BOTH: u16 = 100;
/// Columns that Left and Right move by.
const STEP: usize = 10;
/// Longer than both words.
const TYPED_MAX: usize = 20;

pub struct View<'a> {
    subject: &'a Subject<'a>,
    colours: bool,
    selected: usize,
    /// The first row in the window.
    first: usize,
    /// Whether the user has opened the selected row, so that the keys move there.
    opened: bool,
    /// With the row that it belongs to, which may not be the selected one.
    detail: Option<(usize, Detail)>,
    /// The first line and column of the detail in the window.
    top: usize,
    left: usize,
    /// The rows that were read, and their lines if they have any.
    counts: HashMap<usize, Option<(usize, usize)>>,
    question: Option<Question>,

    // Known since the last drawing.
    list_height: usize,
    detail_height: usize,
    /// Whether some line in the window goes on to the right.
    more_right: bool,
    too_small: bool,
}

struct Question {
    answer: Answer,
    word: &'static str,
    typed: String,
    /// Whether the last answer was something else.
    wrong: bool,
}

impl<'a> View<'a> {
    pub fn new(subject: &'a Subject<'a>, colours: bool) -> Self {
        Self {
            subject,
            colours,
            selected: 0,
            first: 0,
            opened: false,
            detail: None,
            top: 0,
            left: 0,
            counts: HashMap::new(),
            question: None,
            list_height: 0,
            detail_height: 0,
            more_right: false,
            too_small: false,
        }
    }

    pub fn wanted(&self) -> Wanted {
        Wanted {
            detail: self.is_opening().then_some(self.selected),
            visible: self.visible(),
        }
    }

    /// Whether the selected row's detail is not there yet.
    pub fn is_opening(&self) -> bool {
        !self.subject.rows.is_empty() && self.shown_detail().is_none()
    }

    pub fn is_reading(&self) -> bool {
        self.is_opening() || self.visible().any(|row| !self.counts.contains_key(&row))
    }

    pub fn receive(&mut self, Done { row, detail }: Done) {
        self.counts.insert(row, detail.counts);
        if row == self.selected {
            self.detail = Some((row, detail));
        }
    }

    fn shown_detail(&self) -> Option<&Detail> {
        let (row, detail) = self.detail.as_ref()?;
        (*row == self.selected).then_some(detail)
    }

    fn visible(&self) -> Range<usize> {
        let end = self.subject.rows.len().min(self.first + self.list_height);
        self.first.min(end)..end
    }

    /// Returns what the user decided, if that is what the key does.
    pub fn key(&mut self, key: KeyEvent) -> Option<Answer> {
        // Shift is part of the character.
        let plain = key.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        if key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL {
            return Some(Answer::Later);
        }
        if !plain {
            return None;
        }
        if self.too_small {
            // Nothing else can be seen.
            return (key.code == KeyCode::Char('q')).then_some(Answer::Later);
        }
        if self.question.is_some() {
            return self.key_in_question(key.code);
        }
        let page = |height: usize| height.saturating_sub(1).max(1);
        let (list_page, detail_page) = (page(self.list_height), page(self.detail_height));
        match (key.code, self.opened) {
            (KeyCode::Char('q'), _) => return Some(Answer::Later),
            (KeyCode::Char('k'), _) => self.ask(Answer::Keep, "keep"),
            (KeyCode::Char('d'), _) => self.ask(Answer::Discard, "discard"),
            (KeyCode::Enter, false) => self.opened = !self.subject.rows.is_empty(),
            (KeyCode::Esc, true) => self.opened = false,

            (KeyCode::Up, false) => self.select(self.selected.saturating_sub(1)),
            (KeyCode::Down, false) => self.select(self.selected + 1),
            (KeyCode::PageUp, false) => self.select(self.selected.saturating_sub(list_page)),
            (KeyCode::PageDown, false) => self.select(self.selected + list_page),
            (KeyCode::Home, false) => self.select(0),
            (KeyCode::End, false) => self.select(usize::MAX),

            (KeyCode::Up, true) => self.scroll(self.top.saturating_sub(1)),
            (KeyCode::Down, true) => self.scroll(self.top + 1),
            (KeyCode::PageUp, true) => self.scroll(self.top.saturating_sub(detail_page)),
            (KeyCode::PageDown, true) => self.scroll(self.top + detail_page),
            (KeyCode::Home, true) => self.scroll(0),
            (KeyCode::End, true) => self.scroll(usize::MAX),
            (KeyCode::Left, true) => self.left = self.left.saturating_sub(STEP),
            (KeyCode::Right, true) if self.more_right => self.left += STEP,
            _ => {}
        }
        None
    }

    fn key_in_question(&mut self, key: KeyCode) -> Option<Answer> {
        let question = self.question.as_mut()?;
        match key {
            KeyCode::Esc => self.question = None,
            KeyCode::Enter if question.typed == question.word => return Some(question.answer),
            KeyCode::Enter => {
                question.wrong = !question.typed.is_empty();
                question.typed.clear();
            }
            KeyCode::Backspace => {
                question.typed.pop();
            }
            KeyCode::Char(c) if question.typed.len() < TYPED_MAX && c.is_ascii_graphic() => {
                question.typed.push(c);
            }
            _ => {}
        }
        None
    }

    fn ask(&mut self, answer: Answer, word: &'static str) {
        self.question = Some(Question {
            answer,
            word,
            typed: String::new(),
            wrong: false,
        });
    }

    fn select(&mut self, row: usize) {
        let row = row.min(self.subject.rows.len().saturating_sub(1));
        if row != self.selected {
            self.selected = row;
            (self.top, self.left) = (0, 0);
        }
    }

    fn scroll(&mut self, top: usize) {
        let lines = self.shown_detail().map_or(0, |detail| detail.lines.len());
        self.top = top.min(lines.saturating_sub(self.detail_height));
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();
        self.too_small = area.width < WIDTH_MIN || area.height < HEIGHT_MIN;
        if self.too_small {
            let lines = wrap(
                "Make the window larger, or press q to decide later.",
                area.width.into(),
            );
            frame.render_widget(plain(lines), area);
            return;
        }
        let width = usize::from(area.width) - 2;
        let mut notices: Vec<String> = Vec::new();
        for notice in &self.subject.notices {
            notices.extend(wrap(notice, width));
        }
        let most = usize::from(area.height / 4);
        if notices.len() > most {
            notices.truncate(most);
            if let Some(last) = notices.last_mut() {
                *last = keep_start(&format!("{last} …"), width);
            }
        }
        let height = u16::try_from(notices.len()).unwrap_or(0);
        let [title, notes, main, keys] = area.layout(&Layout::vertical([
            Constraint::Length(2),
            Constraint::Length(height),
            Constraint::Min(0),
            Constraint::Length(1),
        ]));
        let inside = |area: Rect| Rect {
            x: area.x + 1,
            width: area.width - 2,
            ..area
        };
        frame.render_widget(plain(self.title(width)), inside(title));
        let bold = Style::new().add_modifier(Modifier::BOLD);
        frame.render_widget(plain(notices).style(bold), inside(notes));
        if area.width >= WIDTH_BOTH {
            let [list, detail] = main.layout(&Layout::horizontal([
                Constraint::Percentage(40),
                Constraint::Min(0),
            ]));
            self.draw_list(frame, list);
            self.draw_detail(frame, detail);
        } else if self.opened {
            self.draw_detail(frame, main);
        } else {
            self.draw_list(frame, main);
        }
        let hint = if self.opened {
            "Arrows scroll   Esc back   k keep all   d discard all   q decide later"
        } else {
            "Enter open   k keep all   d discard all   q decide later"
        };
        frame.render_widget(plain(vec![keep_start(hint, width)]), inside(keys));
        self.draw_question(frame, area);
    }

    /// The command gives way first, because the rest identifies the session.
    fn title(&self, width: usize) -> Vec<String> {
        let subject = self.subject;
        let start = format!("Session {} · ", subject.id);
        let nanoseconds = |lasted: std::time::Duration| lasted.as_nanos().try_into();
        let mut end = format!(" · {}", subject.project);
        if let Some(Ok(lasted)) = subject.lasted.map(nanoseconds) {
            end.push_str(&format!(" · {}", duration(lasted)));
        }
        let room = width.saturating_sub(self::width(&start) + self::width(&end));
        let command = keep_start(&subject.command, room.max(10));
        vec![
            keep_start(&format!("{start}{command}{end}"), width),
            keep_start(&format!("{} · {}", subject.files, subject.commands), width),
        ]
    }

    fn colour(&self, colour: Color) -> Style {
        if self.colours {
            Style::new().fg(colour)
        } else {
            Style::new()
        }
    }

    /// A box, which says how far the user has scrolled if not everything fits.
    fn block<'t>(
        title: String,
        active: bool,
        first: usize,
        height: usize,
        all: usize,
    ) -> Block<'t> {
        let style = if active {
            Style::new().add_modifier(Modifier::BOLD)
        } else {
            Style::new()
        };
        let block = Block::bordered()
            .border_style(style)
            .title(Span::styled(format!(" {title} "), style));
        if all <= height {
            return block;
        }
        let last = all.min(first + height);
        let place = [first + 1, last, all].map(|value| number(value as u64));
        let place = format!(" {}-{} of {} ", place[0], place[1], place[2]);
        block.title_bottom(Line::from(place).right_aligned())
    }

    fn draw_list(&mut self, frame: &mut Frame, area: Rect) {
        let rows = self.subject.rows;
        let height = usize::from(area.height).saturating_sub(2);
        self.list_height = height;
        // Shows the selected row, and no empty lines at the end.
        self.first = self
            .first
            .max((self.selected + 1).saturating_sub(height))
            .min(self.selected)
            .min(rows.len().saturating_sub(height));
        let block = Self::block("Files".into(), !self.opened, self.first, height, rows.len());
        let inner = block.inner(area);
        frame.render_widget(block, area);
        for (row, line) in self.visible().zip(inner.rows()) {
            let selected = row == self.selected;
            self.draw_row(frame, line, row, selected);
        }
        if rows.is_empty() {
            frame.render_widget(plain(vec!["Nothing could be read.".into()]), inner);
        }
    }

    fn draw_row(&self, frame: &mut Frame, area: Rect, row: usize, selected: bool) {
        let Label { kind, name, notes } = report::label(&self.subject.rows[row]);
        let colour = match kind {
            Kind::Added => Color::Green,
            Kind::Modified => Color::Yellow,
            Kind::Deleted => Color::Red,
        };
        let mut counts = Vec::new();
        if let Some(Some((added, removed))) = self.counts.get(&row) {
            for (sign, count, colour) in [('+', *added, Color::Green), ('-', *removed, Color::Red)]
            {
                if count > 0 {
                    let text = format!(" {sign}{}", number(count as u64));
                    counts.push(Span::styled(text, self.colour(colour)));
                }
            }
        }
        let counts = Line::from(counts).right_aligned();
        let room = usize::from(area.width).saturating_sub(counts.width() + 2);
        // The end of a path says more than its beginning.
        let mut text = keep_end(&name, room);
        let left = room - width(&text);
        if left > 3 {
            text.push_str(&keep_start(&notes, left));
        }
        let line = Line::from(vec![
            Span::styled(format!("{} ", letter(kind)), self.colour(colour)),
            Span::raw(text),
        ]);
        frame.render_widget(line, area);
        frame.render_widget(counts, area);
        if selected {
            let style = Style::new().add_modifier(Modifier::REVERSED);
            frame.buffer_mut().set_style(area, style);
        }
    }

    fn draw_detail(&mut self, frame: &mut Frame, area: Rect) {
        let height = usize::from(area.height).saturating_sub(2);
        self.detail_height = height;
        self.scroll(self.top);
        let all = self.shown_detail().map_or(0, |detail| detail.lines.len());
        let room = usize::from(area.width).saturating_sub(4);
        let row = self.subject.rows.get(self.selected);
        let title = row.map_or(String::new(), |row| {
            keep_end(&report::label(row).name, room)
        });
        let mut block = Self::block(title, self.opened, self.top, height, all);
        if self.left > 0 {
            let place = format!(" from column {} ", self.left + 1);
            block = block.title_bottom(Line::from(place));
        }
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let Some(detail) = self.shown_detail() else {
            if row.is_some() {
                frame.render_widget(plain(vec!["Reading...".into()]), inner);
            }
            return;
        };
        self.more_right = self.draw_lines(frame, inner, detail);
    }

    /// Returns whether some line goes on to the right.
    fn draw_lines(&self, frame: &mut Frame, area: Rect, detail: &Detail) -> bool {
        // Of all lines, so that the text does not jump while scrolling.
        let numbers = detail.lines.iter().filter_map(|line| match line {
            detail::Line::Code(line) => Some(line.number),
            _ => None,
        });
        let digits = numbers.max().map(|number| number.to_string().len());
        let [margin, text, mark] = area.layout(&Layout::horizontal([
            Constraint::Length(digits.map_or(0, |digits| digits as u16 + 3)),
            Constraint::Min(0),
            // Says that a line goes on.
            Constraint::Length(1),
        ]));
        let mut margins = Vec::new();
        let mut texts = Vec::new();
        let mut more = false;
        let window = detail.lines.iter().skip(self.top);
        for (line, mark) in window.zip(mark.rows()) {
            let (before, content, style) = match line {
                detail::Line::Note(note) => (String::new(), note.as_str(), Style::new()),
                detail::Line::Gap => ("···".into(), "", Style::new()),
                detail::Line::Code(line) => {
                    let (sign, style) = match line.kind {
                        LineKind::Same => (' ', Style::new()),
                        LineKind::Added => ('+', self.colour(Color::Green)),
                        LineKind::Removed => ('-', self.colour(Color::Red)),
                    };
                    let digits = digits.unwrap_or(0);
                    let before = format!("{:>digits$} {sign} ", line.number);
                    (before, line.text.as_str(), style)
                }
            };
            margins.push(Line::styled(before, style));
            texts.push(Line::styled(content, style));
            if width(content) > self.left + usize::from(text.width) {
                more = true;
                frame.render_widget(Span::raw("›"), mark);
            }
        }
        let left = u16::try_from(self.left).unwrap_or(u16::MAX);
        frame.render_widget(Paragraph::new(margins), margin);
        frame.render_widget(Paragraph::new(texts).scroll((0, left)), text);
        more
    }

    fn draw_question(&self, frame: &mut Frame, area: Rect) {
        let Some(question) = &self.question else {
            return;
        };
        let subject = self.subject;
        let area = area.centered(
            Constraint::Length(70.min(area.width)),
            Constraint::Length(9),
        );
        let word = question.word;
        let (title, what, project) = if question.answer == Answer::Keep {
            let what = "This writes all changes of the session to";
            ("Keep", what.to_owned(), subject.project.to_owned())
        } else {
            let what = format!(
                "This deletes all changes of session {} for good.",
                subject.id
            );
            (
                "Discard",
                what,
                format!("Nothing changes in {}", subject.project),
            )
        };
        let block = Self::block(title.into(), true, 0, 0, 0);
        let inner = block.inner(area);
        let room = usize::from(inner.width) - 2;
        let help = if question.wrong {
            format!("That was not \"{word}\". Type it again, or press Esc to go back.")
        } else {
            format!("Type \"{word}\" and press Enter, or press Esc to go back.")
        };
        let lines = vec![
            what,
            keep_end(&project, room),
            format!("{}.", subject.files),
            String::new(),
            help,
            String::new(),
            format!("> {}", question.typed),
        ];
        let text = Rect {
            x: inner.x + 1,
            width: inner.width - 2,
            ..inner
        };
        frame.render_widget(Clear, area);
        frame.render_widget(block, area);
        let last = Position {
            x: text.x + 2 + question.typed.len() as u16,
            y: text.y + 6,
        };
        frame.render_widget(plain(lines), text);
        frame.set_cursor_position(last);
    }
}

fn plain<'t>(lines: Vec<String>) -> Paragraph<'t> {
    Paragraph::new(lines.into_iter().map(Line::from).collect::<Vec<_>>())
}

fn width(text: &str) -> usize {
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
fn keep_start(text: &str, room: usize) -> String {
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
fn keep_end(text: &str, room: usize) -> String {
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
fn wrap(text: &str, room: usize) -> Vec<String> {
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
