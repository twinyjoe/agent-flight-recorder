//! The plain-text change list.

use std::io::{self, Write};
use std::path::Path;

use recorder_core::changes::{self, Change, Kind, Node};
use recorder_core::display;
use recorder_core::keep::{Conflict, Kept, Reason};
use recorder_core::session::Session;
use recorder_core::summary::{Group, Row, rows};

/// Prints what the session changed, at most `limit` rows of it. Returns whether
/// anything did.
pub fn print(out: &mut impl Write, session: &Session, limit: usize) -> anyhow::Result<bool> {
    let project = Path::new(&session.meta().project.0);
    let list = changes::read(project, &session.upper())?;
    let rows = rows(&list, project, &session.upper(), &session.scratch());
    let files = list.changes.iter().map(|change| change.files).sum();
    match (rows.len(), files) {
        (0, _) => writeln!(out, "No file changes.")?,
        (_, 0) => writeln!(out, "Only folders changed:")?,
        _ => writeln!(out, "{} changed:", count(files))?,
    }
    for row in rows.iter().take(limit) {
        writeln!(out, "  {}", describe(row))?;
    }
    if let Some(more @ 1..) = rows.len().checked_sub(limit) {
        let id = &session.meta().id;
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
    Ok(!list.is_empty())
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

fn describe(row: &Row) -> String {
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
            let path = display::path(path);
            format!("{} {path}/ ({}, {reason})", letter(*kind), count(*files))
        }
        Row::Change(change) => describe_change(change),
    }
}

fn describe_change(change: &Change) -> String {
    let mut text = format!("{} ", letter(change.kind));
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
    if !notes.is_empty() {
        text.push_str(&format!(" ({})", notes.join(", ")));
    }
    text
}

fn letter(kind: Kind) -> char {
    match kind {
        Kind::Added => 'A',
        Kind::Modified => 'M',
        Kind::Deleted => 'D',
    }
}

fn count(files: u64) -> String {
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
