//! The plain-text change list.

use std::io::{self, Write};
use std::path::Path;

use recorder_core::changes::{Change, ChangeList, Kind, Node};
use recorder_core::display;
use recorder_core::keep::{Conflict, Kept, Reason};
use recorder_core::summary::{Group, Row};

/// Prints what the session changed, at most `limit` rows of it.
pub fn print(
    out: &mut impl Write,
    id: &str,
    list: &ChangeList,
    rows: &[Row],
    limit: usize,
) -> io::Result<()> {
    let end = if rows.is_empty() { "." } else { ":" };
    writeln!(out, "{}{end}", total(list))?;
    for row in rows.iter().take(limit) {
        writeln!(out, "  {}", describe(row))?;
    }
    if let Some(more @ 1..) = rows.len().checked_sub(limit) {
        writeln!(
            out,
            "  ... and {} more. See `recorder review {id}`.",
            number(more as u64)
        )?;
    }
    for path in &list.unreadable {
        writeln!(
            out,
            "Could not read {}, so changes in it are missing here.",
            display::path(path)
        )?;
    }
    Ok(())
}

/// Says in a few words how much changed.
pub fn total(list: &ChangeList) -> String {
    match list.changes.iter().map(|change| change.files).sum() {
        _ if list.changes.is_empty() => "No file changes".into(),
        0 => "Only folders changed".into(),
        files => format!("{} changed", count(files)),
    }
}

/// Lists why a session cannot be kept as it is.
pub fn conflicts(out: &mut impl Write, conflicts: &[Conflict]) -> io::Result<()> {
    let show = |out: &mut dyn Write, title: &str, reason| {
        let mut paths = conflicts.iter().filter(|c| c.reason == reason).peekable();
        if paths.peek().is_some() {
            writeln!(out, "{title}")?;
        }
        paths.try_for_each(|conflict| writeln!(out, "  {}", name(&conflict.path)))
    };
    show(
        out,
        "These also changed outside the session. To keep the session, first move your version \
         somewhere else:",
        Reason::Changed,
    )?;
    show(
        out,
        "The agent worked on these, but they are no longer in your project. You may have deleted \
         them:",
        Reason::Missing,
    )?;
    show(
        out,
        "The agent changed the mode of these folders, and something else in them changed too:",
        Reason::FolderMode,
    )
}

pub fn kept(out: &mut impl Write, id: &str, project: &str, kept: &Kept) -> io::Result<()> {
    writeln!(out, "Kept the changes of session {id} in {project}.")?;
    for path in &kept.special {
        let path = name(path);
        writeln!(out, "Not kept: {path}, a pipe, socket or device.")?;
    }
    for path in &kept.attributes {
        let path = name(path);
        writeln!(out, "Kept without its extended attributes: {path}")?;
    }
    if let Some(error) = &kept.leftover {
        writeln!(
            out,
            "Old versions are still in {project}/.recorder-{id}: {error}. The next `recorder run` \
             or `recorder review` tries again."
        )?;
    }
    Ok(())
}

fn name(path: &Path) -> String {
    if path.as_os_str().is_empty() {
        "the project folder itself".into()
    } else {
        display::path(path)
    }
}

/// A row in parts. Everything in it is safe to print.
pub struct Label {
    pub kind: Kind,
    pub name: String,
    /// What there is to say apart from the name, in brackets, or nothing.
    pub notes: String,
}

pub fn describe(row: &Row) -> String {
    let Label { kind, name, notes } = label(row);
    format!("{} {name}{notes}", letter(kind))
}

pub fn label(row: &Row) -> Label {
    match row {
        Row::Group {
            path,
            kind,
            files,
            group,
        } => {
            let reason = match group {
                Group::Ignored => "ignored by Git",
                Group::GitData => "Git data",
            };
            Label {
                kind: *kind,
                name: format!("{}/", display::path(path)),
                notes: format!(" ({}, {reason})", count(*files)),
            }
        }
        Row::Change(change) => label_change(change),
    }
}

fn label_change(change: &Change) -> Label {
    let mut text = String::new();
    if change.path.as_os_str().is_empty() {
        text.push('.');
    }
    text.push_str(&display::path(&change.path));
    let mut notes = Vec::new();
    match &change.node {
        Node::File => {}
        Node::Directory => {
            text.push('/');
            if change.kind == Kind::Deleted {
                notes.push(count(change.files));
            }
        }
        Node::Symlink(target) => text.push_str(&format!(" -> {}", display::path(target))),
        Node::Special => notes.push("a pipe, socket or device, which cannot be kept".into()),
    }
    if let Some(was) = &change.was {
        let was = match was {
            Node::File => "a file",
            Node::Directory => "a folder",
            Node::Symlink(_) => "a link",
            Node::Special => "a pipe, socket or device",
        };
        notes.push(format!("was {was}"));
    }
    if let Some((old, new)) = change.mode {
        notes.push(format!("mode {old:03o} to {new:03o}"));
    }
    Label {
        kind: change.kind,
        name: text,
        notes: if notes.is_empty() {
            String::new()
        } else {
            format!(" ({})", notes.join(", "))
        },
    }
}

pub fn letter(kind: Kind) -> char {
    match kind {
        Kind::Added => 'A',
        Kind::Modified => 'M',
        Kind::Deleted => 'D',
    }
}

pub fn count(files: u64) -> String {
    let word = if files == 1 { "file" } else { "files" };
    format!("{} {word}", number(files))
}

/// Groups digits by three: 1,204.
pub fn number(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// Treats a closed pipe, as in `recorder review | head`, as a normal end.
pub fn ignore_closed_pipe(result: anyhow::Result<()>) -> anyhow::Result<()> {
    match result {
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe) =>
        {
            Ok(())
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_grouped() {
        let shown = [0, 999, 1204, 1_000_000].map(number);
        assert_eq!(shown, ["0", "999", "1,204", "1,000,000"]);
        assert_eq!(count(1), "1 file");
    }
}
