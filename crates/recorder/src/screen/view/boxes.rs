//! Draws the boxes that open over the screen: the questions and the help.

use std::time::Instant;

use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::Clear;

use super::fit::{keep_end, width};
use super::{Answer, Target, View, WORD};

const HELP: [(&str, &str); 10] = [
    ("Up Down", "Move, also Page Up, Page Down, Home, End"),
    ("Enter  Esc", "Open the selected row, go back"),
    ("Left Right", "See the rest of long lines"),
    ("n  p", "Next or previous, while something is open"),
    ("Tab", "Switch between files and commands"),
    ("/", "Filter the list"),
    ("k  d  q", "Keep all, discard all, decide later"),
    ("Click", "Rows, tabs, buttons and keys"),
    ("Wheel", "Scroll what is under the mouse"),
    ("Shift+drag", "Select text to copy, in most terminals"),
];

impl View<'_> {
    /// Opens a box, and returns the area inside. Nothing below it can be reached.
    fn open_box(&mut self, frame: &mut Frame, height: u16, title: &str, close: Target) -> Rect {
        let all = frame.area();
        let area = all.centered(
            Constraint::Length(70.min(all.width)),
            Constraint::Length(height.min(all.height)),
        );
        let block = self.block(true);
        let inner = block.inner(area);
        frame.render_widget(Clear, area);
        frame.render_widget(block, area);
        self.targets.push((all, Target::Nothing));
        let inner = Rect {
            x: inner.x + 2,
            width: inner.width - 4,
            ..inner
        };
        let strong = self.theme.plain().add_modifier(Modifier::BOLD);
        frame.render_widget(Span::styled(title.to_owned(), strong), inner);
        let place = (inner.right() - 1, inner.y);
        self.button(frame, place, " × ", self.theme.dim(), close);
        let line = Rect {
            y: inner.y + 1,
            height: 1,
            ..inner
        };
        self.rule(frame, line);
        Rect {
            y: inner.y + 2,
            height: inner.height - 2,
            ..inner
        }
    }

    fn rule(&self, frame: &mut Frame, area: Rect) {
        let line = "─".repeat(area.width.into());
        frame.render_widget(Span::styled(line, self.theme.border(false)), area);
    }

    pub(super) fn draw_question(&mut self, frame: &mut Frame, _: Rect) {
        let Some(question) = &mut self.question else {
            return;
        };
        question.since.get_or_insert_with(Instant::now);
        let is_keep = question.answer == Answer::Keep;
        let (typed, wrong) = (question.typed.clone(), question.wrong);
        let (back, ready) = (question.back, question.is_ready());
        let subject = self.subject;
        let theme = self.theme;
        let (title, what, project) = if is_keep {
            let what = "This writes all changes of the session to".to_owned();
            ("Keep all changes", what, subject.project.to_owned())
        } else {
            let id = subject.id;
            let what = format!("This deletes all changes of session {id} for good.");
            let project = format!("Nothing changes in {}", subject.project);
            ("Discard all changes", what, project)
        };
        let height = if is_keep { 10 } else { 13 };
        let area = self.open_box(frame, height, title, Target::No);
        let badge = format!(" {} ", subject.files);
        let place = Rect {
            y: area.y - 2,
            height: 1,
            width: area.width - 3,
            ..area
        };
        if width(&badge) + width(title) < usize::from(place.width) {
            let badge = Line::styled(badge, theme.badge()).right_aligned();
            let width = u16::try_from(badge.width()).unwrap_or(0);
            let place = Rect {
                x: place.right() - width,
                width,
                ..place
            };
            frame.render_widget(badge, place);
        }
        let mut rows = area.rows();
        let mut line = |frame: &mut Frame, line: Line| {
            if let Some(row) = rows.next() {
                frame.render_widget(line, row);
            }
        };
        line(frame, Line::default());
        line(frame, Line::styled(what, theme.plain()));
        let project = keep_end(&project, area.width.into());
        let strong = theme.accent().add_modifier(Modifier::BOLD);
        line(frame, Line::styled(project, strong));
        line(frame, Line::default());
        let mut y = area.y + 4;
        if !is_keep {
            let (help, style) = if wrong {
                let help = format!("That was not \"{WORD}\". Type it again, or press Esc.");
                (help, theme.warning())
            } else {
                (format!("Type \"{WORD}\" to confirm:"), theme.dim())
            };
            line(frame, Line::styled(help, style));
            let prompt = Line::from(vec![
                Span::styled("> ", theme.accent()),
                Span::styled(typed.clone(), theme.plain()),
            ]);
            line(frame, prompt);
            let after = u16::try_from(typed.len()).unwrap_or(0);
            frame.set_cursor_position((area.x + 2 + after, area.y + 5));
            y += 3;
        }
        let word = if is_keep { "Keep all" } else { "Discard all" };
        // The arrow is on the button that Enter presses.
        let (yes, no) = if back {
            (format!("  {word}  "), "  Cancel ↵ ")
        } else {
            (format!("  {word} ↵ "), "  Cancel  ")
        };
        let style = match (is_keep, back, ready) {
            (true, false, _) => theme.active_button(),
            (false, _, true) => theme.active_danger(),
            _ => theme.button(),
        };
        let x = area.right() - u16::try_from(width(&yes)).unwrap_or(0);
        self.button(frame, (x, y), &yes, style, Target::Yes);
        let style = if back {
            theme.active_button()
        } else {
            theme.button()
        };
        let x = x - 2 - u16::try_from(width(no)).unwrap_or(0);
        self.button(frame, (x, y), no, style, Target::No);
    }

    pub(super) fn draw_help(&mut self, frame: &mut Frame, _: Rect) {
        if !self.helping {
            return;
        }
        let close = Target::Key(KeyCode::Esc);
        let height = HELP.len() as u16 + 4;
        let area = self.open_box(frame, height, "Keys and mouse", close);
        for ((keys, text), row) in HELP.iter().zip(area.rows()) {
            let strong = self.theme.accent().add_modifier(Modifier::BOLD);
            let line = Line::from(vec![
                Span::styled(format!("{keys:<12}"), strong),
                Span::styled(*text, self.theme.plain()),
            ]);
            frame.render_widget(line, row);
        }
    }
}
