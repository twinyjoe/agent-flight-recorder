//! Stops and fails a keep at every point where it could happen. The upper
//! directory is made by hand here; the tests of `recorder` use real overlays.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use nix::sys::stat::{SFlag, mknod};

use super::*;
use crate::session::Store;

#[derive(Clone, Copy, Debug)]
enum Fault {
    /// Ends the keep at once, as `kill -9` would.
    Kill,
    /// Fails as a full disk would.
    Fail,
}

thread_local! {
    static PASSED: Cell<u32> = const { Cell::new(0) };
    static FAULTS: RefCell<VecDeque<(u32, Fault)>> = const { RefCell::new(VecDeque::new()) };
}

pub(super) fn checkpoint() -> Result<()> {
    let passed = PASSED.get();
    PASSED.set(passed + 1);
    let fault = FAULTS.with_borrow_mut(|faults| {
        let due = faults.front().is_some_and(|(at, _)| *at == passed);
        due.then(|| faults.pop_front()).flatten()
    });
    match fault {
        None => Ok(()),
        Some((_, Fault::Kill)) => resume_unwind(Box::new("killed")),
        Some((_, Fault::Fail)) => Err(Error::Io {
            action: "pass",
            path: "checkpoint".into(),
            source: io::ErrorKind::StorageFull.into(),
        }),
    }
}

struct Test {
    root: PathBuf,
    project: PathBuf,
    store: Store,
    id: String,
}

fn write(path: &Path, content: &str, mode: u32) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
    chmod(path, mode);
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn whiteout(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    mknod(path, SFlag::S_IFCHR, Mode::empty(), 0).unwrap();
}

impl Test {
    /// A project and a pending session with one change of every kind.
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        // In memory if possible: these tests flush thousands of times.
        let shared = PathBuf::from("/dev/shm");
        let base = if shared.is_dir() {
            shared
        } else {
            std::env::temp_dir()
        };
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = base.join(format!("recorder-keep-{}-{number}", std::process::id()));
        let project = root.join("project");
        for name in [
            "edited",
            "same",
            "gone",
            "mode",
            "to-dir",
            "dir/a",
            "dir/sub/b",
            "to-file/x",
        ] {
            write(&project.join(name), &format!("old {name}"), 0o644);
        }
        write(&project.join("shut/gone"), "old", 0o644);
        write(&project.join("shut-dir/x"), "old", 0o644);
        chmod(&project.join("shut"), 0o555);
        chmod(&project.join("shut-dir"), 0o555);
        fs::create_dir(project.join("closing")).unwrap();
        symlink("same", project.join("link")).unwrap();

        let store = Store::open(&root.join("state")).unwrap();
        let mut session = store.create(&["agent".into()], &project, false).unwrap();
        session.create_overlay_directories(&project).unwrap();
        let upper = session.upper();
        write(&upper.join("edited"), "new, and longer", 0o644);
        write(&upper.join("mode"), "old mode", 0o755);
        write(&upper.join("to-dir/inner/file"), "new", 0o600);
        write(&upper.join("to-file"), "new", 0o644);
        write(&upper.join("added"), "new", 0o000);
        write(&upper.join("new-dir/deep/file"), "new", 0o444);
        symlink("/nowhere", upper.join("new-dir/link")).unwrap();
        fs::hard_link(upper.join("new-dir/deep/file"), upper.join("second-name")).unwrap();
        chmod(&upper.join("new-dir/deep"), 0o555);
        chmod(&upper.join("new-dir"), 0o500);
        fs::remove_file(upper.join("link")).ok();
        symlink("edited", upper.join("link")).unwrap();
        for name in ["gone", "dir", "shut/gone", "shut-dir"] {
            whiteout(&upper.join(name));
        }
        chmod(&upper.join("shut"), 0o555);
        write(&upper.join("closing/new"), "new", 0o644);
        chmod(&upper.join("closing"), 0o555);
        session.set_state(State::Pending).unwrap();
        Self {
            root,
            project,
            store,
            id: session.meta().id.clone(),
        }
    }

    fn session(&self) -> Session {
        self.store.session(&self.id).unwrap()
    }

    /// Content, mode, kind and time of everything. Directories have a time only
    /// `with_times`, because a finished keep changes it.
    fn tree(&self, with_times: bool) -> BTreeMap<PathBuf, String> {
        let mut all = BTreeMap::new();
        let mut next = vec![self.project.clone()];
        while let Some(path) = next.pop() {
            let m = fs::symlink_metadata(&path).unwrap();
            let content = if m.is_dir() {
                let entries = fs::read_dir(&path).unwrap();
                next.extend(entries.map(|entry| entry.unwrap().path()));
                String::new()
            } else if m.is_symlink() {
                format!("{:?}", fs::read_link(&path).unwrap())
            } else {
                fs::read_to_string(&path).unwrap_or_else(|_| format!("closed, {}", m.len()))
            };
            let time = (with_times || !m.is_dir()).then(|| (m.mtime(), m.mtime_nsec()));
            let name = path.strip_prefix(&self.project).unwrap().to_owned();
            all.insert(name, format!("{:o} {time:?} {content}", m.mode()));
        }
        all
    }

    fn assert_kept(&self) {
        let upper = |name: &str| self.project.join(name);
        let read = |name: &str| fs::read_to_string(upper(name)).unwrap();
        let mode = |name: &str| fs::symlink_metadata(upper(name)).unwrap().mode() & 0o7777;
        assert_eq!(read("edited"), "new, and longer");
        assert_eq!((read("mode").as_str(), mode("mode")), ("old mode", 0o755));
        assert_eq!(
            (
                read("to-dir/inner/file").as_str(),
                mode("to-dir/inner/file")
            ),
            ("new", 0o600)
        );
        assert_eq!(read("to-file"), "new");
        assert_eq!(mode("added"), 0);
        assert_eq!((mode("new-dir"), mode("new-dir/deep")), (0o500, 0o555));
        assert_eq!(
            fs::read_link(upper("new-dir/link")).unwrap(),
            Path::new("/nowhere")
        );
        assert_eq!(fs::read_link(upper("link")).unwrap(), Path::new("edited"));
        let inode = |name: &str| fs::metadata(upper(name)).unwrap().ino();
        assert_eq!(inode("second-name"), inode("new-dir/deep/file"));
        assert_eq!(
            (read("closing/new").as_str(), mode("closing")),
            ("new", 0o555)
        );
        assert_eq!((read("same").as_str(), mode("shut")), ("old same", 0o555));
        assert_eq!(fs::read_dir(upper("shut")).unwrap().count(), 0);
        let mut names: Vec<_> = fs::read_dir(&self.project)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        let expected = [
            "added",
            "closing",
            "edited",
            "link",
            "mode",
            "new-dir",
            "same",
            "second-name",
            "shut",
            "to-dir",
            "to-file",
        ];
        assert_eq!(names, expected);
    }

    fn assert_nothing_is_left(&self) {
        let mut left: Vec<_> = fs::read_dir(self.store.path().join(&self.id))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        left.sort();
        assert_eq!(left, ["lock", "meta.json"]);
    }
}

impl Drop for Test {
    fn drop(&mut self) {
        // Some directories are closed, which stops `remove_dir_all`.
        let base = open_project(self.root.parent().unwrap()).unwrap();
        let name = remove::c_string(self.root.file_name().unwrap()).unwrap();
        let _ = remove::remove_directory(&base, &name);
    }
}

/// Keeps with these faults. Returns the result, unless the keep was killed, and
/// whether every fault happened.
fn keep_with(test: &Test, faults: &[(u32, Fault)]) -> (Option<Result<Outcome>>, bool) {
    let mut session = test.session();
    PASSED.set(0);
    FAULTS.set(faults.iter().copied().collect());
    let result = catch_unwind(AssertUnwindSafe(|| session.keep(false))).ok();
    let all = FAULTS.take().is_empty();
    (result, all)
}

/// Continues as `recorder review` would, and checks the result.
fn finish(test: &Test, before: &BTreeMap<PathBuf, String>, context: &str) {
    test.store.clean_up().unwrap();
    let mut session = test.session();
    session
        .recover()
        .unwrap_or_else(|e| panic!("{context}: {e:?}"));
    match session.meta().state {
        State::Pending => assert_eq!(&test.tree(true), before, "{context}"),
        State::Applying | State::Kept => {}
        state => panic!("{context}: {state}"),
    }
    if session.meta().state != State::Kept {
        match session.keep(false) {
            Ok(Outcome::Kept(kept)) => assert!(kept.leftover.is_none(), "{context}"),
            other => panic!("{context}: {other:?}"),
        }
    }
    drop(session);
    test.assert_kept();
    test.assert_nothing_is_left();
}

#[test]
fn every_kind_of_change_is_kept() {
    let test = Test::new();
    let old_time = fs::metadata(test.session().upper().join("edited"))
        .unwrap()
        .mtime_nsec();
    let (result, _) = keep_with(&test, &[]);
    let Some(Ok(Outcome::Kept(kept))) = result else {
        panic!("{result:?}");
    };
    assert!(kept.leftover.is_none() && kept.special.is_empty() && kept.attributes.is_empty());
    assert_eq!(test.session().meta().state, State::Kept);
    test.assert_kept();
    test.assert_nothing_is_left();
    let new_time = fs::metadata(test.project.join("edited"))
        .unwrap()
        .mtime_nsec();
    assert_eq!(new_time, old_time);
}

#[test]
fn a_keep_killed_anywhere_can_be_finished() {
    for at in 0.. {
        let test = Test::new();
        let before = test.tree(true);
        let (_, happened) = keep_with(&test, &[(at, Fault::Kill)]);
        finish(&test, &before, &format!("killed at {at}"));
        if !happened {
            assert!(at > 40, "only {at} points");
            break;
        }
    }
}

#[test]
fn a_keep_that_fails_anywhere_puts_everything_back() {
    for at in 0.. {
        let test = Test::new();
        let before = test.tree(true);
        let (result, happened) = keep_with(&test, &[(at, Fault::Fail)]);
        let context = format!("failed at {at}");
        match (test.session().meta().state, result) {
            (State::Pending, Some(Err(_))) => assert_eq!(test.tree(true), before, "{context}"),
            (State::Kept, Some(Ok(Outcome::Kept(kept)))) => {
                assert_eq!(kept.leftover.is_some(), happened, "{context}");
            }
            other => panic!("{context}: {other:?}"),
        }
        finish(&test, &before, &context);
        if !happened {
            break;
        }
    }
}

#[test]
fn a_keep_killed_while_it_is_undone_puts_everything_back() {
    let mut rounds = 0;
    // Every third point is enough here, because each is followed by them all.
    for failed in (0..).step_by(3) {
        for killed in failed + 1.. {
            let test = Test::new();
            let before = test.tree(true);
            let faults = [(failed, Fault::Fail), (killed, Fault::Kill)];
            let (result, happened) = keep_with(&test, &faults);
            let context = format!("failed at {failed}, killed at {killed}");
            finish(&test, &before, &context);
            if !happened {
                if matches!(result, Some(Ok(Outcome::Kept(Kept { leftover: None, .. })))) {
                    // Not even the first fault happened.
                    assert!(rounds > 200, "only {rounds} rounds");
                    return;
                }
                break;
            }
            rounds += 1;
        }
    }
}

/// Lets the user write `files` after a keep was killed at every point, and
/// checks that what they wrote is still there after the next review.
fn write_after_a_kill(files: &[&str]) {
    let content = "by the user, with a length of its own";
    let mut stuck = 0;
    for at in 0.. {
        let test = Test::new();
        let (_, happened) = keep_with(&test, &[(at, Fault::Kill)]);
        if !happened {
            assert!(at > 40, "only {at} points");
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
        let written: Vec<_> = files
            .iter()
            .map(|name| test.project.join(name))
            // Some do not exist, or are closed, at some of the points.
            .filter(|path| {
                path.parent().is_some_and(Path::is_dir) && fs::write(path, content).is_ok()
            })
            .collect();
        let mut session = test.session();
        // Finished, refused or stuck: all are fine as long as nothing is lost.
        let _ = session.recover().and_then(|()| session.keep(false));
        if session.meta().state == State::Applying {
            stuck += 1;
            // The error asks the user to move one of the versions away.
            for path in &written {
                let aside = test.root.join(path.file_name().unwrap());
                fs::rename(path, &aside).unwrap();
                assert_eq!(fs::read_to_string(aside).unwrap(), content);
            }
            session.recover().unwrap();
            assert_eq!(session.meta().state, State::Pending, "{files:?} at {at}");
            for name in ["edited", "gone", "mode", "same"] {
                let path = test.project.join(name);
                if !written.contains(&path) || name == "edited" {
                    let now = fs::read_to_string(path).unwrap();
                    assert_eq!(now, format!("old {name}"), "{files:?} at {at}");
                }
            }
            continue;
        }
        drop(session);
        let _ = test.store.clean_up();
        for path in written {
            let now = fs::read_to_string(&path).unwrap_or_default();
            assert_eq!(now, content, "{} at {at}", path.display());
        }
    }
    println!("{files:?}: neither finished nor undone at {stuck} points");
}

#[test]
fn changes_by_the_user_during_an_interrupted_keep_are_never_lost() {
    for name in [
        "edited",
        "to-dir/inner/file",
        "same",
        "added-by-user",
        "closing/new",
    ] {
        write_after_a_kill(&[name]);
    }
    // `dir` is deleted late, so the change in it makes the keep go back over
    // the other file.
    for name in [
        "edited",
        "to-dir/inner/file",
        "to-dir/by-user",
        "to-file",
        "second-name",
    ] {
        write_after_a_kill(&[name, "dir/a"]);
    }
}

#[test]
fn an_edit_that_hides_itself_is_noticed() {
    let test = Test::new();
    let mut session = test.session();
    let Ok((mut keep, _)) = Keep::plan(&mut session, false).unwrap() else {
        panic!("a conflict");
    };
    keep.stage().unwrap();
    std::thread::sleep(Duration::from_millis(5));
    // The same size and modification time as before.
    let path = test.project.join("edited");
    let time = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(&path, "OLD EDITED").unwrap();
    let file = fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(time).unwrap();
    assert!(matches!(keep.apply(), Err(Stop::Conflict(path)) if path == Path::new("edited")));
    keep.undo(&mut session).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "OLD EDITED");
}

#[test]
fn a_change_during_the_keep_puts_everything_back() {
    let test = Test::new();
    let mut session = test.session();
    let Ok((mut keep, _)) = Keep::plan(&mut session, false).unwrap() else {
        panic!("a conflict");
    };
    keep.stage().unwrap();
    // `dir` is deleted near the end, when most other steps are done.
    fs::write(test.project.join("dir/sub/b"), "by the user").unwrap();
    let before = test.tree(true);
    match keep.apply() {
        Err(Stop::Conflict(path)) => assert_eq!(path, Path::new("dir")),
        _ => panic!("no conflict"),
    }
    keep.undo(&mut session).unwrap();
    let mut after = test.tree(true);
    let stage = Path::new(&format!(".recorder-{}", test.id)).to_owned();
    let mut before: BTreeMap<_, _> = before
        .into_iter()
        .filter(|(path, _)| !path.starts_with(&stage))
        .collect();
    // The staging directory was still there for the first listing.
    before.remove(Path::new(""));
    after.remove(Path::new(""));
    assert_eq!(before, after);
    assert_eq!(session.meta().state, State::Pending);
    // The user's change is still noticed, and nothing else looks like one.
    let Ok(Outcome::Conflicts(conflicts)) = session.keep(false) else {
        panic!("no conflict");
    };
    let expected = Conflict {
        path: "dir".into(),
        reason: Reason::Changed,
    };
    assert_eq!(conflicts, [expected]);
}

#[test]
fn a_missing_staging_directory_does_not_look_finished() {
    let test = Test::new();
    // Killed right after everything was staged, before the first step.
    let mut session = test.session();
    let Ok((mut keep, _)) = Keep::plan(&mut session, false).unwrap() else {
        panic!("a conflict");
    };
    keep.stage().unwrap();
    drop(keep);
    let stage = format!(".recorder-{}", test.id);
    let project = open_project(&test.project).unwrap();
    remove::remove_directory(&project, &CString::new(stage).unwrap()).unwrap();
    assert!(session.keep(false).is_err());
    assert_eq!(session.meta().state, State::Applying);
    assert_eq!(
        fs::read_to_string(test.project.join("edited")).unwrap(),
        "old edited"
    );
}
