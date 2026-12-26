//! Writes a session's changes to the project. No other code does.
//!
//! New entries are first copied to a staging directory in the project and
//! flushed to disk. Then each is moved into place in one step, and what it
//! replaces moves to the staging directory. Nothing is deleted until all of it
//! is done, so a keep that fails can put everything back.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::CString;
use std::fs;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use nix::errno::Errno;
use nix::fcntl::{AT_FDCWD, OFlag, RenameFlags, renameat2};
use nix::sys::stat::{FileStat, Mode, mkdirat};
use nix::unistd::syncfs;

use crate::changes::{self, Change, ChangeList, Kind, Node, mode};
use crate::error::IoContext;
use crate::journal::{Entry, Journal, Known, Seen, Step};
use crate::session::{Session, State, Timestamp};
use crate::stage::{self, Copier};
use crate::tree::{self, OWNER, is_directory, is_gone, permissions};
use crate::{Error, Result, remove, sys};

#[derive(Debug)]
pub enum Outcome {
    Kept(Kept),
    /// Nothing was kept, and the project is as before.
    Conflicts(Vec<Conflict>),
}

#[derive(Debug, Default)]
pub struct Kept {
    /// Pipes, sockets and devices, which were left out.
    pub special: Vec<PathBuf>,
    /// Entries that were kept without their extended attributes.
    pub attributes: Vec<PathBuf>,
    /// Why old versions could not be deleted yet. The next start tries again.
    pub leftover: Option<Error>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub path: PathBuf,
    pub reason: Reason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// The project's version changed after the session started.
    Changed,
    /// The agent worked on an existing file that the project no longer has. The
    /// user may have deleted it.
    Missing,
    /// The agent changed the mode of a folder in which something else changed.
    /// The user may have changed the mode too.
    FolderMode,
}

impl Reason {
    /// Whether the user can decide to keep the change anyway.
    pub fn can_be_confirmed(self) -> bool {
        matches!(self, Self::Missing | Self::FolderMode)
    }
}

/// Keeps a pending session, or finishes a keep that was interrupted. With
/// `confirmed`, conflicts that the user can decide on do not stop it.
pub(crate) fn keep(session: &mut Session, confirmed: bool) -> Result<Outcome> {
    session.recover()?;
    session.check_alone()?;
    let (mut keep, special) = match session.meta().state {
        State::Applying => (Keep::resume(session)?, Vec::new()),
        State::Pending => match Keep::plan(session, confirmed)? {
            Ok((keep, special)) => (keep, special),
            Err(conflicts) => return Ok(Outcome::Conflicts(conflicts)),
        },
        from => {
            return Err(Error::Transition {
                from,
                to: State::Applying,
            });
        }
    };
    let mut signals = None;
    let result = (|| {
        let attributes = keep.stage()?;
        // Moving everything into place takes a moment. Ctrl-C would leave the
        // project half changed until the next review.
        signals = sys::ignore_keyboard_signals().ok();
        keep.apply()?;
        Ok(attributes)
    })();
    let outcome = match result {
        Ok(attributes) => keep.complete(session).map(|leftover| {
            Outcome::Kept(Kept {
                special,
                attributes,
                leftover,
            })
        }),
        Err(stop) => keep.undo(session).and_then(|()| match stop {
            Stop::Conflict(path) => Ok(Outcome::Conflicts(vec![Conflict {
                path,
                reason: Reason::Changed,
            }])),
            Stop::Error(source) => Err(Error::KeepUndone {
                source: Box::new(source),
            }),
        }),
    };
    if let Some(signals) = signals {
        // Nothing depends on Ctrl-C from here on.
        let _ = sys::restore_keyboard_signals(signals);
    }
    outcome
}

/// Puts the project back, if a keep was interrupted before it changed anything
/// or while it was being undone. Otherwise the user decides.
pub(crate) fn recover(session: &mut Session) -> Result<()> {
    let mut keep = Keep::resume(session)?;
    if keep.journal.staged.is_none() || keep.journal.undoing {
        keep.undo(session)?;
    }
    Ok(())
}

/// Deletes the old versions that a finished keep has put aside.
pub(crate) fn remove_stage(id: &str, project: &Path) -> Result<()> {
    let handle = match open_project(project) {
        // Moved or deleted since, and the old versions with it.
        Err(Error::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    let name = stage_name(id);
    let run = || -> io::Result<()> {
        if tree::stat_at(&handle, &name)?.is_none() {
            return Ok(());
        }
        // The agent may have made the project directory read-only.
        let top = nix::sys::stat::fstat(&handle)?;
        let is_open = permissions(&top) & OWNER == OWNER;
        if !is_open {
            tree::set_handle_mode(&handle, permissions(&top) | OWNER)?;
        }
        let result = remove::remove_directory(&handle, &name);
        if !is_open {
            tree::set_handle_mode(&handle, permissions(&top))?;
        }
        result
    };
    run().context("delete", &project.join(stage::name_path(&name)))
}

enum Stop {
    Conflict(PathBuf),
    Error(Error),
}

impl From<Error> for Stop {
    fn from(error: Error) -> Self {
        Self::Error(error)
    }
}

struct Keep {
    id: String,
    path: PathBuf,
    project: OwnedFd,
    upper: PathBuf,
    stage_name: CString,
    stage: Option<OwnedFd>,
    journal: Journal,
}

impl Keep {
    fn resume(session: &Session) -> Result<Self> {
        let journal = Journal::read(session.dir())?.ok_or_else(|| Error::Io {
            action: "read the journal in",
            path: session.dir().to_owned(),
            source: io::ErrorKind::NotFound.into(),
        })?;
        let mut keep = Self::new(session, journal)?;
        keep.stage = match keep.open_stage() {
            Err(Errno::ENOENT) => None,
            result => Some(result.map_err(keep.at("open", stage::name_path(&keep.stage_name)))?),
        };
        Ok(keep)
    }

    fn new(session: &Session, journal: Journal) -> Result<Self> {
        let path = PathBuf::from(&session.meta().project.0);
        Ok(Self {
            id: session.meta().id.clone(),
            project: open_project(&path)?,
            path,
            upper: session.upper(),
            stage_name: stage_name(&session.meta().id),
            stage: None,
            journal,
        })
    }

    /// Checks for conflicts, writes the journal and creates the staging
    /// directory. Also returns what cannot be kept.
    #[allow(clippy::type_complexity)]
    fn plan(
        session: &mut Session,
        confirmed: bool,
    ) -> Result<std::result::Result<(Self, Vec<PathBuf>), Vec<Conflict>>> {
        let known = Journal::read(session.dir())?.unwrap_or_default().known;
        let mut keep = Self::new(session, Journal::default())?;
        let stage_path = keep.path.join(stage::name_path(&keep.stage_name));
        let list = changes::read(&keep.path, &keep.upper)?;
        if let Some(path) = list.unreadable.first() {
            return Err(Error::Unreadable(path.clone()));
        }
        let taken = |change: &Change| change.path.starts_with(stage::name_path(&keep.stage_name));
        if list.changes.iter().any(taken) || fs::symlink_metadata(&stage_path).is_ok() {
            return Err(Error::StageTaken(stage_path));
        }

        let mut planner = Planner {
            keep: &keep,
            since: session.meta().started_at,
            known: &known,
            conflicts: Vec::new(),
            special: Vec::new(),
        };
        let (steps, parents) = planner.steps(&list)?;
        let Planner {
            mut conflicts,
            special,
            ..
        } = planner;
        if confirmed {
            conflicts.retain(|conflict| !conflict.reason.can_be_confirmed());
        }
        if !conflicts.is_empty() {
            return Ok(Err(conflicts));
        }

        keep.journal = Journal::create(session.dir(), known, parents, steps)?;
        checkpoint()?;
        session.set_state(State::Applying)?;
        // Again, for a session that started since. It checks for this one too.
        let created = checkpoint()
            .and_then(|()| session.check_alone())
            .and_then(|()| {
                mkdirat(&keep.project, keep.stage_name.as_c_str(), Mode::S_IRWXU)
                    .map_err(keep.at("create", stage::name_path(&keep.stage_name)))
            });
        if let Err(error) = created {
            // Whatever is there was made by somebody else.
            session.set_state(State::Pending)?;
            return Err(Error::KeepUndone {
                source: Box::new(error),
            });
        }
        keep.stage = Some(
            keep.open_stage()
                .map_err(keep.at("open", stage::name_path(&keep.stage_name)))?,
        );
        Ok(Ok((keep, special)))
    }

    fn open_stage(&self) -> nix::Result<OwnedFd> {
        let name = stage::name_path(&self.stage_name);
        tree::directory(&self.project, name, OFlag::O_RDONLY)
    }

    /// The staging directory. It must never count as empty if it is missing,
    /// because then every step would look done.
    fn stage_handle(&self) -> Result<&OwnedFd> {
        self.stage
            .as_ref()
            .ok_or(Errno::ENOENT)
            .map_err(self.at("open", stage::name_path(&self.stage_name)))
    }

    fn at(&self, action: &'static str, path: &Path) -> impl Fn(Errno) -> Error + use<> {
        let path = self.path.join(path);
        move |errno| Error::Io {
            action,
            path: path.clone(),
            source: errno.into(),
        }
    }

    /// Copies every new entry, and flushes all of them together. Returns those
    /// that lost their extended attributes.
    fn stage(&mut self) -> Result<Vec<PathBuf>> {
        if self.journal.staged.is_some() {
            return Ok(Vec::new());
        }
        let stage = self.stage_handle()?;
        let mut copier = Copier::new(&self.upper, stage);
        let mut inodes = Vec::new();
        for (i, step) in self.journal.steps.iter().enumerate() {
            let mut inode = 0;
            if let Step::Create { path } | Step::Replace { path, .. } = step {
                let path = Path::new(&path.0);
                let name = stage::name(i);
                checkpoint()?;
                copier.copy(path, stage::name_path(&name))?;
                inode = tree::stat_at(stage, &name)
                    .and_then(|stat| stat.ok_or(Errno::ENOENT))
                    .map_err(self.at("copy", path))?
                    .st_ino;
            }
            inodes.push(inode);
        }
        let mut attributes = copier.attributes;
        attributes.sort();
        checkpoint()?;
        self.flush()?;
        self.journal.append(vec![Entry::Staged { inodes }])?;
        checkpoint()?;
        Ok(attributes)
    }

    fn flush(&self) -> Result<()> {
        let stage = self.stage_handle()?;
        syncfs(stage).map_err(self.at("flush", Path::new("")))
    }

    /// The inode of the new version, once it is staged.
    fn staged(&self, step: usize) -> u64 {
        let inodes = self.journal.staged.as_deref().unwrap_or_default();
        inodes.get(step).copied().unwrap_or(0)
    }

    fn apply(&self) -> std::result::Result<(), Stop> {
        for (i, step) in self.journal.steps.iter().enumerate() {
            self.apply_step(i, step)?;
            checkpoint()?;
        }
        self.flush()?;
        checkpoint()?;
        Ok(())
    }

    /// Does a step, unless it is done already.
    fn apply_step(&self, i: usize, step: &Step) -> std::result::Result<(), Stop> {
        let stage = self.stage_handle()?;
        let name = stage::name(i);
        let path = step.path();
        let conflict = || Stop::Conflict(path.to_owned());
        let fail = |e| Stop::Error(self.at("change", path)(e));
        let waiting = tree::stat_at(stage, &name).map_err(fail)?;
        let place = || match tree::place(&self.project, path) {
            Err(e) if is_gone(e) => Err(conflict()),
            result => result.map_err(fail),
        };
        match step {
            Step::Create { .. } => {
                if waiting.is_some() {
                    let (parent, target) = place()?;
                    match move_to_free(stage, &name, &parent, &target) {
                        Err(Errno::EEXIST) => return Err(conflict()),
                        result => result.map_err(fail)?,
                    }
                    checkpoint()?;
                }
                self.set_final_mode(i, path)?;
            }
            Step::Replace { old, .. } => {
                if waiting.is_some_and(|stat| stat.st_ino == self.staged(i)) {
                    self.check_untouched(path, old)?;
                    let (parent, target) = place()?;
                    match swap(stage, &name, &parent, &target) {
                        Err(Errno::ENOENT) => return Err(conflict()),
                        result => result.map_err(fail)?,
                    }
                    // The user may have saved the file in the last moment.
                    if !self.is_put_aside(&name, old).map_err(fail)? {
                        swap(stage, &name, &parent, &target).map_err(fail)?;
                        return Err(conflict());
                    }
                    checkpoint()?;
                }
                self.set_final_mode(i, path)?;
            }
            Step::Delete { old, .. } => {
                let gone = tree::stat(&self.project, path).map_err(fail)?.is_none();
                if waiting.is_none() && !gone {
                    self.check_untouched(path, old)?;
                    let (parent, target) = place()?;
                    move_to_free(&parent, &target, stage, &name).map_err(fail)?;
                    if !self.is_put_aside(&name, old).map_err(fail)? {
                        move_to_free(stage, &name, &parent, &target).map_err(fail)?;
                        return Err(conflict());
                    }
                }
            }
            Step::Mode { inode, to, .. } => {
                let Some(stat) = tree::stat(&self.project, path).map_err(fail)? else {
                    return Ok(());
                };
                if stat.st_ino == *inode {
                    if !self.is_planned_mode(path, permissions(&stat)) {
                        return Err(conflict());
                    }
                    tree::set_mode(&self.project, path, *inode, *to).map_err(fail)?;
                }
            }
        }
        Ok(())
    }

    fn check_untouched(&self, path: &Path, old: &Seen) -> std::result::Result<(), Stop> {
        let now = tree::look(&self.project, path, &mut |_, _| {}).map_err(self.at("read", path))?;
        if now.is_some_and(|now| old.is_untouched(&now)) {
            Ok(())
        } else {
            Err(Stop::Conflict(path.to_owned()))
        }
    }

    /// Whether the staging directory holds exactly the version that was planned
    /// to be replaced.
    fn is_put_aside(&self, name: &CString, old: &Seen) -> nix::Result<bool> {
        let stage = self.stage.as_ref().ok_or(Errno::ENOENT)?;
        let now = tree::look(stage, stage::name_path(name), &mut |_, _| {})?;
        Ok(now.is_some_and(|now| old.is_same(&now)))
    }

    /// A new directory stays open to its owner until it is in place.
    fn set_final_mode(&self, i: usize, path: &Path) -> Result<()> {
        let from = self.upper.join(path);
        let metadata = fs::symlink_metadata(&from).context("read", &from)?;
        if metadata.is_dir() && mode(&metadata) & OWNER != OWNER {
            match tree::set_mode(&self.project, path, self.staged(i), mode(&metadata)) {
                // The user removed it since.
                Err(e) if is_gone(e) => {}
                result => result.map_err(self.at("change", path))?,
            }
        }
        Ok(())
    }

    fn is_planned_mode(&self, wanted: &Path, now: u32) -> bool {
        self.journal.steps.iter().any(|step| match step {
            Step::Mode { from, to, .. } => step.path() == wanted && (*from == now || *to == now),
            _ => false,
        })
    }

    /// Everything is in place. From here on, only old versions are deleted.
    fn complete(&self, session: &mut Session) -> Result<Option<Error>> {
        session.set_state(State::Kept)?;
        Ok(checkpoint()
            .and_then(|()| session.remove_data())
            .and_then(|()| checkpoint())
            .err())
    }

    /// Puts the project back as it was, and the session back to pending.
    fn undo(&mut self, session: &mut Session) -> Result<()> {
        self.undo_steps().map_err(|source| Error::KeepStuck {
            id: self.id.clone(),
            source: Box::new(source),
        })?;
        checkpoint()?;
        self.stage = None;
        remove_stage(&self.id, &self.path)?;
        checkpoint()?;
        for (path, modified) in &self.journal.parents {
            match tree::set_modified(&self.project, path, *modified) {
                Err(e) if is_gone(e) => {}
                result => result.map_err(self.at("change", path))?,
            }
        }
        let known = self.known()?;
        self.journal.append(known)?;
        checkpoint()?;
        session.set_state(State::Pending)
    }

    fn undo_steps(&mut self) -> Result<()> {
        if self.journal.undone {
            return Ok(());
        }
        if self.journal.staged.is_some() {
            if !self.journal.undoing {
                self.journal.append(vec![Entry::Undoing])?;
            }
            checkpoint()?;
            for (i, step) in self.journal.steps.iter().enumerate().rev() {
                self.undo_step(i, step)?;
                checkpoint()?;
            }
            self.flush()?;
        }
        self.journal.append(vec![Entry::Undone])
    }

    fn undo_step(&self, i: usize, step: &Step) -> Result<()> {
        let stage = self.stage_handle()?;
        let name = stage::name(i);
        let path = step.path();
        let fail = self.at("put back", path);
        let two_versions = || Error::TwoVersions {
            path: path.to_owned(),
            other: self
                .path
                .join(stage::name_path(&self.stage_name))
                .join(stage::name_path(&name)),
        };
        let waiting = tree::stat_at(stage, &name).map_err(&fail)?;
        let now = tree::stat(&self.project, path).map_err(&fail)?;
        let is_new = |stat: &FileStat| stat.st_ino == self.staged(i);
        let is_ours = now.as_ref().is_some_and(is_new);
        match step {
            Step::Create { .. } => {
                // If the user removed or replaced it, nothing is left to undo.
                if waiting.is_none() && is_ours {
                    self.open_new(i, path)?;
                    if !self.is_as_captured(path)? {
                        return Err(Error::TwoVersions {
                            path: path.to_owned(),
                            other: self.upper.join(path),
                        });
                    }
                    let (parent, target) = tree::place(&self.project, path).map_err(&fail)?;
                    move_to_free(&parent, &target, stage, &name).map_err(&fail)?;
                }
            }
            Step::Replace { .. } => {
                if waiting.as_ref().is_some_and(|stat| !is_new(stat)) {
                    if is_ours {
                        self.open_new(i, path)?;
                        if !self.is_as_captured(path)? {
                            return Err(two_versions());
                        }
                        let (parent, target) = tree::place(&self.project, path).map_err(&fail)?;
                        swap(stage, &name, &parent, &target).map_err(&fail)?;
                    } else {
                        self.put_back(&name, path, two_versions)?;
                    }
                }
            }
            Step::Delete { .. } => {
                if waiting.is_some() {
                    self.put_back(&name, path, two_versions)?;
                }
            }
            Step::Mode { inode, from, .. } => {
                if now.is_some() {
                    tree::set_mode(&self.project, path, *inode, *from).map_err(&fail)?;
                }
            }
        }
        Ok(())
    }

    /// Moves an old version back, if its name is still free.
    fn put_back(&self, name: &CString, path: &Path, taken: impl Fn() -> Error) -> Result<()> {
        let stage = self.stage_handle()?;
        match tree::place(&self.project, path)
            .and_then(|(parent, target)| move_to_free(stage, name, &parent, &target))
        {
            Err(e) if e == Errno::EEXIST || is_gone(e) => Err(taken()),
            result => result.map_err(self.at("put back", path)),
        }
    }

    /// A new directory without write access could not be moved away again.
    fn open_new(&self, i: usize, path: &Path) -> Result<()> {
        let stat = tree::stat(&self.project, path).map_err(self.at("read", path))?;
        match stat {
            Some(stat) if is_directory(&stat) && permissions(&stat) & OWNER != OWNER => {
                let mode = permissions(&stat) | OWNER;
                tree::set_mode(&self.project, path, self.staged(i), mode)
                    .map_err(self.at("put back", path))
            }
            _ => Ok(()),
        }
    }

    /// Whether the user has left a new entry alone since it was put in place.
    fn is_as_captured(&self, path: &Path) -> Result<bool> {
        let mut same = true;
        let mut compare = |path: &Path, now: &FileStat| {
            same &= fs::symlink_metadata(self.upper.join(path)).is_ok_and(|captured| {
                // Some file systems store times less exactly.
                (captured.mtime() - now.st_mtime).abs() <= 2
                    && captured.is_dir() == is_directory(now)
                    && (captured.is_dir() || i64::try_from(captured.len()) == Ok(now.st_size))
            });
        };
        tree::look(&self.project, path, &mut compare).map_err(self.at("read", path))?;
        Ok(same)
    }

    /// The entries whose change times this keep has updated, if they are still
    /// what they were before.
    fn known(&self) -> Result<Vec<Entry>> {
        let mut entries = Vec::new();
        let mut add = |path: &Path, is_same: &dyn Fn(&Seen) -> bool| -> Result<()> {
            let now = tree::look_shallow(&self.project, path).map_err(self.at("read", path))?;
            if let Some(now) = now.filter(|now| is_same(now)) {
                entries.push(Entry::Known {
                    path: path.into(),
                    known: Known {
                        inode: now.inode,
                        changed: now.changed,
                    },
                });
            }
            Ok(())
        };
        for (path, _) in &self.journal.parents {
            add(path, &|_| true)?;
        }
        for step in &self.journal.steps {
            match step {
                Step::Create { .. } => {}
                Step::Mode { inode, .. } => add(step.path(), &|now| now.inode == *inode)?,
                Step::Replace { old, .. } | Step::Delete { old, .. } => add(step.path(), &|now| {
                    (now.inode, now.size, now.modified) == (old.inode, old.size, old.modified)
                })?,
            }
        }
        Ok(entries)
    }
}

/// Turns the change list into steps and finds conflicts. Writes nothing.
struct Planner<'a> {
    keep: &'a Keep,
    since: Timestamp,
    known: &'a HashMap<PathBuf, Known>,
    conflicts: Vec<Conflict>,
    special: Vec<PathBuf>,
}

struct FolderMode {
    inode: u64,
    from: u32,
    to: u32,
}

type Parents = Vec<(PathBuf, Timestamp)>;

impl Planner<'_> {
    fn steps(&mut self, list: &ChangeList) -> Result<(Vec<Step>, Parents)> {
        let mut entries = Vec::new();
        let mut deletions = Vec::new();
        let mut modes: BTreeMap<PathBuf, FolderMode> = BTreeMap::new();
        let mut first = Vec::new();
        // The staging directory changes the project directory itself.
        let mut parents = BTreeSet::from([PathBuf::new()]);
        // A new directory is moved into place as a whole.
        let mut inside: Option<&Path> = None;

        for change in &list.changes {
            let path = change.path.as_path();
            let deleted = change.kind == Kind::Deleted;
            if !deleted && change.node == Node::Special {
                self.special.push(path.to_owned());
                continue;
            }
            if inside.is_some_and(|top| path.starts_with(top)) {
                continue;
            }
            let becomes_directory = !deleted && change.node == Node::Directory;
            if becomes_directory && change.kind == Kind::Modified && change.was.is_none() {
                if let (Some(now), Some((_, to))) = (self.stat(path)?, change.mode) {
                    if self.changed(path, &now) {
                        self.conflict(path, Reason::FolderMode);
                    }
                    let folder = FolderMode {
                        inode: now.st_ino,
                        from: permissions(&now),
                        to,
                    };
                    modes.insert(path.to_owned(), folder);
                }
                continue;
            }
            if becomes_directory {
                inside = Some(path);
            }
            let mut touched = false;
            let mut visit = |path: &Path, stat: &FileStat| touched |= self.changed(path, stat);
            let old = tree::look(&self.keep.project, path, &mut visit)
                .map_err(self.keep.at("read", path))?;
            if touched {
                self.conflict(path, Reason::Changed);
            }
            let parent = path.parent().unwrap_or(Path::new(""));
            let Some(old) = old else {
                if deleted {
                    continue;
                }
                let upper = self.keep.upper.join(path);
                let existed = sys::attribute_names(&upper)
                    .context("read", &upper)?
                    .iter()
                    .any(|name| name == b"user.overlay.origin");
                if existed
                    && self
                        .stat(parent)?
                        .is_none_or(|now| self.changed(parent, &now))
                {
                    self.conflict(path, Reason::Missing);
                }
                entries.push(Step::Create { path: path.into() });
                parents.insert(parent.to_owned());
                continue;
            };
            let mode = old.mode & 0o7777;
            if old.mode & nix::libc::S_IFMT == nix::libc::S_IFDIR && mode & OWNER != OWNER {
                // It could not be moved otherwise.
                first.push(Step::Mode {
                    path: path.into(),
                    inode: old.inode,
                    from: mode,
                    to: mode | OWNER,
                });
            }
            parents.insert(parent.to_owned());
            let path = path.into();
            if deleted {
                deletions.push(Step::Delete { path, old });
            } else {
                entries.push(Step::Replace { path, old });
            }
        }

        // Every folder in which something moves has to be open for that time.
        let mut times = Vec::new();
        for path in &parents {
            if let Some(now) = self.stat(path)? {
                times.push((path.clone(), tree::modified(&now)));
                let from = permissions(&now);
                if from & OWNER != OWNER {
                    modes.entry(path.clone()).or_insert(FolderMode {
                        inode: now.st_ino,
                        from,
                        to: from,
                    });
                }
            }
        }
        let mode = |path: &Path, inode, from, to| Step::Mode {
            path: path.into(),
            inode,
            from,
            to,
        };
        let opened = modes
            .iter()
            .map(|(path, m)| mode(path, m.inode, m.from, m.from | OWNER));
        // Contents before their folder, which may close.
        let closed = modes
            .iter()
            .rev()
            .map(|(path, m)| mode(path, m.inode, m.from | OWNER, m.to));
        let steps = opened
            .chain(first)
            .chain(entries)
            .chain(deletions)
            .chain(closed)
            .collect();
        Ok((steps, times))
    }

    fn stat(&self, path: &Path) -> Result<Option<FileStat>> {
        tree::stat(&self.keep.project, path).map_err(self.keep.at("read", path))
    }

    /// Whether something in the project changed after the session started,
    /// other than by a keep that was undone.
    fn changed(&self, path: &Path, stat: &FileStat) -> bool {
        let changed = tree::changed(stat);
        let known = Known {
            inode: stat.st_ino,
            changed,
        };
        changed > self.since && self.known.get(path) != Some(&known)
    }

    fn conflict(&mut self, path: &Path, reason: Reason) {
        self.conflicts.push(Conflict {
            path: path.to_owned(),
            reason,
        });
    }
}

fn open_project(path: &Path) -> Result<OwnedFd> {
    let name = remove::c_string(path.as_os_str()).context("open", path)?;
    remove::open_directory(AT_FDCWD, &name)
        .map_err(io::Error::from)
        .context("open", path)
}

fn stage_name(id: &str) -> CString {
    // Session IDs are hexadecimal digits.
    CString::new(format!(".recorder-{id}")).unwrap_or_default()
}

fn move_to_free(from: &OwnedFd, name: &CString, to: &OwnedFd, target: &CString) -> nix::Result<()> {
    let flags = RenameFlags::RENAME_NOREPLACE;
    renameat2(from, name.as_c_str(), to, target.as_c_str(), flags)
}

fn swap(from: &OwnedFd, name: &CString, to: &OwnedFd, target: &CString) -> nix::Result<()> {
    let flags = RenameFlags::RENAME_EXCHANGE;
    renameat2(from, name.as_c_str(), to, target.as_c_str(), flags)
}

/// A point where the tests can stop or fail a keep.
#[cfg(not(test))]
fn checkpoint() -> Result<()> {
    Ok(())
}

#[cfg(test)]
use tests::checkpoint;

#[cfg(test)]
mod tests;
