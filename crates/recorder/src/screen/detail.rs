//! What the right side shows for a row. A thread prepares it, because comparing
//! large files takes a moment.

use std::ffi::OsStr;
use std::ops::Range;
use std::os::unix::ffi::OsStrExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, TryRecvError};

use ratatui::style::Style;
use ratatui::text::Span;
use recorder_core::changes::{Change, Kind, Node};
use recorder_core::diff::{self, Diff, LineKind};
use recorder_core::display;
use recorder_core::history::{Entry, Outcome};
use recorder_core::summary::Row;

use super::Subject;
use super::paint::{self, Painter, Pieces};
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
    /// If the colours of its code are known, or will be.
    pub language: Option<&'static str>,
    /// Whether some of them are not there yet.
    pub unpainted: bool,
}

#[derive(Debug)]
pub enum Line {
    Note(String),
    /// What a value is, and the start of it.
    Field(&'static str, String),
    Heading(&'static str),
    /// With the number of the argument that begins here.
    Argument(Option<usize>, String),
    /// A line of a shell command, and its colours.
    Script(String, Pieces),
    /// That many unchanged lines are left out here.
    Gap(usize),
    Code(Code),
}

#[derive(Debug)]
pub struct Code {
    pub line: diff::Line,
    /// Its colours. Empty if they are not known.
    pub pieces: Pieces,
    /// The part that differs from the line that it replaces, if they are similar.
    pub changed: Option<Range<usize>>,
}

/// What the view is missing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wanted {
    /// The selected row, if its detail is not there yet.
    pub detail: Option<usize>,
    /// The selected row, if the colours of its detail are not complete.
    pub colours: Option<usize>,
    /// The rows in the window, whose lines are to be counted.
    pub visible: Vec<usize>,
}

pub enum Done {
    Detail(usize, Detail),
    /// The colours of some lines of a detail, and whether these are the last.
    Colours(usize, Vec<(usize, Pieces)>, bool),
}

/// Prepares what the newest request asks for, until the other side is gone.
pub fn work(subject: &Subject, requests: &Receiver<Wanted>, results: &Sender<Done>) {
    let mut counted = vec![false; subject.rows.len()];
    let mut painter: Option<Painter> = None;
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
        let selected = wanted.detail.take();
        let next = selected.or_else(|| wanted.visible.iter().copied().find(|row| !counted[*row]));
        // Colours come last, because everything can be read without them.
        let result = if let Some(row) = next {
            counted[row] = true;
            let detail = catch_unwind(AssertUnwindSafe(|| read(subject, row)));
            let (detail, colours) = detail.unwrap_or_else(|_| (Detail::broken(), None));
            if selected.is_some() {
                painter = colours;
            }
            Done::Detail(row, detail)
        } else if let Some(row) = wanted.colours {
            let current = painter.as_mut().filter(|painter| painter.row == row);
            let step = current.map(|painter| {
                let step = catch_unwind(AssertUnwindSafe(|| painter.step()));
                step.map(|lines| (lines, painter.is_done()))
            });
            match step {
                Some(Ok((lines, done))) => {
                    if done {
                        wanted.colours = None;
                    }
                    Done::Colours(row, lines, done)
                }
                // They are not worth more than leaving the code as it is.
                Some(Err(_)) => {
                    wanted.colours = None;
                    Done::Colours(row, Vec::new(), true)
                }
                // Another row was selected meanwhile.
                None => {
                    wanted.detail = Some(row);
                    continue;
                }
            }
        } else {
            match requests.recv() {
                Ok(newer) => wanted = newer,
                Err(_) => return,
            }
            continue;
        };
        if results.send(result).is_err() {
            return;
        }
    }
}

/// Reads what is to be shown for a row, and prepares its colours.
pub fn read(subject: &Subject, index: usize) -> (Detail, Option<Painter>) {
    let row = &subject.rows[index];
    let mut detail = Detail::default();
    let mut painter = None;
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
            if let Some(sides) = detail.change(subject, change) {
                let newest = sides.iter().rev().find(|side| !side.is_empty());
                let content = newest.map_or(&[][..], Vec::as_slice);
                if let Some(language) = paint::language(&change.path, content) {
                    detail.language = Some(paint::name(language));
                    let lines = Painter::new(index, sides, language, &detail.lines);
                    detail.unpainted = !lines.is_done();
                    painter = Some(lines);
                }
            }
        }
    }
    (detail, painter)
}

/// Everything that the log has about a command, in lines of at most `room`
/// columns. Nothing is left out: a cut line continues on the next one.
pub fn command(list: &List, entry: &Entry, room: usize) -> Detail {
    let mut detail = Detail::default();
    let command = entry.command;
    let mut field = |name: &'static str, text: String| {
        let mut lines = fold(&text, room.saturating_sub(name.len() + 2)).into_iter();
        let first = lines.next().unwrap_or_default();
        detail.lines.push(Line::Field(name, first));
        lines.for_each(|line| detail.note(line));
    };
    let started = commands::clock(command.time);
    let result = match entry.result {
        Outcome::Unknown => "The log does not say how it ended".into(),
        Outcome::Replaced => "Its process went on to run the next program in the list".into(),
        result => commands::result(result),
    };
    let lasted = entry.lasted.map(commands::duration);
    let lasted = lasted.map_or(String::new(), |lasted| format!(" after {lasted}"));
    field("Result", format!("{result}{lasted}. Started at {started}."));
    let cut = |cut| if cut { "..." } else { "" };
    let (folder, file) = (Path::new(&command.cwd.0), Path::new(&command.file.0));
    let folder = format!("{}{}", cut(command.cwd_cut), display::path(folder));
    field("Folder", folder);
    let file = format!("{}{}", display::path(file), cut(command.file_cut));
    field("Program", file);
    let (pid, parent) = (command.pid, command.parent);
    field("Process", format!("{pid}, started by {parent}"));
    if let Some(text) = list.written(entry) {
        detail.note(String::new());
        detail.lines.push(Line::Heading("Claude ran"));
        detail.script(text.as_bytes(), room.saturating_sub(2));
    }
    detail.note(String::new());
    if command.args_unreadable {
        detail.note("The arguments are unknown.".into());
        return detail;
    }
    detail.lines.push(Line::Heading("Arguments"));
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

/// The part of two lines that is different. Without one if they have too little in
/// common to be versions of the same line.
fn difference(old: &str, new: &str) -> Option<[Range<usize>; 2]> {
    let same = |pairs: &mut dyn Iterator<Item = (char, char)>| {
        let same = pairs.take_while(|(a, b)| a == b);
        same.fold((0, 0), |(bytes, visible), (c, _)| {
            let is_visible = usize::from(!c.is_whitespace());
            (bytes + c.len_utf8(), visible + is_visible)
        })
    };
    let (start, before) = same(&mut old.chars().zip(new.chars()));
    let (old_rest, new_rest) = (&old[start..], &new[start..]);
    let (end, after) = same(&mut old_rest.chars().rev().zip(new_rest.chars().rev()));
    let longest = old.trim().chars().count().max(new.trim().chars().count());
    if 3 * (before + after) < longest {
        return None;
    }
    // Whole words are easier to read.
    let in_word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let mut ranges = [start..old.len() - end, start..new.len() - end];
    let texts = [old, new];
    let splits = |ranges: &[Range<usize>; 2], place: fn(&Range<usize>) -> usize| {
        let mut sides = texts.iter().zip(ranges);
        sides.any(|(text, range)| {
            let (before, after) = text.split_at(place(range));
            in_word(before.chars().next_back()) && in_word(after.chars().next())
        })
    };
    while splits(&ranges, |range| range.start) {
        let last = old[..ranges[0].start].chars().next_back();
        let step = last.map_or(0, char::len_utf8);
        ranges.iter_mut().for_each(|range| range.start -= step);
    }
    while splits(&ranges, |range| range.end) {
        let next = old[ranges[0].end..].chars().next();
        let step = next.map_or(0, char::len_utf8);
        ranges.iter_mut().for_each(|range| range.end += step);
    }
    Some(ranges)
}

/// Marks what is different in lines that replace the same number of others.
fn mark_differences(lines: &mut [Line]) {
    let kind = |line: &Line| match line {
        Line::Code(code) => Some(code.line.kind),
        _ => None,
    };
    let mut rest = lines;
    while !rest.is_empty() {
        let count = |lines: &[Line], wanted| {
            let lines = lines.iter().take_while(|line| kind(line) == Some(wanted));
            lines.count()
        };
        let removed = count(rest, LineKind::Removed);
        let added = count(&rest[removed..], LineKind::Added);
        let (group, after) = rest.split_at_mut((removed + added).max(1));
        rest = after;
        if removed != added {
            continue;
        }
        let (old, new) = group.split_at_mut(removed);
        for pair in old.iter_mut().zip(new) {
            if let (Line::Code(old), Line::Code(new)) = pair
                && let Some([was, is]) = difference(&old.line.text, &new.line.text)
            {
                (old.changed, new.changed) = (Some(was), Some(is));
            }
        }
    }
}

impl Detail {
    fn broken() -> Self {
        let text = "This cannot be shown, because of a bug in the recorder.";
        Self {
            lines: vec![Line::Note(text.into())],
            ..Self::default()
        }
    }

    /// Adds the colours of some of its lines.
    pub fn paint(&mut self, lines: Vec<(usize, Pieces)>) {
        for (index, pieces) in lines {
            if let Some(Line::Code(code)) = self.lines.get_mut(index) {
                code.pieces = pieces;
            }
        }
    }

    /// Adds a shell command. A long line continues on the next one.
    fn script(&mut self, text: &[u8], room: usize) {
        let mut colours = paint::command(text).into_iter();
        for line in text.split(|byte| *byte == b'\n') {
            let pieces = colours.next().unwrap_or_default();
            let mut start = 0;
            for part in fold(&display::line(line, usize::MAX).0, room) {
                let end = start + part.len();
                let inside = pieces.iter().filter(|(piece, _)| *piece > start);
                let inside = inside.map(|(piece, token)| (piece - start, *token));
                self.lines.push(Line::Script(part, inside.collect()));
                start = end;
            }
        }
    }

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

    /// Returns the content before and after, if it is a text.
    fn change(&mut self, subject: &Subject, change: &Change) -> Option<[Vec<u8>; 2]> {
        if change.node == Node::Directory {
            self.folder(subject, change);
            return None;
        }
        let diff = match diff::read(subject.old, subject.new, change) {
            Ok(diff) => diff,
            Err(error) => {
                let error = anyhow::Error::new(error);
                self.note(format!(
                    "Its content cannot be read: {}.",
                    error.root_cause()
                ));
                return None;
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
                // The number of the last line in the new version.
                let mut last = 0;
                for hunk in text.hunks {
                    if let Some(first) = hunk.0.first()
                        && first.number > last + 1
                    {
                        self.lines.push(Line::Gap(first.number - last - 1));
                    }
                    let start = self.lines.len();
                    for line in hunk.0 {
                        if line.kind != LineKind::Removed {
                            last = line.number;
                        }
                        self.lines.push(Line::Code(Code {
                            line,
                            pieces: Pieces::new(),
                            changed: None,
                        }));
                    }
                    mark_differences(&mut self.lines[start..]);
                }
                self.explain_ends();
                if text.cut {
                    self.note(format!(
                        "The rest is not shown. In all, {} lines were added and {} removed.",
                        number(text.added as u64),
                        number(text.removed as u64)
                    ));
                }
                return Some(text.sides);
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
        None
    }

    /// Says below a line what is special about its end.
    fn explain_ends(&mut self) {
        for line in std::mem::take(&mut self.lines) {
            let (mut cut, mut unfinished) = (false, false);
            if let Line::Code(code) = &line {
                (cut, unfinished) = (code.line.cut, code.line.unfinished);
            }
            self.lines.push(line);
            if cut {
                self.note("(the rest of this line is not shown)".into());
            }
            if unfinished {
                self.note("(no line break at the end)".into());
            }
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn the_part_that_differs_is_found() {
        let parts = |old: &str, new: &str| {
            let [was, is] = difference(old, new)?;
            Some((old[was].to_owned(), new[is].to_owned()))
        };
        let found = |old, new| Some((String::from(old), String::from(new)));
        assert_eq!(parts("f(a);", "f(a, b);"), found("", ", b"));
        assert_eq!(parts("sum(40);", "sum(41);"), found("40", "41"));
        assert_eq!(
            parts("let total = 1;", "let tax = 1;"),
            found("total", "tax")
        );
        assert_eq!(parts("let a_b = 1;", "let c_b = 1;"), found("a_b", "c_b"));
        assert_eq!(parts("say(ü日)", "say(ö日)"), found("ü日", "ö日"));
        assert_eq!(parts("aaaa", "aaa"), found("aaaa", "aaa"));
        assert_eq!(parts("same", "same"), found("", ""));
        assert_eq!(parts("    return x;", "    if y {"), None);
    }
}
