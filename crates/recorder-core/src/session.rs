//! Sessions on disk: one directory each, holding `meta.json` and a lock file.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use nix::errno::Errno;
use nix::sys::signal::kill;
use nix::unistd::{Pid, syncfs};
use serde::{Deserialize, Serialize};

use crate::error::IoContext;
use crate::journal::JOURNAL;
use crate::keep::{self, Outcome};
use crate::log::{self, EVENTS, Log};
use crate::{Error, RawText, Result, remove, run};

pub const FORMAT_VERSION: u32 = 1;

const META: &str = "meta.json";
const META_TEMPORARY: &str = "meta.json.new";
const LOCK: &str = "lock";
/// Another recorder that works on a session holds its lock for longer.
const LOCK_WAIT: Duration = Duration::from_millis(500);
const UPPER: &str = "upper";
const WORK: &str = "work";
const SCRATCH: &str = "scratch";
/// Everything that a finished session no longer needs.
const DATA: [&str; 4] = [UPPER, WORK, SCRATCH, JOURNAL];
const ID_ATTEMPTS: u32 = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// The agent is running.
    Running,
    /// The agent has ended, and the user has not decided yet.
    Pending,
    /// Keep has started changing the project.
    Applying,
    Kept,
    Discarded,
}

impl State {
    fn can_become(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Running, Self::Pending)
                | (Self::Pending, Self::Applying | Self::Discarded)
                | (Self::Applying, Self::Kept | Self::Pending)
        )
    }
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Running => "running",
            Self::Pending => "pending",
            Self::Applying => "applying",
            Self::Kept => "kept",
            Self::Discarded => "discarded",
        })
    }
}

/// A moment on the clock that the kernel uses for file times.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Timestamp {
    pub seconds: i64,
    pub nanoseconds: i64,
}

impl Timestamp {
    /// The last change of a file's content or attributes.
    pub fn changed(metadata: &fs::Metadata) -> Self {
        Self {
            seconds: metadata.ctime(),
            nanoseconds: metadata.ctime_nsec(),
        }
    }

    pub fn now() -> Self {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        Self {
            seconds: i64::try_from(now.as_secs()).unwrap_or(i64::MAX),
            nanoseconds: i64::from(now.subsec_nanos()),
        }
    }

    /// Time passed since then, or zero if the clock was set back.
    pub fn age(self) -> Duration {
        self.until(Self::now())
    }

    /// Time from this moment to a later one, or zero if it is not later.
    pub fn until(self, later: Self) -> Duration {
        let since_epoch = |moment: Self| {
            Duration::new(
                u64::try_from(moment.seconds).unwrap_or(0),
                u32::try_from(moment.nanoseconds).unwrap_or(0),
            )
        };
        since_epoch(later).saturating_sub(since_epoch(self))
    }
}

/// The content of `meta.json`. Unknown fields are ignored, so that a newer
/// recorder can add some without a new format version.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meta {
    pub format_version: u32,
    pub id: String,
    pub command: Vec<RawText>,
    pub project: RawText,
    pub started_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Timestamp>,
    /// The agent's exit status, as a shell would report it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<u8>,
    /// Whether there is a command log. Sessions from before it existed have none.
    #[serde(default)]
    pub records_commands: bool,
    pub state: State,
}

impl Meta {
    /// Whether the session's project is this directory, or one contains the other.
    pub fn overlaps(&self, project: &Path) -> bool {
        let own = Path::new(&self.project.0);
        own.starts_with(project) || project.starts_with(own)
    }

    /// Whether the computer restarted before the end of the session was saved.
    /// What the agent wrote last may then be missing or empty.
    pub fn was_cut_off_by_restart(&self) -> bool {
        let boot = fs::read_to_string("/proc/stat").unwrap_or_default();
        self.ended_at.is_none()
            && boot_time(&boot).is_some_and(|boot| self.started_at.seconds < boot)
    }
}

/// Finds the start of the system in the content of `/proc/stat`.
fn boot_time(stat: &str) -> Option<i64> {
    let line = stat.lines().find_map(|line| line.strip_prefix("btime "))?;
    line.trim().parse().ok()
}

/// The directory that holds all sessions.
#[derive(Debug)]
pub struct Store {
    sessions: PathBuf,
}

/// One line of the session list.
#[derive(Debug)]
pub struct Summary {
    pub meta: Meta,
    /// Another recorder has the session open.
    pub in_use: bool,
}

impl Summary {
    /// The state to show. A session that still says `running` without a recorder
    /// was interrupted, and is waiting for a decision.
    pub fn state(&self) -> State {
        match self.meta.state {
            State::Running if !self.in_use => State::Pending,
            state => state,
        }
    }
}

impl Store {
    /// `$XDG_STATE_HOME/recorder`, or `~/.local/state/recorder`.
    pub fn default_root() -> Result<PathBuf> {
        let variable = |name| std::env::var_os(name);
        default_root(variable("XDG_STATE_HOME"), variable("HOME"))
    }

    pub fn open(root: &Path) -> Result<Self> {
        let sessions = root.join("sessions");
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&sessions)
            .context("create", &sessions)?;
        Ok(Self { sessions })
    }

    /// The directory that holds the sessions.
    pub fn path(&self) -> &Path {
        &self.sessions
    }

    /// Creates a session in the `running` state and locks it. It is prepared
    /// under another name, so that nobody sees it half finished.
    pub fn create(
        &self,
        command: &[OsString],
        project: &Path,
        records_commands: bool,
    ) -> Result<Session> {
        let mut id = random_id()?;
        let hidden = self.hidden(&id);
        DirBuilder::new()
            .mode(0o700)
            .create(&hidden)
            .context("create", &hidden)?;
        let path = hidden.join(LOCK);
        let lock = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .context("create", &path)?;
        lock_file(&lock, &id, &path)?;
        let started_at = Timestamp::changed(&lock.metadata().context("read", &path)?);
        for _ in 0..ID_ATTEMPTS {
            let meta = Meta {
                format_version: FORMAT_VERSION,
                id: id.clone(),
                command: command.iter().map(RawText::from).collect(),
                project: project.into(),
                started_at,
                ended_at: None,
                exit_code: None,
                records_commands,
                state: State::Running,
            };
            write_meta(&hidden, &meta)?;
            let dir = self.sessions.join(&id);
            // Fails if the ID is taken, because no session directory is empty.
            match fs::rename(&hidden, &dir) {
                Ok(()) => {
                    return Ok(Session {
                        dir,
                        meta,
                        _lock: lock,
                    });
                }
                Err(e) if is_taken(&e) => id = random_id()?,
                Err(e) => return Err(e).context("create", &dir),
            }
        }
        Err(Error::NoFreeId)
    }

    /// Refuses a new session while a keep changes the same files, or has stopped
    /// halfway.
    pub(crate) fn check_no_keep(&self, project: &Path) -> Result<()> {
        for session in self.list()?.into_iter().flatten() {
            if session.meta.state == State::Applying && session.meta.overlaps(project) {
                return Err(Error::KeepInterrupted(session.meta.id));
            }
        }
        Ok(())
    }

    /// Removes what interrupted recorders left behind: the data of finished
    /// sessions, and sessions that never started.
    pub fn clean_up(&self) -> Result<()> {
        for entry in fs::read_dir(&self.sessions).context("read", &self.sessions)? {
            let entry = entry.context("read", &self.sessions)?;
            let name = entry.file_name();
            if is_id(&name) {
                self.clean_up_session(&entry.path(), &name)?;
            } else if name.to_str().is_some_and(is_abandoned)
                && let Some(name) = name.to_str()
            {
                remove::remove(&self.sessions, &[name])?;
            }
        }
        Ok(())
    }

    fn clean_up_session(&self, dir: &Path, id: &OsStr) -> Result<()> {
        // Damaged and busy sessions are left alone. `list` reports them.
        let finished = |meta: &Meta| matches!(meta.state, State::Kept | State::Discarded);
        if remove::is_needed(dir, &DATA)
            && read_meta(dir).is_ok_and(|meta| finished(&meta))
            && let Some(id) = id.to_str()
            && let Ok(session) = self.session(id)
            && finished(&session.meta)
        {
            session.remove_data()?;
        }
        Ok(())
    }

    /// A name that [`Store::list`] skips.
    fn hidden(&self, id: &str) -> PathBuf {
        self.sessions.join(format!(".{id}-{}", std::process::id()))
    }

    /// Opens a session to work on it. Fails if another recorder has it open.
    pub fn session(&self, id: &str) -> Result<Session> {
        // Checked before it becomes part of a path.
        if !is_id(OsStr::new(id)) {
            return Err(Error::InvalidId(id.to_owned()));
        }
        let dir = self.sessions.join(id);
        let path = dir.join(LOCK);
        let lock = match File::open(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && !dir.exists() => {
                return Err(Error::NotFound(id.to_owned()));
            }
            result => result.context("open", &path)?,
        };
        lock_file(&lock, id, &path)?;
        // Read only once locked, so that nothing changes it afterwards.
        let meta = read_meta(&dir)?;
        Ok(Session {
            dir,
            meta,
            _lock: lock,
        })
    }

    /// Reads the commands of a session without opening it, so this also works
    /// while it runs. There is no log if the commands were not recorded.
    pub fn log(&self, id: &str) -> Result<(Summary, Option<Log>)> {
        if !is_id(OsStr::new(id)) {
            return Err(Error::InvalidId(id.to_owned()));
        }
        let dir = self.sessions.join(id);
        if !dir.exists() {
            return Err(Error::NotFound(id.to_owned()));
        }
        let summary = summary(&dir)?;
        let recorded = summary.meta.records_commands;
        let log = recorded.then(|| log::read(&dir)).transpose()?;
        Ok((summary, log))
    }

    /// All sessions, newest first. An unreadable one is reported in its place
    /// at the end, so that it does not hide the others.
    pub fn list(&self) -> Result<Vec<Result<Summary>>> {
        let mut good = Vec::new();
        let mut bad = Vec::new();
        for entry in fs::read_dir(&self.sessions).context("read", &self.sessions)? {
            let entry = entry.context("read", &self.sessions)?;
            if !is_id(&entry.file_name()) {
                continue;
            }
            match summary(&entry.path()) {
                Ok(summary) => good.push(summary),
                // Removed since the directory was read.
                Err(_) if !entry.path().exists() => {}
                Err(error) => bad.push(Err(error)),
            }
        }
        good.sort_by_key(|summary| std::cmp::Reverse(summary.meta.started_at));
        Ok(good.into_iter().map(Ok).chain(bad).collect())
    }
}

/// A session that this process has locked. Dropping it releases the lock and
/// leaves the session as it is on disk.
#[derive(Debug)]
pub struct Session {
    dir: PathBuf,
    meta: Meta,
    _lock: File,
}

impl Session {
    pub fn meta(&self) -> &Meta {
        &self.meta
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where the agent's changes are collected.
    pub fn upper(&self) -> PathBuf {
        self.dir.join(UPPER)
    }

    /// A name in the session directory for [`crate::summary::rows`].
    pub fn scratch(&self) -> PathBuf {
        self.dir.join(SCRATCH)
    }

    pub(crate) fn work(&self) -> PathBuf {
        self.dir.join(WORK)
    }

    /// Creates the overlay's directories. The upper one stands in for the
    /// project directory itself, so it needs the same mode.
    pub(crate) fn create_overlay_directories(&self, project: &Path) -> Result<()> {
        let mode = fs::metadata(project).context("read", project)?.mode() & 0o7777;
        for (path, mode) in [(self.upper(), mode), (self.work(), 0o700)] {
            fs::create_dir(&path).context("create", &path)?;
            let permissions = fs::Permissions::from_mode(mode);
            fs::set_permissions(&path, permissions).context("set the mode of", &path)?;
        }
        Ok(())
    }

    /// Removes a session whose agent never started. Every removal here fails on
    /// a directory that is not empty, so it cannot delete captured changes.
    pub(crate) fn remove_unstarted(mut self, store: &Store) -> Result<()> {
        let hidden = store.hidden(&self.meta.id);
        fs::rename(&self.dir, &hidden).context("remove", &self.dir)?;
        self.dir = hidden;
        let work = self.work();
        for path in [work.join("work"), work, self.upper()] {
            ignore_missing(fs::remove_dir(&path)).context("remove", &path)?;
        }
        for path in [EVENTS, META, LOCK].map(|name| self.dir.join(name)) {
            ignore_missing(fs::remove_file(&path)).context("remove", &path)?;
        }
        fs::remove_dir(&self.dir).context("remove", &self.dir)
    }

    /// The commands of this session, or `None` if they were not recorded.
    pub fn log(&self) -> Result<Option<Log>> {
        let recorded = self.meta.records_commands;
        recorded.then(|| log::read(&self.dir)).transpose()
    }

    /// Records the end of the agent. The session now waits for a decision.
    pub(crate) fn finish(&mut self, exit_code: u8) -> Result<()> {
        self.flush()?;
        self.meta.ended_at = Some(Timestamp::now());
        self.meta.exit_code = Some(exit_code);
        self.await_decision()
    }

    /// Makes the session pending. On a full disk only in memory: the user must
    /// still be able to discard it, and `running` without a recorder means the
    /// same to the next one.
    fn await_decision(&mut self) -> Result<()> {
        match self.set_state(State::Pending) {
            Err(error) if is_disk_full(&error) => {
                self.meta.state = State::Pending;
                Ok(())
            }
            result => result,
        }
    }

    /// Writes the captured files to disk. Without this, a power loss could leave
    /// a session that looks complete with files that are empty.
    fn flush(&self) -> Result<()> {
        File::open(&self.dir)
            .and_then(|dir| Ok(syncfs(dir)?))
            .context("flush", &self.dir)
    }

    /// Prepares a session whose recorder was killed for a decision. Fails while
    /// processes of the agent are left, because they can still change files.
    ///
    /// Afterwards the session is still `applying` if a keep has changed part of
    /// the project. [`Self::keep`] finishes it.
    pub fn recover(&mut self) -> Result<()> {
        match self.meta.state {
            State::Running => {}
            State::Applying => return keep::recover(self),
            _ => return Ok(()),
        }
        match run::processes_in(&self.meta.id) {
            running if running.is_empty() => {
                self.flush()?;
                self.await_decision()
            }
            processes => Err(Error::StillRunning {
                id: self.meta.id.clone(),
                processes,
            }),
        }
    }

    /// Deletes the captured changes for good. The project is not touched.
    ///
    /// The state changes first. If the removal is interrupted, nobody can keep
    /// what is left of the changes, and [`Store::clean_up`] removes it later.
    pub fn discard(&mut self) -> Result<()> {
        match self.set_state(State::Discarded) {
            Err(error) if is_disk_full(&error) => {
                // Space comes first then. This is safe too: the changes are
                // moved away in one step, so half of them can never be kept.
                // A new directory may not fit, but the overlay's own one does.
                let _ = fs::rename(self.work(), self.dir.join(remove::TRASH_NAME));
                self.remove_data()?;
                self.set_state(State::Discarded)
            }
            result => result.and_then(|()| self.remove_data()),
        }
    }

    /// Refuses a keep while another session uses the same files. An overlay does
    /// not support changes below it, so that agent could see mixed files.
    pub(crate) fn check_alone(&self) -> Result<()> {
        let store = Store {
            sessions: self.dir.parent().unwrap_or(&self.dir).to_owned(),
        };
        let project = Path::new(&self.meta.project.0);
        for other in store.list()?.into_iter().flatten() {
            let busy = match other.meta.state {
                // Without its recorder, the agent itself may still be running.
                State::Running => other.in_use || !run::processes_in(&other.meta.id).is_empty(),
                State::Applying => true,
                State::Pending | State::Kept | State::Discarded => false,
            };
            if busy && other.meta.id != self.meta.id && other.meta.overlaps(project) {
                return Err(Error::ProjectInUse(other.meta.id));
            }
        }
        Ok(())
    }

    /// Writes the changes to the project, or finishes a keep that was
    /// interrupted. See [`keep::Reason::can_be_confirmed`] for `confirmed`.
    pub fn keep(&mut self, confirmed: bool) -> Result<Outcome> {
        keep::keep(self, confirmed)
    }

    /// Deletes what a finished session no longer needs. The journal goes last,
    /// because it is the sign that old versions may be left in the project.
    pub(crate) fn remove_data(&self) -> Result<()> {
        if self.meta.state == State::Kept {
            keep::remove_stage(&self.meta.id, Path::new(&self.meta.project.0))?;
        }
        remove::remove(&self.dir, &DATA)
    }

    /// Changes the state on disk first, so a failure leaves both unchanged.
    pub fn set_state(&mut self, state: State) -> Result<()> {
        let from = self.meta.state;
        if !from.can_become(state) {
            return Err(Error::Transition { from, to: state });
        }
        let mut meta = self.meta.clone();
        meta.state = state;
        write_meta(&self.dir, &meta)?;
        self.meta = meta;
        Ok(())
    }
}

fn default_root(state_home: Option<OsString>, home: Option<OsString>) -> Result<PathBuf> {
    // The XDG specification says to ignore relative paths.
    let absolute = |value: Option<OsString>| value.map(PathBuf::from).filter(|p| p.is_absolute());
    absolute(state_home)
        .or_else(|| absolute(home).map(|home| home.join(".local/state")))
        .map(|state| state.join("recorder"))
        .ok_or(Error::NoStateDirectory)
}

/// Whether a hidden session belongs to a process that no longer exists.
fn is_abandoned(name: &str) -> bool {
    name.strip_prefix('.')
        .and_then(|name| name.split_once('-'))
        .filter(|(id, _)| is_id(OsStr::new(id)))
        .and_then(|(_, pid)| pid.parse().ok())
        .is_some_and(|pid| kill(Pid::from_raw(pid), None) == Err(Errno::ESRCH))
}

fn is_disk_full(error: &Error) -> bool {
    matches!(error, Error::Io { source, .. }
        if matches!(source.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded))
}

fn is_taken(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::AlreadyExists | io::ErrorKind::DirectoryNotEmpty
    )
}

fn ignore_missing(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Four hexadecimal digits: short enough to type.
fn is_id(name: &OsStr) -> bool {
    let bytes = name.as_encoded_bytes();
    bytes.len() == 4 && bytes.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn random_id() -> Result<String> {
    let path = Path::new("/dev/urandom");
    let mut bytes = [0; 2];
    File::open(path)
        .and_then(|mut file| file.read_exact(&mut bytes))
        .context("read", path)?;
    Ok(format!("{:04x}", u16::from_ne_bytes(bytes)))
}

/// Waits a little if the lock is taken. `summary` takes it for a moment, and a
/// program that is just being started holds a copy of all locks of its parent.
fn lock_file(file: &File, id: &str, path: &Path) -> Result<()> {
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) if start.elapsed() < LOCK_WAIT => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(TryLockError::WouldBlock) => return Err(Error::InUse(id.to_owned())),
            Err(TryLockError::Error(e)) => return Err(e).context("lock", path),
        }
    }
}

fn summary(dir: &Path) -> Result<Summary> {
    let path = dir.join(LOCK);
    let file = File::open(&path).context("open", &path)?;
    let in_use = match file.try_lock_shared() {
        Ok(()) => false,
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(e)) => return Err(e).context("lock", &path),
    };
    Ok(Summary {
        meta: read_meta(dir)?,
        in_use,
    })
}

fn read_meta(dir: &Path) -> Result<Meta> {
    #[derive(Deserialize)]
    struct Version {
        format_version: u32,
    }
    let path = dir.join(META);
    let data = fs::read(&path).context("read", &path)?;
    let format = |source| Error::Format {
        path: path.clone(),
        source,
    };
    // Checked first: another version may not have the fields of this one.
    let Version { format_version } = serde_json::from_slice(&data).map_err(format)?;
    if format_version != FORMAT_VERSION {
        return Err(Error::Version {
            path,
            found: format_version,
            supported: FORMAT_VERSION,
        });
    }
    serde_json::from_slice(&data).map_err(format)
}

/// Replaces `meta.json` in one step, so a crash leaves the old or the new one.
fn write_meta(dir: &Path, meta: &Meta) -> Result<()> {
    let path = dir.join(META);
    let temporary = dir.join(META_TEMPORARY);
    let mut data = serde_json::to_vec_pretty(meta).map_err(|source| Error::Format {
        path: path.clone(),
        source,
    })?;
    data.push(b'\n');
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)
        .context("create", &temporary)?;
    file.write_all(&data)
        .and_then(|()| file.sync_all())
        .context("write", &temporary)?;
    fs::rename(&temporary, &path).context("replace", &path)?;
    // Makes the rename itself survive a power loss.
    File::open(dir)
        .and_then(|dir| dir.sync_all())
        .context("flush", dir)
}

#[cfg(test)]
mod tests {
    use std::os::unix::ffi::OsStrExt;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    struct TestStore {
        root: PathBuf,
        store: Store,
    }

    impl TestStore {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = format!("recorder-core-{}-{number}", std::process::id());
            let root = std::env::temp_dir().join(name);
            let store = Store::open(&root).unwrap();
            Self { root, store }
        }

        fn create(&self) -> Session {
            let command = ["claude".into(), "--help".into()];
            self.store
                .create(&command, Path::new("/code/shop"), false)
                .unwrap()
        }

        fn edit_meta(&self, id: &str, edit: impl Fn(&mut serde_json::Value)) {
            let path = self.root.join("sessions").join(id).join(META);
            let mut value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            edit(&mut value);
            fs::write(&path, value.to_string()).unwrap();
        }
    }

    impl Drop for TestStore {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn a_new_session_is_private_running_and_readable_again() {
        let test = TestStore::new();
        let session = test.create();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&test.root), 0o700);
        assert_eq!(mode(session.dir()), 0o700);
        assert_eq!(mode(&session.dir().join(META)), 0o600);
        assert_eq!(session.meta().state, State::Running);
        assert!(session.meta().started_at.age() < Duration::from_secs(60));

        let (id, meta) = (session.meta().id.clone(), session.meta().clone());
        drop(session);
        assert_eq!(test.store.session(&id).unwrap().meta(), &meta);
    }

    #[test]
    fn names_that_are_not_unicode_survive() {
        let test = TestStore::new();
        let project = Path::new(OsStr::from_bytes(b"/code/\xff\xfe"));
        let session = test.store.create(&["a\nb".into()], project, false).unwrap();
        let (id, meta) = (session.meta().id.clone(), session.meta().clone());
        drop(session);
        let read = test.store.session(&id).unwrap();
        assert_eq!(read.meta(), &meta);
        assert_eq!(read.meta().project.0, project.as_os_str());
    }

    #[test]
    fn a_session_opens_only_once_at_a_time() {
        let test = TestStore::new();
        let session = test.create();
        let id = session.meta().id.clone();
        assert!(matches!(test.store.session(&id), Err(Error::InUse(_))));
        drop(session);
        assert!(test.store.session(&id).is_ok());
    }

    #[test]
    fn a_short_look_at_a_session_does_not_block_it() {
        let test = TestStore::new();
        let session = test.create();
        let (id, path) = (session.meta().id.clone(), session.dir().join(LOCK));
        drop(session);
        // As in `summary`, but longer.
        let look = File::open(path).unwrap();
        look.lock_shared().unwrap();
        let looking = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            drop(look);
        });
        assert!(test.store.session(&id).is_ok());
        looking.join().unwrap();
    }

    #[test]
    fn discarding_removes_the_changes_and_keeps_the_record() {
        let test = TestStore::new();
        let mut session = test.create();
        session
            .create_overlay_directories(Path::new("/tmp"))
            .unwrap();
        fs::write(session.upper().join("file"), "x").unwrap();
        assert!(matches!(session.discard(), Err(Error::Transition { .. })));
        assert!(
            session.upper().join("file").exists(),
            "a running session was discarded"
        );
        session.set_state(State::Pending).unwrap();
        session.discard().unwrap();
        let mut left: Vec<_> = fs::read_dir(session.dir())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        left.sort();
        assert_eq!(left, [LOCK, META]);
        assert_eq!(session.meta().state, State::Discarded);
    }

    #[test]
    fn leftovers_of_interrupted_recorders_are_cleaned_up() {
        let test = TestStore::new();
        let mut sessions: Vec<_> = (0..3).map(|_| test.create()).collect();
        for session in &mut sessions {
            session
                .create_overlay_directories(Path::new("/tmp"))
                .unwrap();
            session.set_state(State::Pending).unwrap();
        }
        // Killed right after the decision, one of them again in use.
        sessions[1].set_state(State::Discarded).unwrap();
        sessions[2].set_state(State::Discarded).unwrap();
        let uppers: Vec<_> = sessions.iter().map(Session::upper).collect();
        let _busy = sessions.pop();
        drop(sessions);
        // No process can have this ID. The other one is this process.
        let gone = test.store.path().join(".7f3a-2147483647");
        let alive = test.store.hidden("7f3b");
        fs::create_dir(&gone).unwrap();
        fs::create_dir(&alive).unwrap();

        test.store.clean_up().unwrap();
        let exists: Vec<_> = uppers.iter().map(|upper| upper.exists()).collect();
        assert_eq!(exists, [true, false, true], "pending, discarded, busy");
        assert!(!gone.exists() && alive.exists());
        assert!(!test.store.path().join("trash").exists());
    }

    #[test]
    fn others_never_see_a_half_created_session() {
        let test = TestStore::new();
        let done = std::sync::atomic::AtomicBool::new(false);
        thread::scope(|scope| {
            let reader = scope.spawn(|| {
                let mut lists = 0;
                while !done.load(Ordering::Relaxed) {
                    for session in test.store.list().unwrap() {
                        session.unwrap();
                    }
                    lists += 1;
                }
                lists
            });
            for _ in 0..20 {
                test.create().remove_unstarted(&test.store).unwrap();
            }
            done.store(true, Ordering::Relaxed);
            assert!(reader.join().unwrap() > 20);
        });
        assert_eq!(fs::read_dir(test.store.path()).unwrap().count(), 0);
    }

    #[test]
    fn an_interrupted_session_is_listed_as_pending() {
        let test = TestStore::new();
        let session = test.create();
        let shown = || test.store.list().unwrap().remove(0).unwrap().state();
        assert_eq!(shown(), State::Running);
        drop(session);
        assert_eq!(shown(), State::Pending);
    }

    #[test]
    fn a_restart_during_a_session_is_noticed() {
        assert_eq!(
            boot_time("cpu 1 2\nbtime 1798290000\nprocesses 5\n"),
            Some(1_798_290_000)
        );
        assert_eq!(boot_time(""), None);
        let test = TestStore::new();
        let mut meta = test.create().meta().clone();
        assert!(!meta.was_cut_off_by_restart());
        meta.started_at.seconds = 1;
        assert!(meta.was_cut_off_by_restart());
        meta.ended_at = Some(Timestamp::now());
        assert!(!meta.was_cut_off_by_restart());
    }

    #[test]
    fn only_expected_state_changes_are_allowed() {
        use State::{Applying, Discarded, Kept, Pending, Running};
        let all = [Running, Pending, Applying, Kept, Discarded];
        let allowed: Vec<_> = all
            .iter()
            .flat_map(|from| all.iter().map(move |to| (*from, *to)))
            .filter(|(from, to)| from.can_become(*to))
            .collect();
        let expected = [
            (Running, Pending),
            (Pending, Applying),
            (Pending, Discarded),
            // A keep that was undone.
            (Applying, Pending),
            (Applying, Kept),
        ];
        assert_eq!(allowed, expected);

        let test = TestStore::new();
        let mut session = test.create();
        assert!(matches!(
            session.set_state(Kept),
            Err(Error::Transition { .. })
        ));
        assert_eq!(session.meta().state, Running);
        session.set_state(Pending).unwrap();
        let id = session.meta().id.clone();
        drop(session);
        assert_eq!(test.store.session(&id).unwrap().meta().state, Pending);
    }

    #[test]
    fn unknown_fields_are_ignored_and_unknown_versions_refused() {
        let test = TestStore::new();
        let id = test.create().meta().id.clone();
        test.edit_meta(&id, |meta| meta["added_later"] = true.into());
        assert!(test.store.session(&id).is_ok());
        // A future version may drop fields that this one needs.
        test.edit_meta(&id, |meta| {
            *meta = serde_json::json!({ "format_version": 2 })
        });
        let error = test.store.session(&id).unwrap_err();
        assert!(matches!(error, Error::Version { found: 2, .. }), "{error}");
    }

    #[test]
    fn a_damaged_session_does_not_hide_the_others() {
        let test = TestStore::new();
        let ids: Vec<_> = (0..3).map(|_| test.create().meta().id.clone()).collect();
        // Sessions created this quickly can share a start time.
        for (id, seconds) in ids.iter().zip(1..) {
            test.edit_meta(id, |meta| meta["started_at"]["seconds"] = seconds.into());
        }
        fs::write(test.root.join("sessions").join(&ids[1]).join(META), "{").unwrap();
        let list = test.store.list().unwrap();
        assert_eq!(list.len(), 3);
        let good: Vec<_> = list[..2]
            .iter()
            .map(|s| &s.as_ref().unwrap().meta.id)
            .collect();
        assert_eq!(good, [&ids[2], &ids[0]], "newest first");
        assert!(matches!(list[2], Err(Error::Format { .. })));
    }

    #[test]
    fn ids_cannot_leave_the_session_directory() {
        let test = TestStore::new();
        for id in ["", "..", "../x", "/etc", "7F3A", "7f3", "7f3a0", "7f/a"] {
            assert!(
                matches!(test.store.session(id), Err(Error::InvalidId(_))),
                "{id}"
            );
        }
        assert!(matches!(
            test.store.session("0000"),
            Err(Error::NotFound(_))
        ));
    }

    #[test]
    fn the_state_directory_follows_the_xdg_rules() {
        let root = |state: Option<&str>, home: Option<&str>| {
            default_root(state.map(Into::into), home.map(Into::into)).ok()
        };
        let path = |p: &str| Some(PathBuf::from(p));
        assert_eq!(root(Some("/s"), Some("/h")), path("/s/recorder"));
        assert_eq!(root(None, Some("/h")), path("/h/.local/state/recorder"));
        assert_eq!(
            root(Some("relative"), Some("/h")),
            path("/h/.local/state/recorder")
        );
        assert_eq!(root(Some(""), None), None);
    }
}
