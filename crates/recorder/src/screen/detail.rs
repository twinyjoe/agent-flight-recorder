//! What the right side shows for a row. A thread prepares it, because comparing
//! large files takes a moment.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, TryRecvError};

use ratatui::style::Style;
use ratatui::text::Span;
use recorder_core::changes::{Change, Kind, Node};
use recorder_core::diff::{self, Diff};
use recorder_core::display;
use recorder_core::history::{Entry, Outcome};
use recorder_core::summary::Row;

use super::Subject;
use crate::commands::{self, List};
use crate::report::{self, number};

/// More files of a folder than anyone reads.
const FILES_MAX: usize = 10_000;
/// Longer paths may not fit above the diff, so they are repeated in it.
const PATH_WIDTH: usize = 40;

#[derive(Debug, Default)]
pub struct Detail {
    pub lines: Vec<Line>,
    /// Added and removed lines, if the content was compared.
    pub counts: Option<(usize, usize)>,
}

#[derive(Debug)]
pub enum Line {
    Note(String),
    /// With the number of the argument that begins here.
    Argument(Option<usize>, String),
    /// Unchanged lines are left out here.
    Gap,
    Code(diff::Line),
}

/// What the view is missing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wanted {
    /// The selected row, if its detail is not there yet.
    pub detail: Option<usize>,
    /// The rows in the window, whose lines are to be counted.
    pub visible: Vec<usize>,
}

pub struct Done {
    pub row: usize,
    pub detail: Detail,
}

/// Prepares what the newest request asks for, until the other side is gone.
pub fn work(subject: &Subject, requests: &Receiver<Wanted>, results: &Sender<Done>) {
    let mut counted = vec![false; subject.rows.len()];
    let Ok(mut wanted) = requests.recv() else {
        return;
    };
    loop {
        loop {
            match requests.try_recv() {
                Ok(newer) => wanted = newer,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        let next = wanted.detail.take();
        let next = next.or_else(|| wanted.visible.iter().copied().find(|row| !counted[*row]));
        let Some(row) = next else {
            match requests.recv() {
                Ok(newer) => wanted = newer,
                Err(_) => return,
            }
            continue;
        };
        counted[row] = true;
        let detail = catch_unwind(AssertUnwindSafe(|| read(subject, &subject.rows[row])));
        let detail = detail.unwrap_or_else(|_| Detail {
            lines: vec![Line::Note(
                "This cannot be shown, because of a bug in the recorder.".into(),
            )],
            counts: None,
        });
        if results.send(Done { row, detail }).is_err() {
            return;
        }
    }
}

pub fn read(subject: &Subject, row: &Row) -> Detail {
    let mut detail = Detail::default();
    let label = report::label(row);
    if Span::raw(label.name.as_str()).width() > PATH_WIDTH {
        detail.note(label.name);
    }
    match row {
        Row::Group { path, .. } => {
            detail.note(label.notes.trim_matches([' ', '(', ')']).to_owned());
            detail.members(&subject.list.changes, path);
        }
        Row::Change(change) => {
            if !label.notes.is_empty() {
                let notes = label.notes.trim_start_matches(" (");
                detail.note(notes.strip_suffix(')').unwrap_or(notes).to_owned());
            }
            detail.change(subject, change);
        }
    }
    detail
}

/// Everything that the log has about a command, in lines of at most `room`
/// columns. Nothing is left out: a cut line continues on the next one.
pub fn command(list: &List, entry: &Entry, room: usize) -> Detail {
    let mut detail = Detail::default();
    let command = entry.command;
    let mut note = |text: String| {
        for line in fold(&text, room) {
            detail.note(line);
        }
    };
    let started = commands::clock(command.time);
    let result = match entry.result {
        Outcome::Unknown => "The log does not say how it ended".into(),
        Outcome::Replaced => "Its process went on to run the next program in the list".into(),
        result => format!("Result: {}", commands::result(result)),
    };
    let lasted = entry.lasted.map(commands::duration);
    let lasted = lasted.map_or(String::new(), |lasted| format!(" after {lasted}"));
    note(format!("{result}{lasted}. Started at {started}."));
    let cut = |cut| if cut { "..." } else { "" };
    let (folder, file) = (Path::new(&command.cwd.0), Path::new(&command.file.0));
    note(format!(
        "Folder: {}{}",
        cut(command.cwd_cut),
        display::path(folder)
    ));
    note(format!(
        "Program: {}{}",
        display::path(file),
        cut(command.file_cut)
    ));
    let (pid, parent) = (command.pid, command.parent);
    note(format!("Process: {pid}, started by {parent}"));
    if let Some(text) = list.written(entry) {
        note(String::new());
        note("Claude ran:".into());
        for line in text.as_bytes().split(|byte| *byte == b'\n') {
            note(format!("  {}", display::escape(OsStr::from_bytes(line))));
        }
    }
    note(String::new());
    if command.args_unreadable {
        note("The arguments are unknown.".into());
        return detail;
    }
    note("Arguments:".into());
    for (index, argument) in command.args.iter().enumerate() {
        let mut number = Some(index);
        for line in argument.0.as_bytes().split(|byte| *byte == b'\n') {
            for part in fold(&display::escape(OsStr::from_bytes(line)), room) {
                detail.lines.push(Line::Argument(number.take(), part));
            }
        }
    }
    if command.args_cut {
        detail.note("The rest was too long to be recorded.".into());
    }
    detail
}

/// Cuts a text into lines without leaving anything out.
fn fold(text: &str, room: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    let mut left = room;
    for part in Span::raw(text).styled_graphemes(Style::new()) {
        let width = Span::raw(part.symbol).width();
        if width > left {
            lines.push(String::new());
            left = room;
        }
        if let Some(line) = lines.last_mut() {
            line.push_str(part.symbol);
        }
        left = left.saturating_sub(width);
    }
    lines
}

impl Detail {
    fn note(&mut self, text: String) {
        self.lines.push(Line::Note(text));
    }

    fn files(&mut self, files: impl Iterator<Item = String>) {
        for (index, file) in files.enumerate() {
            if index == FILES_MAX {
                self.note(format!(
                    "Only the first {} are shown.",
                    number(index as u64)
                ));
                return;
            }
            self.note(file);
        }
    }

    fn members(&mut self, changes: &[Change], folder: &Path) {
        let members = changes.iter().filter(|c| c.path.starts_with(folder));
        let mut members = members.peekable();
        self.files(std::iter::from_fn(|| {
            loop {
                let change = members.next()?;
                // A new folder shows in the paths of its contents.
                let implied = change.kind == Kind::Added
                    && change.node == Node::Directory
                    && members
                        .peek()
                        .is_some_and(|next| next.path.starts_with(&change.path));
                if !implied {
                    return Some(report::describe(&Row::Change(change)));
                }
            }
        }));
    }

    fn change(&mut self, subject: &Subject, change: &Change) {
        if change.node == Node::Directory {
            self.folder(subject, change);
            return;
        }
        let diff = match diff::read(subject.old, subject.new, change) {
            Ok(diff) => diff,
            Err(error) => {
                let error = anyhow::Error::new(error);
                self.note(format!(
                    "Its content cannot be read: {}.",
                    error.root_cause()
                ));
                return;
            }
        };
        match diff {
            Diff::Text(text) => {
                self.counts = Some((text.added, text.removed));
                let compared = change.kind == Kind::Modified && change.was.is_none();
                if text.hunks.is_empty() {
                    let same = "The content is the same.";
                    let empty = "The file is empty.";
                    self.note(if compared { same } else { empty }.into());
                }
                for (index, hunk) in text.hunks.into_iter().enumerate() {
                    let starts_later = hunk.0.first().is_some_and(|line| line.number > 1);
                    if index > 0 || starts_later {
                        self.lines.push(Line::Gap);
                    }
                    for line in hunk.0 {
                        let (cut, unfinished) = (line.cut, line.unfinished);
                        self.lines.push(Line::Code(line));
                        if cut {
                            self.note("(the rest of this line is not shown)".into());
                        }
                        if unfinished {
                            self.note("(no line break at the end)".into());
                        }
                    }
                }
                if text.cut {
                    self.note(format!(
                        "The rest is not shown. In all, {} lines were added and {} removed.",
                        number(text.added as u64),
                        number(text.removed as u64)
                    ));
                }
            }
            Diff::Binary(old, new) => {
                self.note("Not a text file.".into());
                self.sizes(old, new);
            }
            Diff::Large(old, new) => {
                self.note("Too large to compare here.".into());
                self.sizes(old, new);
            }
            Diff::Link(old, new) => {
                let target = |path: &Path| format!("a link to {}", display::path(path));
                self.versions(old.as_deref().map(target), new.as_deref().map(target));
            }
            Diff::Nothing => {}
        }
    }

    fn sizes(&mut self, old: Option<u64>, new: Option<u64>) {
        let size = |size| format!("{} bytes", number(size));
        self.versions(old.map(size), new.map(size));
    }

    fn versions(&mut self, old: Option<String>, new: Option<String>) {
        for (title, text) in [("Before: ", old), ("After:  ", new)] {
            if let Some(text) = text {
                self.note(format!("{title}{text}"));
            }
        }
    }

    fn folder(&mut self, subject: &Subject, change: &Change) {
        if change.kind != Kind::Deleted {
            if change.kind == Kind::Added {
                self.note("A new, empty folder.".into());
            }
            return;
        }
        if change.files == 0 {
            self.note("It had no files.".into());
        }
        // One more, to know whether there are more.
        match diff::deleted_files(subject.old, &change.path, FILES_MAX + 1) {
            Ok(files) => self.files(
                files
                    .iter()
                    .map(|path| format!("D {}", display::path(path))),
            ),
            Err(error) => {
                let error = anyhow::Error::new(error);
                self.note(format!(
                    "Its files cannot be listed: {}.",
                    error.root_cause()
                ));
            }
        }
    }
}
