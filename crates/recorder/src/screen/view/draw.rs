//! Draws the header, the lists, the details and the row of keys.

use std::ops::Range;

use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};
use recorder_core::changes::Kind;
use recorder_core::diff::LineKind;
use recorder_core::display;

use super::fit::{keep_end, keep_start, place, plain, width, wrap};
use super::{HEIGHT_MIN, List, Run, Tab, Target, View, WIDTH_BOTH, WIDTH_MIN};
use crate::commands::{DEPTH_MAX, HEADING, columns, duration};
use crate::report::{self, Label, letter, number};
use crate::screen::detail::{self, Detail};
use crate::screen::paint::{Pieces, Token};

/// From here on, there is room for a box around the title.
const HEIGHT_BOXED: u16 = 30;
const NAME: &str = "Agent Flight Recorder";

impl View<'_> {
    pub fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();
        self.targets.clear();
        self.too_small = area.width < WIDTH_MIN || area.height < HEIGHT_MIN;
        self.side_by_side = self.tab == Tab::Files && area.width >= WIDTH_BOTH;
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
        let boxed = area.height >= HEIGHT_BOXED;
        let [title, tabs, notes, main, keys] = area.layout(&Layout::vertical([
            Constraint::Length(if boxed { 3 } else { 1 }),
            Constraint::Length(1),
            Constraint::Length(height),
            Constraint::Min(0),
            Constraint::Length(1),
        ]));
        self.draw_title(frame, title, boxed);
        self.draw_tabs(frame, inside(tabs));
        let style = self.theme.warning().add_modifier(Modifier::BOLD);
        frame.render_widget(plain(notices).style(style), inside(notes));
        match self.tab {
            Tab::Files if self.side_by_side => {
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
        self.draw_keys(frame, inside(keys));
        self.draw_question(frame, area);
        self.draw_help(frame, area);
    }

    /// The command gives way first, because the rest identifies the session.
    fn draw_title(&self, frame: &mut Frame, area: Rect, boxed: bool) {
        let subject = self.subject;
        let mut area = inside(area);
        let mut name = String::new();
        if boxed {
            let outer = Rect {
                x: area.x - 1,
                width: area.width + 2,
                ..area
            };
            let block = self.block(false);
            area = inside(block.inner(outer));
            frame.render_widget(block, outer);
            name = format!("{NAME}  ");
        }
        let mut end = format!(" · {}", subject.project);
        let nanoseconds = |lasted: std::time::Duration| lasted.as_nanos().try_into();
        if let Some(Ok(lasted)) = subject.lasted.map(nanoseconds) {
            end.push_str(&format!(" · {}", duration(lasted)));
        }
        let start = format!("Session {}", subject.id);
        let all = usize::from(area.width);
        let needed = width(&start) + width(&end) + 3;
        if width(&name) + needed + width(&subject.command) > all {
            name.clear();
        }
        let room = all.saturating_sub(width(&name) + needed);
        let command = keep_start(&subject.command, room.max(10));
        let rest = keep_start(
            &format!(" · {command}{end}"),
            all.saturating_sub(width(&name) + width(&start)),
        );
        let strong = self.theme.plain().add_modifier(Modifier::BOLD);
        let blue = self.theme.accent().add_modifier(Modifier::BOLD);
        let line = Line::from(vec![
            Span::styled(name, strong),
            Span::styled(start, blue),
            Span::styled(rest, self.theme.dim()),
        ]);
        frame.render_widget(line, area);
    }

    /// The two views, and in a few words what happened.
    fn draw_tabs(&mut self, frame: &mut Frame, area: Rect) {
        let mut x = area.x;
        for (tab, name) in [(Tab::Files, "Files"), (Tab::Commands, "Commands")] {
            let style = if tab == self.tab {
                self.theme.active_button()
            } else {
                self.theme.badge()
            };
            // With few colours, it would not look like a button.
            let name = if tab == self.tab || self.theme.is_rich() {
                format!(" {name} ")
            } else {
                format!("[{name}]")
            };
            x = self.button(frame, (x, area.y), &name, style, Target::Tab(tab)) + 1;
        }
        let area = Rect {
            x: x + 1,
            width: area.right().saturating_sub(x + 1),
            ..area
        };
        let room = usize::from(area.width);
        let [long, short] = &self.commands;
        let files = &self.subject.files;
        let mut text = format!("{files} · {long}");
        if width(&text) > room {
            text = keep_start(&format!("{files} · {short}"), room);
        }
        frame.render_widget(Span::styled(text, self.theme.dim()), area);
    }

    /// Returns where it ends.
    pub(super) fn button(
        &mut self,
        frame: &mut Frame,
        (x, y): (u16, u16),
        text: &str,
        style: Style,
        target: Target,
    ) -> u16 {
        let width = u16::try_from(width(text)).unwrap_or(0);
        let area = Rect::new(x, y, width, 1).intersection(frame.area());
        frame.render_widget(Span::styled(text, style), area);
        self.targets.push((area, target));
        area.right()
    }

    /// The keys, without the less important ones if there is not enough room, and
    /// the buttons that end the review.
    fn draw_keys(&mut self, frame: &mut Frame, area: Rect) {
        let theme = self.theme;
        if self.filtering {
            let keys = [
                ("Enter", "done", KeyCode::Enter),
                ("Esc", "clear", KeyCode::Esc),
            ];
            let room = usize::from(area.width) - 9 - 25;
            let filter = display::escape(self.list().filter.as_ref());
            let filter = keep_end(&filter, room);
            let after = u16::try_from(8 + width(&filter)).unwrap_or(0);
            let line = Line::from(vec![
                Span::styled("Filter: ", theme.accent().add_modifier(Modifier::BOLD)),
                Span::styled(filter, theme.plain()),
            ]);
            frame.render_widget(line, area);
            let mut x = area.x + after + 4;
            for (key, name, code) in keys {
                x = self.hint(frame, (x, area.y), key, name, Some(code)) + 3;
            }
            frame.set_cursor_position((area.x + after, area.y));
            return;
        }
        let buttons = [
            ("k keep all", theme.active_button(), 'k'),
            ("d discard all", theme.danger(), 'd'),
            ("q decide later", theme.button(), 'q'),
        ];
        let needed: usize = buttons.iter().map(|(text, ..)| text.len() + 3).sum();
        let start = area.right() - needed as u16 + 1;
        let mut x = start;
        for (text, style, key) in buttons {
            let target = Target::Key(KeyCode::Char(key));
            x = self.button(frame, (x, area.y), &format!(" {text} "), style, target) + 1;
        }

        let key = |c| Some(KeyCode::Char(c));
        let list = self.list();
        let hints: &[(&str, &str, Option<KeyCode>)] = match (list.opened, list.filter.is_empty()) {
            (true, _) => &[
                ("Esc", "back", Some(KeyCode::Esc)),
                ("?", "help", key('?')),
                ("n", "next", key('n')),
                ("p", "previous", key('p')),
                ("Arrows", "scroll", None),
            ],
            (false, true) => &[
                ("Enter", "open", Some(KeyCode::Enter)),
                ("/", "filter", key('/')),
                ("?", "help", key('?')),
                ("Tab", "other view", Some(KeyCode::Tab)),
            ],
            (false, false) => &[
                ("Esc", "clear filter", Some(KeyCode::Esc)),
                ("Enter", "open", Some(KeyCode::Enter)),
                ("/", "filter", key('/')),
                ("?", "help", key('?')),
            ],
        };
        let mut x = area.x;
        for (key, name, code) in hints {
            let length = u16::try_from(key.len() + 1 + name.len()).unwrap_or(0);
            if x + length < start {
                x = self.hint(frame, (x, area.y), key, name, *code) + 2;
            }
        }
    }

    /// Returns where it ends.
    fn hint(
        &mut self,
        frame: &mut Frame,
        (x, y): (u16, u16),
        key: &str,
        name: &str,
        code: Option<KeyCode>,
    ) -> u16 {
        let strong = self.theme.plain().add_modifier(Modifier::BOLD);
        let line = Line::from(vec![
            Span::styled(key.to_owned(), strong),
            Span::styled(format!(" {name}"), self.theme.dim()),
        ]);
        let width = u16::try_from(line.width()).unwrap_or(0);
        let area = Rect::new(x, y, width, 1).intersection(frame.area());
        frame.render_widget(line, area);
        if let Some(code) = code {
            self.targets.push((area, Target::Key(code)));
        }
        area.right()
    }

    pub(super) fn block<'t>(&self, active: bool) -> Block<'t> {
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(self.theme.border(active))
    }

    fn titled<'t>(&self, title: &str, active: bool, place: Option<String>) -> Block<'t> {
        let style = if active {
            self.theme.accent().add_modifier(Modifier::BOLD)
        } else {
            self.theme.dim()
        };
        let mut block = self.block(active);
        if !title.is_empty() {
            block = block.title(Span::styled(format!(" {title} "), style));
        }
        match place {
            Some(place) => {
                let place = Span::styled(format!(" {place} "), self.theme.dim());
                block.title_bottom(Line::from(place).right_aligned())
            }
            None => block,
        }
    }

    /// The box around a list with `all` rows, of which `matches` fit the filter.
    fn list_block<'t>(&self, list: &List, title: &str, matches: usize, all: usize) -> Block<'t> {
        if list.filter.is_empty() {
            let place = place(list.first, list.height, list.rows.len());
            return self.titled(title, !list.opened, place);
        }
        let filter = keep_start(&display::escape(list.filter.as_ref()), 20);
        let place = format!("{} of {} match", number(matches as u64), number(all as u64));
        self.titled(
            &format!("{title} with \"{filter}\""),
            !list.opened,
            Some(place),
        )
    }

    /// Shows on the right border which part of everything is in the window.
    fn draw_bar(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        (first, height, all): (usize, usize, usize),
        target: Target,
    ) {
        let bar = Rect {
            x: area.right() - 1,
            y: area.y + 1,
            width: 1,
            height: area.height.saturating_sub(2),
        };
        let room = usize::from(bar.height);
        if all <= height || room == 0 {
            return;
        }
        let length = (room * height / all).clamp(1, room);
        let start = (room - length) * first / (all - height);
        for row in bar.rows().skip(start).take(length) {
            frame.render_widget(Span::styled("┃", self.theme.scrollbar()), row);
        }
        self.targets.push((bar, target));
    }

    fn draw_files(&mut self, frame: &mut Frame, area: Rect) {
        let all = self.subject.rows.len();
        self.files.fit(usize::from(area.height).saturating_sub(2));
        let list = &self.files;
        let block = self.list_block(list, "Files", list.rows.len(), all);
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
            let text = Span::styled(text, self.theme.dim());
            frame.render_widget(text, inside(inner));
        }
        self.reach_list(frame, area, inner);
    }

    /// Lets the mouse reach the rows of a list, which begin at the top of `inner`.
    fn reach_list(&mut self, frame: &mut Frame, area: Rect, inner: Rect) {
        self.targets.push((area, Target::List));
        let (first, height) = (self.list().first, self.list().height);
        let visible = self.list().visible().len();
        for (place, line) in inner.rows().take(visible).enumerate() {
            self.targets.push((line, Target::Row(first + place)));
        }
        let all = self.list().rows.len();
        self.draw_bar(frame, area, (first, height, all), Target::ListBar);
    }

    /// Marks the selected row, also for those who cannot see its colour.
    fn mark_selected(&self, frame: &mut Frame, line: Rect) {
        let style = self.theme.selected();
        frame.buffer_mut().set_style(line, style);
        let mark = Span::styled("▸", self.theme.accent());
        frame.render_widget(mark, line);
    }

    fn draw_runs(&mut self, frame: &mut Frame, area: Rect) {
        // Without the borders and the heading.
        self.runs.fit(usize::from(area.height).saturating_sub(3));
        let list = &self.runs;
        let (mut matches, mut all) = (list.rows.len(), 0);
        if let Ok(commands) = &self.subject.commands {
            let start = commands.shown.len();
            all = start + commands.other.as_ref().map_or(0, Vec::len);
            matches -= usize::from(list.rows.binary_search(&start).is_ok());
        }
        let block = self.list_block(list, "Commands", matches, all);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if list.rows.is_empty() {
            let text = match &self.subject.commands {
                Err("commands not recorded") => "The commands of this session were not recorded.",
                Err(_) => "The commands could not be read.",
                Ok(_) if all == 0 => "The log has no commands.",
                Ok(_) => "No command fits the filter.",
            };
            let text = Span::styled(text, self.theme.dim());
            frame.render_widget(text, inside(inner));
            return;
        }
        let [heading, rows] = inner.layout(&Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
        ]));
        let style = self.theme.dim().add_modifier(Modifier::BOLD);
        frame.render_widget(Span::styled(HEADING, style), heading);
        for (row, line) in list.visible().iter().zip(rows.rows()) {
            self.draw_run(frame, line, *row);
            if Some(*row) == list.row() {
                self.mark_selected(frame, line);
            }
        }
        self.reach_list(frame, area, rows);
    }

    fn draw_run(&self, frame: &mut Frame, area: Rect, row: usize) {
        let Ok(list) = &self.subject.commands else {
            return;
        };
        let theme = self.theme;
        let width = usize::from(area.width);
        let line = match self.run(row) {
            Some(Run::Command(entry)) => {
                let columns = columns(entry);
                let room = width.saturating_sub(self::width(&columns) + 2);
                // Leaves most of the room to the command, however deep it is.
                let indent = (2 * entry.depth.min(DEPTH_MAX)).min(room / 3);
                let text = keep_start(&list.describe(entry), room - indent);
                let style = if entry.result.is_failure() {
                    theme.bad()
                } else {
                    theme.dim()
                };
                // The program stands out from its arguments.
                let end = text.find(' ').unwrap_or(text.len());
                let (program, rest) = text.split_at(end);
                let mut strong = if program.starts_with('#') {
                    theme.plain()
                } else {
                    theme.accent()
                };
                if entry.depth == 0 {
                    strong = strong.add_modifier(Modifier::BOLD);
                }
                Line::from(vec![
                    Span::styled(columns, style),
                    Span::raw(format!("  {}", " ".repeat(indent))),
                    Span::styled(program.to_owned(), strong),
                    Span::styled(rest.to_owned(), theme.plain()),
                ])
            }
            Some(Run::Others) => {
                let sign = if self.unfolded || !self.runs.filter.is_empty() {
                    '-'
                } else {
                    '+'
                };
                let summary = list.summary_of_other("command").unwrap_or_default();
                let text = format!("  {sign} Claude Code itself: {summary}");
                Line::styled(keep_start(&text, width), theme.dim())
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
        let theme = self.theme;
        let Label { kind, name, notes } = report::label(&self.subject.rows[row]);
        let style = match kind {
            Kind::Added => theme.good(),
            Kind::Modified => theme.warning(),
            Kind::Deleted => theme.bad(),
        };
        let mut counts = Vec::new();
        if let Some(Some((added, removed))) = self.counts.get(&row) {
            for (sign, count, style) in [('+', *added, theme.good()), ('-', *removed, theme.bad())]
            {
                if count > 0 {
                    let text = format!(" {sign}{}", number(count as u64));
                    counts.push(Span::styled(text, style));
                }
            }
        }
        let counts = Line::from(counts).right_aligned();
        let room = usize::from(area.width).saturating_sub(counts.width() + 4);
        // The end of a path says more than its beginning.
        let text = keep_end(&name, room);
        let left = room - width(&text);
        let notes = if left > 3 {
            keep_start(&notes, left)
        } else {
            String::new()
        };
        let mut strong = theme.plain();
        if selected {
            strong = strong.add_modifier(Modifier::BOLD);
        }
        let start = folder(&text);
        let line = Line::from(vec![
            Span::raw("  "),
            Span::styled(
                format!("{} ", letter(kind)),
                style.add_modifier(Modifier::BOLD),
            ),
            Span::styled(text[..start].to_owned(), theme.dim()),
            Span::styled(text[start..].to_owned(), strong),
            Span::styled(notes, theme.dim()),
        ]);
        frame.render_widget(line, area);
        frame.render_widget(counts, area);
        if selected {
            self.mark_selected(frame, area);
        }
    }

    fn draw_detail(&mut self, frame: &mut Frame, area: Rect) {
        let height = usize::from(area.height).saturating_sub(2);
        self.detail_height = height;
        self.scroll(self.list().top);
        let list = self.list();
        let shown = self.shown_detail();
        let all = shown.map_or(0, |detail| detail.lines.len());
        let language = shown.and_then(|detail| detail.language);
        // Alone, it can also be closed with the mouse.
        let close = !self.side_by_side;
        let badge = language.map_or(0, |language| width(language) + 3);
        let room = usize::from(area.width).saturating_sub(4 + badge + if close { 4 } else { 0 });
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
        let (top, left, opened) = (list.top, list.left, list.opened);
        let mut block = self.titled(&title, opened, place(top, height, all));
        let mut right = Vec::new();
        if let Some(language) = language {
            right.push(Span::styled(format!(" {language} "), self.theme.badge()));
        }
        if close {
            right.push(Span::styled(" × ", self.theme.dim()));
        }
        if !right.is_empty() {
            block = block.title(Line::from(right).right_aligned());
        }
        if left > 0 {
            let place = format!(" from column {} ", left + 1);
            block = block.title_bottom(Line::styled(place, self.theme.dim()));
        }
        let inner = block.inner(area);
        frame.render_widget(block, area);
        self.more_right = match self.shown_detail() {
            Some(detail) => self.draw_lines(frame, inner, detail),
            None => {
                if self.list().row().is_some() {
                    let text = Span::styled("Reading...", self.theme.dim());
                    frame.render_widget(text, inner);
                }
                false
            }
        };
        self.targets.push((area, Target::Detail));
        if close {
            let cross = Rect::new(area.right() - 4, area.y, 3, 1);
            self.targets.push((cross, Target::Key(KeyCode::Esc)));
        }
        self.draw_bar(frame, area, (top, height, all), Target::DetailBar);
    }

    /// Returns whether some line goes on to the right.
    fn draw_lines(&self, frame: &mut Frame, area: Rect, detail: &Detail) -> bool {
        // Of all lines, so that the text does not jump while scrolling.
        let numbers = detail.lines.iter().filter_map(|line| match line {
            detail::Line::Code(code) => Some(code.line.number),
            detail::Line::Argument(number, _) => *number,
            _ => None,
        });
        let theme = self.theme;
        let (top, left) = (self.list().top, self.list().left);
        let digits = numbers.max().map(|number| number.to_string().len());
        let margin = digits.map_or(0, |digits| digits as u16 + 3);
        let digits = digits.unwrap_or(0);
        let mut more = false;
        let window = detail.lines.iter().skip(top);
        for (line, row) in window.zip(area.rows()) {
            let [before, text, mark] = row.layout(&Layout::horizontal([
                Constraint::Length(margin),
                Constraint::Min(0),
                // Says that a line goes on.
                Constraint::Length(1),
            ]));
            let mut number = Line::default();
            let content = match line {
                detail::Line::Note(note) => Line::styled(note.as_str(), theme.plain()),
                detail::Line::Field(name, value) => Line::from(vec![
                    Span::styled(format!("{name}: "), theme.dim()),
                    Span::styled(value.as_str(), theme.plain()),
                ]),
                detail::Line::Heading(name) => {
                    let style = theme.accent().add_modifier(Modifier::BOLD);
                    Line::styled(format!("{name}:"), style)
                }
                detail::Line::Argument(argument, text) => {
                    let argument = argument.map_or(String::new(), |number| number.to_string());
                    number = Line::styled(format!("{argument:>digits$}"), theme.dim());
                    Line::styled(text.as_str(), theme.plain())
                }
                detail::Line::Script(text, pieces) => {
                    let mut spans = self.coloured(text, pieces, None, LineKind::Same);
                    spans.insert(0, Span::raw("  "));
                    Line::from(spans)
                }
                detail::Line::Gap(lines) => {
                    let lines = match lines {
                        1 => "1 unchanged line".to_owned(),
                        lines => format!("{} unchanged lines", number_of(*lines)),
                    };
                    let text = format!("··· {lines} ");
                    let dots = usize::from(row.width).saturating_sub(width(&text));
                    let text = Span::styled(text + &"·".repeat(dots), theme.dim());
                    frame.render_widget(text, row);
                    continue;
                }
                detail::Line::Code(code) => {
                    let kind = code.line.kind;
                    let sign = match kind {
                        LineKind::Same => ' ',
                        LineKind::Added => '+',
                        LineKind::Removed => '-',
                    };
                    let [style, signed] = theme.line(kind);
                    frame.buffer_mut().set_style(row, style);
                    let text = format!("{:>digits$} {sign} ", code.line.number);
                    number = Line::styled(text, signed);
                    let changed = code.changed.as_ref();
                    Line::from(self.coloured(&code.line.text, &code.pieces, changed, kind))
                }
            };
            if content.width() > left + usize::from(text.width) {
                more = true;
                frame.render_widget(Span::styled("›", theme.scrollbar()), mark);
            }
            let left = u16::try_from(left).unwrap_or(u16::MAX);
            frame.render_widget(number, before);
            frame.render_widget(Paragraph::new(content).scroll((0, left)), text);
        }
        more
    }

    /// A text with the colours of its parts, and with the part that has changed.
    fn coloured<'t>(
        &self,
        text: &'t str,
        pieces: &Pieces,
        changed: Option<&Range<usize>>,
        kind: LineKind,
    ) -> Vec<Span<'t>> {
        let [base, _] = self.theme.line(kind);
        let mut spans = Vec::new();
        let mut start = 0;
        let unknown = (text.len(), Token::Text);
        for (end, token) in pieces.iter().chain([&unknown]) {
            let style = base.patch(self.theme.token(*token, kind));
            let end = (*end).min(text.len());
            while start < end {
                let (next, is_changed) = match changed {
                    Some(range) if start < range.start => (range.start.min(end), false),
                    Some(range) if start < range.end => (range.end.min(end), true),
                    _ => (end, false),
                };
                // Both come from the same text, so this only fails with a bug.
                let Some(part) = text.get(start..next) else {
                    return vec![Span::styled(text, base)];
                };
                let style = if is_changed {
                    style.patch(self.theme.changed(kind))
                } else {
                    style
                };
                spans.push(Span::styled(part, style));
                start = next;
            }
        }
        spans
    }
}

fn number_of(lines: usize) -> String {
    number(lines as u64)
}

/// Where the folder in a path ends, and the name begins.
fn folder(path: &str) -> usize {
    let inside = path.strip_suffix('/').unwrap_or(path);
    inside.rfind('/').map_or(0, |slash| slash + 1)
}

/// Leaves a column free on both sides.
fn inside(area: Rect) -> Rect {
    Rect {
        x: area.x + 1,
        width: area.width.saturating_sub(2),
        ..area
    }
}
