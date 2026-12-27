//! What is on the screen, and what the keys and the mouse do. Knows nothing about
//! terminals or files, so that tests can draw into memory.

mod boxes;
mod draw;
mod fit;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect};
use recorder_core::display;
use recorder_core::history::Entry;
use recorder_core::summary::Row;

use super::detail::{Detail, Done, Wanted};
use super::theme::Theme;
use super::{Answer, Subject};
use crate::report;

/// A smaller window cannot show the question.
pub const WIDTH_MIN: u16 = 64;
pub const HEIGHT_MIN: u16 = 14;
/// From here on, the list and the diff are next to each other.
const WIDTH_BOTH: u16 = 100;
/// Columns that Left and Right move by.
const STEP: usize = 10;
/// Lines that one step of the mouse wheel moves by.
const WHEEL: usize = 3;
/// What the user types to discard.
const WORD: &str = "discard";
const TYPED_MAX: usize = 20;
/// Keep needs only one more key. So that key does not count right after the
/// question has appeared: it may belong to a text that was meant for the agent.
const CALM: Duration = Duration::from_millis(400);
const FILTER_MAX: usize = 100;

pub struct View<'a> {
    subject: &'a Subject<'a>,
    theme: Theme,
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
    /// Whether the list of keys is open.
    helping: bool,
    /// Where the left mouse button went down, until it goes up.
    pressed: Option<(Rect, Target)>,
    /// Of a file, with the row that it belongs to, which may not be the selected
    /// one.
    detail: Option<(usize, Detail)>,
    /// Of a command, with its row and the width that it was prepared for.
    command: Option<((usize, usize), Detail)>,
    /// The files that were read, and their lines if they have any.
    counts: HashMap<usize, Option<(usize, usize)>>,

    // Known since the last drawing.
    detail_height: usize,
    /// What the mouse can reach. The last ones cover the others.
    targets: Vec<(Rect, Target)>,
    /// Whether some line in the window goes on to the right.
    more_right: bool,
    too_small: bool,
    /// Whether the list and the detail are next to each other.
    side_by_side: bool,
}

/// Something that the mouse can click or scroll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Tab(Tab),
    List,
    /// A place in the rows of the list.
    Row(usize),
    ListBar,
    Detail,
    DetailBar,
    /// Does the same as this key.
    Key(KeyCode),
    /// The buttons of a question.
    Yes,
    No,
    /// What an open box covers.
    Nothing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    /// Whether the wheel has moved the window, so that the selected row may be
    /// outside.
    loose: bool,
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
        self.loose = false;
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
        self.loose = false;
        let place = self.rows.partition_point(|row| Some(*row) < before);
        self.selected = place.min(self.rows.len().saturating_sub(1));
        if self.row() != before {
            (self.top, self.left) = (0, 0);
        }
    }

    /// Moves the window so that the selected row is there, and no empty lines are
    /// at the end.
    fn fit(&mut self, height: usize) {
        self.height = height;
        if !self.loose {
            let first = self.first.max((self.selected + 1).saturating_sub(height));
            self.first = first.min(self.selected);
        }
        self.first = self.first.min(self.rows.len().saturating_sub(height));
    }

    /// Moves the window, and leaves the selected row where it is.
    fn scroll(&mut self, first: usize) {
        self.first = first.min(self.rows.len().saturating_sub(self.height));
        self.loose = true;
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
    /// Only to discard.
    typed: String,
    /// Whether the last answer was something else.
    wrong: bool,
    /// Whether Enter presses the button that goes back.
    back: bool,
    /// Since when it can be seen.
    since: Option<Instant>,
}

impl Question {
    /// Whether the button that decides can be pressed.
    fn is_ready(&self) -> bool {
        self.answer == Answer::Keep || self.typed == WORD
    }

    fn is_calm(&self) -> bool {
        self.since.is_some_and(|since| since.elapsed() >= CALM)
    }
}

impl<'a> View<'a> {
    pub fn new(subject: &'a Subject<'a>, theme: Theme) -> Self {
        let commands = match &subject.commands {
            Ok(list) => [list.summary(), list.total()],
            Err(reason) => [(*reason).to_owned(), (*reason).to_owned()],
        };
        let mut view = Self {
            subject,
            theme,
            commands,
            tab: Tab::Files,
            files: List::default(),
            runs: List::default(),
            unfolded: false,
            filtering: false,
            question: None,
            helping: false,
            pressed: None,
            detail: None,
            command: None,
            counts: HashMap::new(),
            detail_height: 0,
            targets: Vec::new(),
            more_right: false,
            too_small: false,
            side_by_side: false,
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
            colours: self.files.row().filter(|_| self.is_painting()),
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

    /// Whether some colours of the detail of the selected file are not there yet.
    pub fn is_painting(&self) -> bool {
        self.tab == Tab::Files
            && self.theme.has_tokens()
            && self.shown_detail().is_some_and(|detail| detail.unpainted)
    }

    pub fn receive(&mut self, done: Done) {
        match done {
            Done::Detail(row, detail) => {
                self.counts.insert(row, detail.counts);
                if Some(row) == self.files.row() {
                    self.detail = Some((row, detail));
                }
            }
            Done::Colours(row, lines, last) => {
                if let Some((shown, detail)) = &mut self.detail
                    && *shown == row
                {
                    detail.paint(lines);
                    detail.unpainted = !last;
                }
            }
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
        if self.helping {
            // Any key closes it, and does nothing else.
            self.helping = false;
            return None;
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
            (KeyCode::Char('k'), _) => self.ask(Answer::Keep),
            (KeyCode::Char('d'), _) => self.ask(Answer::Discard),
            (KeyCode::Char('?'), _) => self.helping = true,
            (KeyCode::Tab | KeyCode::BackTab, _) => {
                self.tab = match self.tab {
                    Tab::Files => Tab::Commands,
                    Tab::Commands => Tab::Files,
                };
            }
            (KeyCode::Char('n'), true) => self.open_neighbour(true),
            (KeyCode::Char('p'), true) => self.open_neighbour(false),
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

    /// Goes to the next or previous row that can be opened, and opens it.
    fn open_neighbour(&mut self, next: bool) {
        let start = self.list().selected;
        let mut place = start;
        loop {
            place = match place.checked_add_signed(if next { 1 } else { -1 }) {
                Some(place) if place < self.list().rows.len() => place,
                _ => return,
            };
            let row = self.list().rows[place];
            if self.tab == Tab::Files || matches!(self.run(row), Some(Run::Command(_))) {
                self.list_mut().select(place);
                return;
            }
        }
    }

    /// The same for the mouse. A button acts when it is released, so that the user
    /// can still move away from it.
    pub fn mouse(&mut self, event: MouseEvent) -> Option<Answer> {
        if self.too_small {
            return None;
        }
        let place = Position::new(event.column, event.row);
        let targets = self.targets.iter().rev();
        let hit = targets.copied().find(|(area, _)| area.contains(place));
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.pressed = hit;
                let (area, target) = hit?;
                match target {
                    Target::Row(place) => self.click_row(place),
                    Target::List => self.list_mut().opened = false,
                    Target::Detail => {
                        self.filtering = false;
                        self.list_mut().opened = true;
                    }
                    Target::ListBar | Target::DetailBar => self.drag(area, target, event.row),
                    _ => {}
                }
                None
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let (area, target) = self.pressed?;
                self.drag(area, target, event.row);
                None
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let pressed = self.pressed.take();
                let (_, target) = hit.filter(|_| hit == pressed)?;
                self.push(target)
            }
            MouseEventKind::ScrollUp => self.wheel(hit?.1, false),
            MouseEventKind::ScrollDown => self.wheel(hit?.1, true),
            _ => None,
        }
    }

    fn click_row(&mut self, place: usize) {
        self.filtering = false;
        // What is under the mouse may be something else now.
        self.targets.clear();
        let list = self.list_mut();
        list.select(place);
        list.opened = false;
        // Next to the list, the detail is open anyway.
        if !self.side_by_side {
            self.open();
        }
    }

    fn push(&mut self, target: Target) -> Option<Answer> {
        let answer = match target {
            Target::Tab(tab) => {
                self.filtering = false;
                self.tab = tab;
                None
            }
            Target::Key(key) => {
                if self.filtering && key != KeyCode::Esc && key != KeyCode::Enter {
                    self.filtering = false;
                }
                self.key(key.into())
            }
            Target::No => {
                self.question = None;
                None
            }
            Target::Yes => self.question.as_ref().and_then(|question| {
                // The typed word is enough to discard.
                let calm = question.answer != Answer::Keep || question.is_calm();
                let decided = question.is_ready() && calm;
                decided.then_some(question.answer)
            }),
            _ => return None,
        };
        // The same button may be somewhere else now.
        self.targets.clear();
        answer
    }

    /// Moves to where the mouse is on a scroll bar.
    fn drag(&mut self, area: Rect, target: Target, row: u16) {
        let place = usize::from(row.clamp(area.y, area.bottom() - 1) - area.y);
        let steps = usize::from(area.height).saturating_sub(1).max(1);
        let along = |all: usize, height: usize| all.saturating_sub(height) * place / steps;
        match target {
            Target::ListBar => {
                let list = self.list_mut();
                list.scroll(along(list.rows.len(), list.height));
            }
            Target::DetailBar => {
                let lines = self.shown_detail().map_or(0, |detail| detail.lines.len());
                self.scroll(along(lines, self.detail_height));
            }
            _ => {}
        }
    }

    fn wheel(&mut self, target: Target, down: bool) -> Option<Answer> {
        let moved = |from: usize| {
            if down {
                from + WHEEL
            } else {
                from.saturating_sub(WHEEL)
            }
        };
        match target {
            Target::Row(_) | Target::List | Target::ListBar => {
                let list = self.list_mut();
                list.scroll(moved(list.first));
            }
            Target::Detail | Target::DetailBar => self.scroll(moved(self.list().top)),
            _ => {}
        }
        None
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
        match (question.answer, key) {
            (_, KeyCode::Esc) => self.question = None,

            (Answer::Keep, KeyCode::Enter) if question.back => self.question = None,
            (Answer::Keep, KeyCode::Enter) if question.is_calm() => return Some(Answer::Keep),
            (Answer::Keep, KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab) => {
                question.back = !question.back;
            }
            // Whoever types letters here does not mean this question.
            (Answer::Keep, KeyCode::Char(_)) => question.back = true,
            (Answer::Keep, _) => {}

            (_, KeyCode::Enter) if question.is_ready() => return Some(question.answer),
            (_, KeyCode::Enter) => {
                question.wrong = !question.typed.is_empty();
                question.typed.clear();
            }
            (_, KeyCode::Backspace) => {
                question.typed.pop();
            }
            (_, KeyCode::Char(c)) if question.typed.len() < TYPED_MAX && c.is_ascii_graphic() => {
                question.typed.push(c);
            }
            _ => {}
        }
        None
    }

    fn ask(&mut self, answer: Answer) {
        self.question = Some(Question {
            answer,
            typed: String::new(),
            wrong: false,
            back: false,
            since: None,
        });
    }

    fn scroll(&mut self, top: usize) {
        let lines = self.shown_detail().map_or(0, |detail| detail.lines.len());
        self.list_mut().top = top.min(lines.saturating_sub(self.detail_height));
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
