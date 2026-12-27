//! What is on the screen, and what the keys do. Knows nothing about terminals or
//! files, so that tests can draw into memory.

use std::collections::HashMap;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use recorder_core::changes::Kind;
use recorder_core::diff::LineKind;
use recorder_core::display;
use recorder_core::history::Entry;
use recorder_core::summary::Row;

use super::detail::{self, Detail, Done, Wanted};
use super::{Answer, Subject};
use crate::commands::{DEPTH_MAX, HEADING, columns, duration};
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
const FILTER_MAX: usize = 100;

pub struct View<'a> {
    subject: &'a Subject<'a>,
    colours: bool,
    /// How many commands there were, in many and in few words.
    commands: [String; 2],
    tab: Tab,
    files: List,
    /// First Claude's commands, then a row for all others, then the others.
    runs: List,
    /// Whether the commands that Claude Code ran for itself are listed.
    unfolded: bool,
    /// Whether the user is typing a filter.
    filtering: bool,
    question: Option<Question>,
    /// Of a file, with the row that it belongs to, which may not be the selected
    /// one.
    detail: Option<(usize, Detail)>,
    /// Of a command, with its row and the width that it was prepared for.
    command: Option<((usize, usize), Detail)>,
    /// The files that were read, and their lines if they have any.
    counts: HashMap<usize, Option<(usize, usize)>>,

    // Known since the last drawing.
    detail_height: usize,
    /// Whether some line in the window goes on to the right.
    more_right: bool,
    too_small: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Files,
    Commands,
}

/// What the user sees of all rows of a tab.
#[derive(Default)]
struct List {
    /// The rows that fit the filter, in order.
    rows: Vec<usize>,
    filter: String,
    /// These two are places in `rows`. The second is the first in the window.
    selected: usize,
    first: usize,
    /// Whether the user has opened the selected row, so that the keys move there.
    opened: bool,
    /// The first line and column of its detail in the window.
    top: usize,
    left: usize,
    /// Known since the last drawing.
    height: usize,
}

impl List {
    fn row(&self) -> Option<usize> {
        self.rows.get(self.selected).copied()
    }

    fn select(&mut self, place: usize) {
        let place = place.min(self.rows.len().saturating_sub(1));
        if place != self.selected {
            self.selected = place;
            (self.top, self.left) = (0, 0);
        }
    }

    /// Shows other rows. The same one stays selected, or else the next one.
    fn show(&mut self, rows: Vec<usize>) {
        let before = self.row();
        self.rows = rows;
        let place = self.rows.partition_point(|row| Some(*row) < before);
        self.selected = place.min(self.rows.len().saturating_sub(1));
        if self.row() != before {
            (self.top, self.left) = (0, 0);
        }
    }

    /// The rows in the window. Moves it so that the selected one is there, and no
    /// empty lines are at the end.
    fn window(&mut self, height: usize) -> &[usize] {
        self.height = height;
        self.first = self
            .first
            .max((self.selected + 1).saturating_sub(height))
            .min(self.selected)
            .min(self.rows.len().saturating_sub(height));
        self.visible()
    }

    fn visible(&self) -> &[usize] {
        let end = self.rows.len().min(self.first + self.height);
        &self.rows[self.first.min(end)..end]
    }
}

/// A row of the commands.
enum Run<'e> {
    Command(&'e Entry<'e>),
    /// Stands for everything that Claude Code ran for itself.
    Others,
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
        let commands = match &subject.commands {
            Ok(list) => [list.summary(), list.total()],
            Err(reason) => [(*reason).to_owned(), (*reason).to_owned()],
        };
        let mut view = Self {
            subject,
            colours,
            commands,
            tab: Tab::Files,
            files: List::default(),
            runs: List::default(),
            unfolded: false,
            filtering: false,
            question: None,
            detail: None,
            command: None,
            counts: HashMap::new(),
            detail_height: 0,
            more_right: false,
            too_small: false,
        };
        view.files.show(view.matching_files());
        view.runs.show(view.matching_runs());
        view
    }

    fn list(&self) -> &List {
        match self.tab {
            Tab::Files => &self.files,
            Tab::Commands => &self.runs,
        }
    }

    fn list_mut(&mut self) -> &mut List {
        match self.tab {
            Tab::Files => &mut self.files,
            Tab::Commands => &mut self.runs,
        }
    }

    pub fn wanted(&self) -> Wanted {
        let visible = match self.tab {
            Tab::Files => self.files.visible().to_vec(),
            Tab::Commands => Vec::new(),
        };
        Wanted {
            detail: self.files.row().filter(|_| self.is_opening()),
            visible,
        }
    }

    /// Whether the detail of the selected file is not there yet.
    pub fn is_opening(&self) -> bool {
        self.tab == Tab::Files && self.files.row().is_some() && self.shown_detail().is_none()
    }

    pub fn is_reading(&self) -> bool {
        let uncounted = |row| !self.counts.contains_key(row);
        self.is_opening() || (self.tab == Tab::Files && self.files.visible().iter().any(uncounted))
    }

    pub fn receive(&mut self, Done { row, detail }: Done) {
        self.counts.insert(row, detail.counts);
        if Some(row) == self.files.row() {
            self.detail = Some((row, detail));
        }
    }

    fn shown_detail(&self) -> Option<&Detail> {
        let selected = self.list().row()?;
        let (row, detail) = match self.tab {
            Tab::Files => self.detail.as_ref().map(|(row, detail)| (*row, detail))?,
            Tab::Commands => self.command.as_ref().map(|((row, _), d)| (*row, d))?,
        };
        (row == selected).then_some(detail)
    }

    fn run(&self, row: usize) -> Option<Run<'a>> {
        let list = self.subject.commands.as_ref().ok()?;
        if let Some(entry) = list.shown.get(row) {
            return Some(Run::Command(entry));
        }
        let other = list.other.as_ref()?;
        match row - list.shown.len() {
            0 => Some(Run::Others),
            place => other.get(place - 1).map(Run::Command),
        }
    }

    /// The rows whose text contains the filter. A folder in one row also fits if
    /// one of its files does.
    fn matching_files(&self) -> Vec<usize> {
        let rows = self.subject.rows;
        let filter = Filter::new(&self.files.filter);
        let fits = |row: &Row| {
            let label = report::label(row);
            filter.fits(&label.name) || filter.fits(&label.notes) || {
                match row {
                    Row::Change(_) => false,
                    Row::Group { path, .. } => {
                        let changes = &self.subject.list.changes;
                        let start = changes.partition_point(|change| change.path < *path);
                        let inside = changes[start..].iter();
                        let mut inside = inside.take_while(|c| c.path.starts_with(path));
                        inside.any(|change| filter.fits(&display::path(&change.path)))
                    }
                }
            }
        };
        (0..rows.len())
            .filter(|row| filter.is_empty() || fits(&rows[*row]))
            .collect()
    }

    /// The same for commands. With a filter, those that Claude Code ran for itself
    /// are looked at as well, even if they are folded.
    fn matching_runs(&self) -> Vec<usize> {
        let Ok(list) = &self.subject.commands else {
            return Vec::new();
        };
        let filter = Filter::new(&self.runs.filter);
        let fits = |entry: &Entry| filter.is_empty() || filter.fits(&list.describe(entry));
        let own = list
            .shown
            .iter()
            .enumerate()
            .filter(|(_, entry)| fits(entry));
        let mut rows: Vec<usize> = own.map(|(row, _)| row).collect();
        if let Some(other) = &list.other {
            let start = list.shown.len();
            if filter.is_empty() {
                rows.push(start);
                if self.unfolded {
                    rows.extend(start + 1..=start + other.len());
                }
            } else {
                let other = other.iter().enumerate().filter(|(_, entry)| fits(entry));
                let mut other = other.map(|(place, _)| start + 1 + place).peekable();
                if other.peek().is_some() {
                    rows.push(start);
                }
                rows.extend(other);
            }
        }
        rows
    }

    fn update_rows(&mut self) {
        match self.tab {
            Tab::Files => self.files.show(self.matching_files()),
            Tab::Commands => self.runs.show(self.matching_runs()),
        }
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
        if self.filtering {
            self.key_in_filter(key.code);
            return None;
        }
        let page = |height: usize| height.saturating_sub(1).max(1);
        let detail_page = page(self.detail_height);
        let more_right = self.more_right;
        let list = self.list_mut();
        let list_page = page(list.height);
        let (selected, top) = (list.selected, list.top);
        match (key.code, list.opened) {
            (KeyCode::Char('q'), _) => return Some(Answer::Later),
            (KeyCode::Char('k'), _) => self.ask(Answer::Keep, "keep"),
            (KeyCode::Char('d'), _) => self.ask(Answer::Discard, "discard"),
            (KeyCode::Tab | KeyCode::BackTab, _) => {
                self.tab = match self.tab {
                    Tab::Files => Tab::Commands,
                    Tab::Commands => Tab::Files,
                };
            }
            (KeyCode::Char('/'), false) => self.filtering = true,
            (KeyCode::Enter, false) => self.open(),
            (KeyCode::Esc, true) => list.opened = false,
            (KeyCode::Esc, false) => {
                list.filter.clear();
                self.update_rows();
            }

            (KeyCode::Up, false) => list.select(selected.saturating_sub(1)),
            (KeyCode::Down, false) => list.select(selected + 1),
            (KeyCode::PageUp, false) => list.select(selected.saturating_sub(list_page)),
            (KeyCode::PageDown, false) => list.select(selected + list_page),
            (KeyCode::Home, false) => list.select(0),
            (KeyCode::End, false) => list.select(usize::MAX),

            (KeyCode::Up, true) => self.scroll(top.saturating_sub(1)),
            (KeyCode::Down, true) => self.scroll(top + 1),
            (KeyCode::PageUp, true) => self.scroll(top.saturating_sub(detail_page)),
            (KeyCode::PageDown, true) => self.scroll(top + detail_page),
            (KeyCode::Home, true) => self.scroll(0),
            (KeyCode::End, true) => self.scroll(usize::MAX),
            (KeyCode::Left, true) => list.left = list.left.saturating_sub(STEP),
            (KeyCode::Right, true) if more_right => list.left += STEP,
            _ => {}
        }
        None
    }

    fn open(&mut self) {
        let Some(row) = self.list().row() else {
            return;
        };
        if self.tab == Tab::Commands && matches!(self.run(row), Some(Run::Others)) {
            self.unfolded = !self.unfolded;
            self.update_rows();
        } else {
            self.list_mut().opened = true;
        }
    }

    fn key_in_filter(&mut self, key: KeyCode) {
        let filter = &mut self.list_mut().filter;
        match key {
            KeyCode::Enter => self.filtering = false,
            KeyCode::Esc => {
                filter.clear();
                self.filtering = false;
                self.update_rows();
            }
            KeyCode::Backspace => {
                filter.pop();
                self.update_rows();
            }
            KeyCode::Char(c) if filter.len() < FILTER_MAX && !c.is_control() => {
                filter.push(c);
                self.update_rows();
            }
            _ => {}
        }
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

    fn scroll(&mut self, top: usize) {
        let lines = self.shown_detail().map_or(0, |detail| detail.lines.len());
        self.list_mut().top = top.min(lines.saturating_sub(self.detail_height));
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
        match self.tab {
            Tab::Files if area.width >= WIDTH_BOTH => {
                let [list, detail] = main.layout(&Layout::horizontal([
                    Constraint::Percentage(40),
                    Constraint::Min(0),
                ]));
                self.draw_files(frame, list);
                self.draw_detail(frame, detail);
            }
            Tab::Files if self.files.opened => self.draw_detail(frame, main),
            Tab::Files => self.draw_files(frame, main),
            Tab::Commands if self.runs.opened => {
                self.prepare_command(main);
                self.draw_detail(frame, main);
            }
            Tab::Commands => self.draw_runs(frame, main),
        }
        let keys = inside(keys);
        if self.filtering {
            let end = "   Enter done   Esc clear";
            let filter = display::escape(self.list().filter.as_ref());
            let filter = format!("Filter: {}", keep_end(&filter, width - 9 - end.len()));
            let after = u16::try_from(self::width(&filter)).unwrap_or(0);
            frame.render_widget(plain(vec![format!("{filter} {end}")]), keys);
            frame.set_cursor_position((keys.x + after, keys.y));
        } else {
            frame.render_widget(plain(vec![self.hint(width)]), keys);
        }
        self.draw_question(frame, area);
    }

    /// The keys, without the less important ones if there is not enough room.
    fn hint(&self, room: usize) -> String {
        let list = self.list();
        let other = match self.tab {
            Tab::Files => "Tab commands",
            Tab::Commands => "Tab files",
        };
        let more: &[&str] = match (list.opened, list.filter.is_empty()) {
            (true, _) => &["Esc back", "Arrows scroll"],
            (false, true) => &["Enter open", "/ filter"],
            (false, false) => &["Esc clear filter", "Enter open"],
        };
        let last = ["k keep all", "d discard all", "q decide later"];
        for left in (0..=more.len()).rev() {
            let hints = [&[other], &more[..left], &last].concat();
            for space in ["   ", "  "] {
                let hint = hints.join(space);
                if width(&hint) <= room {
                    return hint;
                }
            }
        }
        keep_start(&last.join("  "), room)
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
        let [long, short] = &self.commands;
        let mut second = format!("{} · {long}", subject.files);
        if self::width(&second) > width {
            second = keep_start(&format!("{} · {short}", subject.files), width);
        }
        vec![keep_start(&format!("{start}{command}{end}"), width), second]
    }

    fn colour(&self, colour: Color) -> Style {
        if self.colours {
            Style::new().fg(colour)
        } else {
            Style::new()
        }
    }

    fn block<'t>(title: &str, active: bool, place: Option<String>) -> Block<'t> {
        let style = if active {
            Style::new().add_modifier(Modifier::BOLD)
        } else {
            Style::new()
        };
        let block = Block::bordered()
            .border_style(style)
            .title(Span::styled(format!(" {title} "), style));
        match place {
            Some(place) => block.title_bottom(Line::from(format!(" {place} ")).right_aligned()),
            None => block,
        }
    }

    /// The box around a list with `all` rows, of which `matches` fit the filter.
    fn list_block<'t>(list: &List, title: &str, matches: usize, all: usize) -> Block<'t> {
        if list.filter.is_empty() {
            let place = place(list.first, list.height, list.rows.len());
            return Self::block(title, !list.opened, place);
        }
        let filter = keep_start(&display::escape(list.filter.as_ref()), 20);
        let place = format!("{} of {} match", number(matches as u64), number(all as u64));
        Self::block(
            &format!("{title} with \"{filter}\""),
            !list.opened,
            Some(place),
        )
    }

    fn draw_files(&mut self, frame: &mut Frame, area: Rect) {
        let all = self.subject.rows.len();
        self.files
            .window(usize::from(area.height).saturating_sub(2));
        let list = &self.files;
        let block = Self::list_block(list, "Files", list.rows.len(), all);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        for (row, line) in list.visible().iter().zip(inner.rows()) {
            self.draw_file(frame, line, *row, Some(*row) == list.row());
        }
        if list.rows.is_empty() {
            let text = if all == 0 {
                "Nothing could be read."
            } else {
                "No file fits the filter."
            };
            frame.render_widget(plain(vec![text.into()]), inner);
        }
    }

    fn draw_runs(&mut self, frame: &mut Frame, area: Rect) {
        // Without the borders and the heading.
        self.runs.window(usize::from(area.height).saturating_sub(3));
        let list = &self.runs;
        let (mut matches, mut all) = (list.rows.len(), 0);
        if let Ok(commands) = &self.subject.commands {
            let start = commands.shown.len();
            all = start + commands.other.as_ref().map_or(0, Vec::len);
            matches -= usize::from(list.rows.binary_search(&start).is_ok());
        }
        let block = Self::list_block(list, "Commands", matches, all);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if list.rows.is_empty() {
            let text = match &self.subject.commands {
                Err("commands not recorded") => "The commands of this session were not recorded.",
                Err(_) => "The commands could not be read.",
                Ok(_) if all == 0 => "The log has no commands.",
                Ok(_) => "No command fits the filter.",
            };
            frame.render_widget(plain(vec![text.into()]), inner);
            return;
        }
        let mut lines = inner.rows();
        if let Some(line) = lines.next() {
            frame.render_widget(Span::raw(HEADING), line);
        }
        for (row, line) in list.visible().iter().zip(lines) {
            self.draw_run(frame, line, *row);
            if Some(*row) == list.row() {
                let style = Style::new().add_modifier(Modifier::REVERSED);
                frame.buffer_mut().set_style(line, style);
            }
        }
    }

    fn draw_run(&self, frame: &mut Frame, area: Rect, row: usize) {
        let Ok(list) = &self.subject.commands else {
            return;
        };
        let width = usize::from(area.width);
        let line = match self.run(row) {
            Some(Run::Command(entry)) => {
                let columns = columns(entry);
                let room = width.saturating_sub(self::width(&columns) + 2);
                // Leaves most of the room to the command, however deep it is.
                let indent = (2 * entry.depth.min(DEPTH_MAX)).min(room / 3);
                let text = keep_start(&list.describe(entry), room - indent);
                let style = if entry.result.is_failure() {
                    self.colour(Color::Red)
                } else {
                    Style::new()
                };
                let text = format!("  {}{text}", " ".repeat(indent));
                Line::from(vec![Span::styled(columns, style), Span::raw(text)])
            }
            Some(Run::Others) => {
                let sign = if self.unfolded || !self.runs.filter.is_empty() {
                    '-'
                } else {
                    '+'
                };
                let summary = list.summary_of_other("command").unwrap_or_default();
                let text = format!("  {sign} Claude Code itself: {summary}");
                Line::from(keep_start(&text, width))
            }
            None => return,
        };
        frame.render_widget(line, area);
    }

    /// Prepares the detail of the selected command for this area.
    fn prepare_command(&mut self, area: Rect) {
        // Room for the borders, the number of an argument and the mark of long
        // lines.
        let room = usize::from(area.width).saturating_sub(12);
        let (Some(row), Ok(list)) = (self.runs.row(), &self.subject.commands) else {
            return;
        };
        if self
            .command
            .as_ref()
            .is_some_and(|(place, _)| *place == (row, room))
        {
            return;
        }
        if let Some(Run::Command(entry)) = self.run(row) {
            self.command = Some(((row, room), detail::command(list, entry, room)));
        }
    }

    fn draw_file(&self, frame: &mut Frame, area: Rect, row: usize, selected: bool) {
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
        self.scroll(self.list().top);
        let list = self.list();
        let all = self.shown_detail().map_or(0, |detail| detail.lines.len());
        let room = usize::from(area.width).saturating_sub(4);
        let title = match (list.row(), &self.subject.commands) {
            (None, _) => String::new(),
            (Some(row), _) if self.tab == Tab::Files => {
                keep_end(&report::label(&self.subject.rows[row]).name, room)
            }
            (Some(row), Ok(commands)) => match self.run(row) {
                Some(Run::Command(entry)) => keep_start(&commands.describe(entry), room),
                _ => String::new(),
            },
            (Some(_), Err(_)) => String::new(),
        };
        let mut block = Self::block(&title, list.opened, place(list.top, height, all));
        if list.left > 0 {
            let place = format!(" from column {} ", list.left + 1);
            block = block.title_bottom(Line::from(place));
        }
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let Some(detail) = self.shown_detail() else {
            if list.row().is_some() {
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
            detail::Line::Argument(number, _) => *number,
            _ => None,
        });
        let (top, left) = (self.list().top, self.list().left);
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
        let window = detail.lines.iter().skip(top);
        for (line, mark) in window.zip(mark.rows()) {
            let (before, content, style) = match line {
                detail::Line::Note(note) => (String::new(), note.as_str(), Style::new()),
                detail::Line::Argument(number, text) => {
                    let digits = digits.unwrap_or(0);
                    let number = number.map_or(String::new(), |number| number.to_string());
                    (format!("{number:>digits$}"), text.as_str(), Style::new())
                }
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
            if width(content) > left + usize::from(text.width) {
                more = true;
                frame.render_widget(Span::raw("›"), mark);
            }
        }
        let left = u16::try_from(left).unwrap_or(u16::MAX);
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
        let block = Self::block(title, true, None);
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

/// Finds text without regard to upper and lower case.
struct Filter(String);

impl Filter {
    fn new(text: &str) -> Self {
        Self(text.to_lowercase())
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn fits(&self, text: &str) -> bool {
        text.to_lowercase().contains(&self.0)
    }
}

/// Says how far the user has scrolled, if not everything fits.
fn place(first: usize, height: usize, all: usize) -> Option<String> {
    let last = all.min(first + height);
    let [first, last, count] = [first + 1, last, all].map(|value| number(value as u64));
    (all > height).then(|| format!("{first}-{last} of {count}"))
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
