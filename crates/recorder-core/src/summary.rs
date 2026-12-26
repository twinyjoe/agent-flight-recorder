//! Shortens a change list for display. Folders that Git ignores, and Git's own
//! data, become one row each.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::changes::{Change, ChangeList, Kind, Node};
use crate::project::{Repository, repository};

const IGNORE_FILE: &str = ".gitignore";
/// Larger ignore files are not real ones.
const IGNORE_FILE_MAX: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Ignored,
    GitData,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Row<'a> {
    Change(&'a Change),
    Group {
        path: PathBuf,
        kind: Kind,
        files: u64,
        group: Group,
    },
}

/// `scratch` must not exist. It is used for a moment and removed again. If Git
/// is missing or fails, no folder counts as ignored.
pub fn rows<'a>(
    list: &'a ChangeList,
    project: &Path,
    upper: &Path,
    scratch: &Path,
) -> Vec<Row<'a>> {
    let ignored = ignored_directories(list, project, upper, scratch).unwrap_or_default();
    // It only ever holds copies made here.
    let _ = fs::remove_dir_all(scratch);
    group(&list.changes, &ignored)
}

fn group<'a>(changes: &'a [Change], ignored: &BTreeSet<PathBuf>) -> Vec<Row<'a>> {
    let mut rows = Vec::new();
    let mut rest = changes;
    while let Some((change, after)) = rest.split_first() {
        // The outermost folder wins.
        let folder = change.path.ancestors().filter_map(|path| {
            if path.file_name() == Some(OsStr::new(".git")) && *path != change.path {
                Some((path, Group::GitData))
            } else {
                ignored.contains(path).then_some((path, Group::Ignored))
            }
        });
        let Some((folder, group)) = folder.last() else {
            // A new folder shows in the paths of its contents.
            let implied = change.kind == Kind::Added
                && change.node == Node::Directory
                && after
                    .first()
                    .is_some_and(|next| next.path.starts_with(&change.path));
            if !implied {
                rows.push(Row::Change(change));
            }
            rest = after;
            continue;
        };
        let inside = rest
            .iter()
            .take_while(|c| c.path.starts_with(folder))
            .count();
        let (members, after) = rest.split_at(inside);
        if let [only] = members {
            rows.push(Row::Change(only));
        } else {
            let all = |kind| members.iter().all(|c| c.kind == kind);
            rows.push(Row::Group {
                path: folder.to_owned(),
                kind: [Kind::Added, Kind::Deleted]
                    .into_iter()
                    .find(|kind| all(*kind))
                    .unwrap_or(Kind::Modified),
                files: members.iter().map(|c| c.files).sum(),
                group,
            });
        }
        rest = after;
    }
    rows
}

/// Asks Git which folders with changes it ignores.
///
/// Git runs in a scratch repository that holds only copies of the ignore files,
/// as the agent left them, and of the project's index. So Git reads no settings
/// that the agent wrote, and the project is not touched.
fn ignored_directories(
    list: &ChangeList,
    project: &Path,
    upper: &Path,
    scratch: &Path,
) -> io::Result<BTreeSet<PathBuf>> {
    let mut levels: Vec<BTreeSet<&Path>> = Vec::new();
    for change in &list.changes {
        let is_directory = change.node == Node::Directory && change.kind != Kind::Deleted;
        let skip = usize::from(!is_directory);
        for path in change.path.ancestors().skip(skip) {
            let depth = path.components().count();
            if depth == 0 || path.components().any(|part| part.as_os_str() == ".git") {
                continue;
            }
            if levels.len() < depth {
                levels.resize_with(depth, BTreeSet::new);
            }
            if !levels[depth - 1].insert(path) {
                break; // The folders above were added with it.
            }
        }
    }

    // Ignore files above the project count too, up to the top of the repository.
    let repository = repository(project).ok().flatten();
    let top = match &repository {
        Some(Repository { top, .. }) => top.as_path(),
        None => project,
    };
    let below = project.strip_prefix(top).unwrap_or(Path::new(""));

    fs::create_dir_all(scratch.join(below))?;
    git(scratch).args(["init", "-q", "--template="]).status()?;
    for directory in below.ancestors().skip(1) {
        let name = directory.join(IGNORE_FILE);
        copy_plain(&top.join(&name), &scratch.join(&name), IGNORE_FILE_MAX)?;
    }
    copy_ignore_file(project, upper, scratch, below, Path::new(""))?;
    if let Some(Repository { data, .. }) = &repository {
        copy_plain(&data.join("index"), &scratch.join(".git/index"), u64::MAX)?;
        fs::create_dir_all(scratch.join(".git/info"))?;
        let exclude = Path::new("info/exclude");
        copy_plain(
            &data.join(exclude),
            &scratch.join(".git").join(exclude),
            IGNORE_FILE_MAX,
        )?;
    }

    let mut ignored = BTreeSet::new();
    // From the top down, so that nothing below an ignored folder is looked at.
    for level in levels {
        let level: Vec<&Path> = level
            .into_iter()
            .filter(|path| !path.ancestors().any(|above| ignored.contains(above)))
            .collect();
        for path in &level {
            fs::create_dir_all(scratch.join(below).join(path))?;
            copy_ignore_file(project, upper, scratch, below, path)?;
        }
        if !level.is_empty() {
            for path in check_ignore(scratch, below, &level)? {
                ignored.insert(path);
            }
        }
    }
    Ok(ignored)
}

/// Copies a folder's ignore file as it is after the session.
fn copy_ignore_file(
    project: &Path,
    upper: &Path,
    scratch: &Path,
    below: &Path,
    directory: &Path,
) -> io::Result<()> {
    let name = directory.join(IGNORE_FILE);
    let from_agent = upper.join(&name);
    let source = if fs::symlink_metadata(&from_agent).is_ok() {
        from_agent
    } else if is_real_directory(project, directory) {
        project.join(&name)
    } else {
        return Ok(());
    };
    copy_plain(&source, &scratch.join(below).join(&name), IGNORE_FILE_MAX)
}

/// Whether the path leads there without a link.
fn is_real_directory(root: &Path, path: &Path) -> bool {
    path.ancestors()
        .all(|path| fs::symlink_metadata(root.join(path)).is_ok_and(|m| m.is_dir()))
}

/// Copies a regular file. Anything else, or nothing, is left out.
fn copy_plain(from: &Path, to: &Path, max: u64) -> io::Result<()> {
    match fs::symlink_metadata(from) {
        Ok(metadata) if metadata.is_file() && metadata.len() <= max => {
            fs::write(to, fs::read(from)?)
        }
        _ => Ok(()),
    }
}

fn git(scratch: &Path) -> Command {
    let mut git = Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.as_bytes().starts_with(b"GIT_") {
            git.env_remove(name);
        }
    }
    git.args(["-c", "core.fsmonitor=false"])
        .env("GIT_DIR", scratch.join(".git"))
        .env("GIT_WORK_TREE", scratch)
        .current_dir(scratch)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    git
}

fn check_ignore(scratch: &Path, below: &Path, paths: &[&Path]) -> io::Result<Vec<PathBuf>> {
    let mut child = git(scratch)
        .args(["check-ignore", "-z", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(below.join(path).as_os_str().as_bytes());
        input.push(0);
    }
    let stdin = child.stdin.take();
    // Git answers while it reads, so write from another thread.
    let writer = std::thread::spawn(move || stdin.map(|mut stdin| stdin.write_all(&input)));
    let output = child.wait_with_output()?;
    let _ = writer.join();
    // 1 means that nothing is ignored.
    if !matches!(output.status.code(), Some(0 | 1)) {
        return Err(io::Error::other("git check-ignore failed"));
    }
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .filter_map(|path| Path::new(OsStr::from_bytes(path)).strip_prefix(below).ok())
        .map(Path::to_owned)
        .collect())
}
