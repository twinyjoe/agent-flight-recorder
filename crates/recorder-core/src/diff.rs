//! What changed inside a file, prepared for display. Only reads, and never
//! follows a link.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

use nix::fcntl::{OFlag, openat};
use nix::sys::stat::Mode;
use similar::{DiffOp, TextDiffConfig};

use crate::changes::{Change, Kind, Node};
use crate::error::IoContext;
use crate::{Result, display, tree};

/// Larger files are not compared.
const SIZE_MAX: u64 = 2 * 1024 * 1024;
/// More lines than anyone reads. The rest is only counted.
const LINES_MAX: usize = 10_000;
/// Files that a program wrote can have everything in one line.
const LINE_LENGTH_MAX: usize = 2_000;
/// After that, the result is still right, but may be longer than necessary.
const TIME_MAX: Duration = Duration::from_millis(300);
/// Unchanged lines around a change.
const CONTEXT: usize = 3;

#[derive(Debug, PartialEq, Eq)]
pub enum Diff {
    Text(Text),
    /// The sizes before and after. Missing if there was no file.
    Binary(Option<u64>, Option<u64>),
    /// Like `Binary`, but not compared because of its size.
    Large(Option<u64>, Option<u64>),
    /// The targets before and after. Missing if there was no link.
    Link(Option<PathBuf>, Option<PathBuf>),
    /// A folder, pipe, socket or device. The change itself says everything.
    Nothing,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Text {
    /// Without any, the content is the same or empty.
    pub hunks: Vec<Hunk>,
    pub added: usize,
    pub removed: usize,
    /// Whether some hunks or lines are left out.
    pub cut: bool,
    /// The whole content before and after. The meaning of a line can depend on
    /// everything above it.
    pub sides: [Vec<u8>; 2],
}

/// Lines that follow each other.
#[derive(Debug, PartialEq, Eq)]
pub struct Hunk(pub Vec<Line>);

#[derive(Debug, PartialEq, Eq)]
pub struct Line {
    pub kind: LineKind,
    /// Counted from 1, in the old version if it is removed, else in the new one.
    pub number: usize,
    /// Safe to print.
    pub text: String,
    /// Whether the end of a long line is left out.
    pub cut: bool,
    /// Whether the file ends here, without a line break.
    pub unfinished: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Same,
    Added,
    Removed,
}

/// Compares the project's version of a change, as it is now, with the agent's.
pub fn read(project: &Path, upper: &Path, change: &Change) -> Result<Diff> {
    let path = &change.path;
    let old = match (change.kind, &change.was) {
        // What something else was before does not compare with what it is now.
        (Kind::Added, _) | (Kind::Modified, Some(_)) => None,
        (Kind::Modified | Kind::Deleted, _) => Some(project),
    };
    let new = (change.kind != Kind::Deleted).then_some(upper);
    match &change.node {
        Node::Directory | Node::Special => Ok(Diff::Nothing),
        Node::Symlink(target) => Ok(if change.kind == Kind::Deleted {
            Diff::Link(Some(target.clone()), None)
        } else {
            let old = old.map(|root| root.join(path));
            let old = old.map(|path| fs::read_link(&path).context("read", &path));
            Diff::Link(old.transpose()?, Some(target.clone()))
        }),
        Node::File => {
            let read = |root: Option<&Path>| {
                let content =
                    root.map(|root| content(root, path).context("read", &root.join(path)));
                content.transpose()
            };
            Ok(compare(read(old)?, read(new)?))
        }
    }
}

/// The files in a folder that the agent deleted, in order, at most `limit`.
pub fn deleted_files(project: &Path, folder: &Path, limit: usize) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut next = BinaryHeap::from([Reverse(folder.to_owned())]);
    while files.len() < limit
        && let Some(Reverse(path)) = next.pop()
    {
        let full = project.join(&path);
        match fs::symlink_metadata(&full) {
            Ok(metadata) if metadata.is_dir() => {
                for entry in fs::read_dir(&full).context("read", &full)? {
                    let name = entry.context("read", &full)?.file_name();
                    next.push(Reverse(path.join(name)));
                }
            }
            Ok(_) => files.push(path),
            // The user deleted it as well.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("read", &full),
        }
    }
    Ok(files)
}

struct Content {
    size: u64,
    /// Missing if it is too large.
    bytes: Option<Vec<u8>>,
}

fn content(root: &Path, path: &Path) -> io::Result<Content> {
    let root = OwnedFd::from(File::open(root)?);
    let (folder, name) = tree::place(&root, path)?;
    // Does not wait if a pipe has taken the file's place.
    let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC;
    let file = File::from(openat(&folder, name.as_c_str(), flags, Mode::empty())?);
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("it is no longer a file"));
    }
    let mut size = metadata.len();
    let mut bytes = Vec::new();
    if size <= SIZE_MAX {
        // It may grow meanwhile.
        file.take(SIZE_MAX + 1).read_to_end(&mut bytes)?;
        size = bytes.len() as u64;
    }
    let bytes = (size <= SIZE_MAX).then_some(bytes);
    Ok(Content { size, bytes })
}

fn compare(old: Option<Content>, new: Option<Content>) -> Diff {
    let size = |content: &Option<Content>| content.as_ref().map(|content| content.size);
    let sizes = (size(&old), size(&new));
    let bytes = |content: Option<Content>| match content {
        Some(content) => content.bytes,
        None => Some(Vec::new()),
    };
    let (Some(old), Some(new)) = (bytes(old), bytes(new)) else {
        return Diff::Large(sizes.0, sizes.1);
    };
    if old.contains(&0) || new.contains(&0) {
        return Diff::Binary(sizes.0, sizes.1);
    }
    let mut text = text(&old, &new);
    text.sides = [old, new];
    Diff::Text(text)
}

fn text(old: &[u8], new: &[u8]) -> Text {
    let split = |bytes| <[u8]>::split_inclusive(bytes, |byte| *byte == b'\n').collect::<Vec<_>>();
    let (old, new): (Vec<&[u8]>, Vec<&[u8]>) = (split(old), split(new));
    let diff = TextDiffConfig::default()
        .timeout(TIME_MAX)
        .indent_heuristic(true)
        .diff_slices(&old, &new);
    let mut text = Text::default();
    for op in diff.ops() {
        if !matches!(op, DiffOp::Equal { .. }) {
            text.removed += op.old_range().len();
            text.added += op.new_range().len();
        }
    }
    // Windows line endings are only worth showing if they are not everywhere.
    let mut ended = old.iter().chain(&new).filter(|line| line.ends_with(b"\n"));
    let hide_returns = ended.all(|line| line.ends_with(b"\r\n"));
    let line = |kind, lines: &[&[u8]], index: usize| {
        let bytes = lines[index];
        let ending: &[u8] = if hide_returns { b"\r\n" } else { b"\n" };
        let content = bytes.strip_suffix(ending).unwrap_or(bytes);
        let (text, cut) = display::line(content, LINE_LENGTH_MAX);
        Line {
            kind,
            number: index + 1,
            text,
            cut,
            unfinished: !bytes.ends_with(b"\n"),
        }
    };
    let mut left = LINES_MAX;
    for ops in diff.grouped_ops(CONTEXT) {
        let mut lines = Vec::new();
        for op in &ops {
            let removed = op.old_range().map(|i| (LineKind::Removed, &old, i));
            let added = op.new_range().map(|i| (LineKind::Added, &new, i));
            let same = op.new_range().map(|i| (LineKind::Same, &new, i));
            let is_same = matches!(op, DiffOp::Equal { .. });
            let changed = removed.chain(added).filter(|_| !is_same);
            for (kind, side, index) in same.filter(|_| is_same).chain(changed) {
                if left == 0 {
                    text.cut = true;
                    break;
                }
                left -= 1;
                lines.push(line(kind, side, index));
            }
        }
        if !lines.is_empty() {
            text.hunks.push(Hunk(lines));
        }
        if text.cut {
            break;
        }
    }
    text
}

#[cfg(test)]
mod tests;
