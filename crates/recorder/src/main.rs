//! The `recorder` command.

mod commands;
mod decide;
mod report;
mod screen;

use std::ffi::{OsStr, OsString};
use std::io::{self, BufWriter, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use recorder_core::changes::{self, ChangeList};
use recorder_core::helper::INSTALLED;
use recorder_core::keep::Outcome;
use recorder_core::project::{self, Warning};
use recorder_core::run::{self, Missing, Notice};
use recorder_core::session::{Session, State, Store, Summary};
use recorder_core::summary::{self, Row};
use recorder_core::{Error, display};
use screen::{Answer, Subject};

/// A long list would push the agent's own last words off the screen.
const ROWS_AFTER_RUN: usize = 40;
/// Enough to recognise a command, on a screen.
const COMMAND_LENGTH: usize = 200;
/// The exit status when `recorder` itself fails.
const FAILURE: u8 = 125;

/// Record what an AI coding agent does, then keep or discard its file changes.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run a command in the current directory and capture its file changes
    Run {
        /// Do not record the commands that it runs, only its file changes
        #[arg(long)]
        no_commands: bool,
        /// The command and its arguments
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<OsString>,
    },
    /// List sessions and their state
    List,
    /// Show what a session changed
    Review {
        /// The session ID. Without it, the newest pending session
        id: Option<String>,
    },
    /// List the commands that a session ran
    Commands {
        /// Also list what Claude Code runs for itself, and the scripts around Claude's commands
        #[arg(long)]
        all: bool,
        /// The session ID. Without it, the newest session
        id: Option<String>,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Run {
            no_commands,
            command,
        } => run(&command, !no_commands),
        Command::List => list().map(|()| ExitCode::SUCCESS),
        Command::Review { id } => {
            report::ignore_closed_pipe(review(id)).map(|()| ExitCode::SUCCESS)
        }
        Command::Commands { all, id } => {
            report::ignore_closed_pipe(list_commands(id, all)).map(|()| ExitCode::SUCCESS)
        }
    };
    result.unwrap_or_else(|error| {
        eprintln!("recorder: {error:#}");
        failure_code(&error)
    })
}

/// Like `env` and similar tools, `run` uses codes that commands rarely use, so
/// that its own failures can be told apart from the agent's.
fn failure_code(error: &anyhow::Error) -> ExitCode {
    match error.downcast_ref() {
        Some(Error::Start { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
            ExitCode::from(127)
        }
        Some(Error::Start { .. }) => ExitCode::from(126),
        _ => ExitCode::from(FAILURE),
    }
}

fn run(command: &[OsString], record_commands: bool) -> anyhow::Result<ExitCode> {
    let store = Store::open(&Store::default_root()?)?;
    clean_up(&store);
    let project = project::check(&store, Path::new("."))?;
    for warning in project::warnings(&store, &project)? {
        eprintln!("recorder: warning: {}", describe(&warning));
    }
    let shown = short_path(&project, std::env::home_dir());
    let mut session = run::run(
        &store,
        &project,
        command,
        record_commands.then_some(Path::new(INSTALLED)),
        |session| {
            let commands = if record_commands {
                ""
            } else {
                " Commands are not recorded."
            };
            eprintln!(
                "recorder: recording session {} in {shown}. Your files change only if you keep \
                 them.{commands}",
                session.meta().id
            );
        },
        |notice| match notice {
            Notice::StillRunning(count) => eprintln!(
                "recorder: the command has ended, but {count} of its processes are still \
                 running. Waiting for them. Press Ctrl-C to stop them."
            ),
            Notice::Stopping => eprintln!("recorder: stopping the remaining processes."),
            Notice::Incomplete(missing) => {
                eprintln!("recorder: warning: {}", describe_missing(missing));
            }
        },
    )
    .map_err(with_advice)?;
    let id = session.meta().id.clone();
    let exit_code = session.meta().exit_code.unwrap_or(FAILURE);
    eprint!("recorder: session {id} has ended. ");
    if let Some(line) = summarize_commands(&session) {
        eprintln!("{line}");
    }
    // The agent's exit status matters more than the rest, which `review` can
    // repeat. So report a failure here, but do not return it.
    let screen = screen::is_possible();
    if let Err(error) = conclude(&mut io::stderr(), &mut session, &[], screen, ROWS_AFTER_RUN) {
        eprintln!("recorder: {error:#}");
        eprintln!("recorder: see `recorder review {id}`.");
    }
    Ok(ExitCode::from(exit_code))
}

/// Says how to install the helper, if that is what went wrong.
fn with_advice(error: Error) -> anyhow::Error {
    let advice = match error {
        Error::HelperMissing(_) | Error::HelperOutdated | Error::HelperUnprivileged => {
            // Both programs are built into the same directory.
            let built = std::env::current_exe().unwrap_or_default();
            install_commands(&built.with_file_name("recorder-bpf"))
        }
        Error::HelperFailed(_) | Error::Helper { .. } => String::new(),
        error => return error.into(),
    };
    anyhow::anyhow!(
        "{:#}. Nothing was started, and your files have not changed.{advice}\n\
         To record only file changes, use `recorder run --no-commands`.",
        anyhow::Error::new(error)
    )
}

fn install_commands(built: &Path) -> String {
    // Within single quotes, a shell takes everything literally.
    let built = display::path(built).replace('\'', r"'\''");
    format!(
        "\nInstall it with these commands, once and after each update:\n\n  \
         sudo install -D -o root -g root -m 0755 '{built}' {INSTALLED}\n  \
         sudo setcap cap_bpf,cap_perfmon+ep {INSTALLED}\n"
    )
}

fn describe_missing(missing: Missing) -> String {
    match missing {
        Missing::Rest => "the helper that records commands ended too early, so the commands after \
             that are missing. File changes are not affected."
            .into(),
        Missing::Unwritten(kind) => format!(
            "the command log could not be written ({kind}), so the commands after that are \
             missing. File changes are not affected."
        ),
        Missing::Some { events, processes } => format!(
            "commands came too fast to record all of them. Missing are {events} events, and \
             everything that {processes} processes did. File changes are not affected."
        ),
    }
}

/// Old leftovers only take up space, so they must not stop anything.
fn clean_up(store: &Store) {
    if let Err(error) = store.clean_up() {
        eprintln!("recorder: warning: {:#}", anyhow::Error::new(error));
    }
}

/// Shows the changes of a session and lets the user decide, in the review screen
/// or as text. The screen repeats the notices, because it covers them.
fn conclude(
    out: &mut impl Write,
    session: &mut Session,
    notices: &[String],
    screen: bool,
    limit: usize,
) -> anyhow::Result<()> {
    let id = session.meta().id.clone();
    let path = PathBuf::from(&session.meta().project.0);
    let project = short_path(&path, std::env::home_dir());
    let answer = match changes::read(&path, &session.upper()) {
        Ok(list) if list.is_empty() => {
            writeln!(out, "No file changes.")?;
            session.discard()?;
            writeln!(
                out,
                "Session {id} is closed, as there is nothing to keep or discard."
            )?;
            return Ok(());
        }
        Ok(list) => {
            let rows = summary::rows(&list, &path, &session.upper(), &session.scratch());
            let shown = if screen {
                // What is above has to be there when the screen closes again.
                out.flush()?;
                show_screen(session, &project, notices, &list, &rows).map(Some)
            } else {
                Ok(None)
            };
            match shown {
                Ok(Some(answer)) => {
                    if answer == Answer::Later {
                        writeln!(out, "Your files have not changed.")?;
                    }
                    answer
                }
                Ok(None) => {
                    report::print(out, &id, &list, &rows, limit)?;
                    ask_for_answer(out, &project)?
                }
                Err(error) => {
                    writeln!(out, "The review screen cannot be used: {error:#}")?;
                    report::print(out, &id, &list, &rows, limit)?;
                    ask_for_answer(out, &project)?
                }
            }
        }
        // The user can still discard them.
        Err(error) => {
            let error = anyhow::Error::new(error);
            writeln!(out, "The changes could not be listed: {error:#}")?;
            ask_for_answer(out, &project)?
        }
    };
    match answer {
        Answer::Keep => keep(out, session, &project)?,
        Answer::Discard => {
            session.discard()?;
            writeln!(out, "Discarded the changes of session {id}.")?;
        }
        Answer::Later => writeln!(
            out,
            "Session {id} is pending. Decide later with `recorder review {id}`."
        )?,
    }
    out.flush()?;
    Ok(())
}

fn show_screen(
    session: &Session,
    project: &str,
    notices: &[String],
    list: &ChangeList,
    rows: &[Row],
) -> anyhow::Result<Answer> {
    let meta = session.meta();
    let mut notices = notices.to_vec();
    if let Some((first, others)) = list.unreadable.split_first() {
        let more = match others.len() {
            0 => String::new(),
            more => format!(" and {} more", report::number(more as u64)),
        };
        notices.push(format!(
            "Could not read {}{more}, so changes in there are missing here.",
            display::path(first)
        ));
    }
    let old = Path::new(&meta.project.0);
    let log = session.log();
    let commands = match &log {
        Ok(Some(log)) => {
            if let Some(missing) = commands::missing(log) {
                notices.push(format!("The list of commands is incomplete: {missing}."));
            }
            Ok(commands::List::new(log, old, false))
        }
        Ok(None) => Err("commands not recorded"),
        Err(error) => {
            notices.push(format!("The commands could not be read: {error}."));
            Err("commands unknown")
        }
    };
    let command: Vec<String> = meta
        .command
        .iter()
        .map(|arg| display::escape(&arg.0))
        .collect();
    screen::show(&Subject {
        id: &meta.id,
        command: command.join(" "),
        project,
        lasted: meta.ended_at.map(|end| meta.started_at.until(end)),
        files: report::total(list),
        commands,
        notices,
        rows,
        list,
        old,
        new: &session.upper(),
    })
}

fn ask_for_answer(out: &mut impl Write, project: &str) -> io::Result<Answer> {
    writeln!(out, "Your files have not changed.")?;
    let question = format!(
        "Type \"keep\" to write the changes to {project}, \"discard\" to delete them for good, or \
         press Enter to decide later"
    );
    Ok(match ask(out, &question, &["keep", "discard"])? {
        Some("keep") => Answer::Keep,
        Some(_) => Answer::Discard,
        None => Answer::Later,
    })
}

/// Asks, if there is a user to ask.
fn ask(
    out: &mut impl Write,
    question: &str,
    words: &[&'static str],
) -> io::Result<Option<&'static str>> {
    // What the question is about has to be on the screen first.
    out.flush()?;
    if io::stdin().is_terminal() && io::stderr().is_terminal() {
        decide::ask(&mut io::stdin().lock(), &mut io::stderr(), question, words)
    } else {
        Ok(None)
    }
}

fn keep(out: &mut impl Write, session: &mut Session, project: &str) -> anyhow::Result<()> {
    let mut outcome = session.keep(false)?;
    if let Outcome::Conflicts(conflicts) = &outcome {
        report::conflicts(out, conflicts)?;
        if conflicts.iter().all(|c| c.reason.can_be_confirmed()) {
            let question =
                "Type \"keep\" to keep these changes anyway, or press Enter to decide later";
            if ask(out, question, &["keep"])?.is_some() {
                outcome = session.keep(true)?;
                if let Outcome::Conflicts(conflicts) = &outcome {
                    report::conflicts(out, conflicts)?;
                }
            }
        }
    }
    let id = &session.meta().id;
    match outcome {
        Outcome::Kept(kept) => report::kept(out, id, project, &kept)?,
        Outcome::Conflicts(_) => writeln!(
            out,
            "Session {id} is pending, and nothing was kept. Your files are as they were. Decide \
             later with `recorder review {id}`."
        )?,
    }
    out.flush()?;
    Ok(())
}

fn review(id: Option<String>) -> anyhow::Result<()> {
    let store = Store::open(&Store::default_root()?)?;
    clean_up(&store);
    let id = match id {
        Some(id) => id,
        None => {
            let pending = store
                .list()?
                .into_iter()
                .flatten()
                .find(|session| matches!(session.state(), State::Pending | State::Applying));
            match pending {
                Some(session) => session.meta.id,
                None => {
                    println!("No session is pending.");
                    return Ok(());
                }
            }
        }
    };
    let mut session = store.session(&id)?;
    let interrupted = session.meta().state;
    let mut out = BufWriter::new(io::stdout().lock());
    let meta = session.meta().clone();
    let command: Vec<String> = meta
        .command
        .iter()
        .map(|arg| display::escape(&arg.0))
        .collect();
    writeln!(
        out,
        "Session {id}, {}: {} in {}",
        age(meta.started_at.age()),
        command.join(" "),
        short_path(Path::new(&meta.project.0), std::env::home_dir()),
    )?;
    if let Some(line) = summarize_commands(&session) {
        writeln!(out, "{line}")?;
    }
    match meta.state {
        State::Kept | State::Discarded => {
            writeln!(
                out,
                "Its changes were {}, and are no longer stored here.",
                meta.state
            )?;
        }
        State::Running | State::Pending | State::Applying => {
            session.recover()?;
            let mut notices: Vec<String> = Vec::new();
            if meta.was_cut_off_by_restart() {
                notices.push(
                    "The computer restarted during this session. The agent may not have finished, \
                     and files it wrote last may be empty. Check them before you keep anything."
                        .into(),
                );
            } else if meta.ended_at.is_none() {
                notices.push(
                    "Its recorder was interrupted, so the agent may not have finished.".into(),
                );
            }
            if interrupted == State::Applying && session.meta().state == State::Pending {
                notices
                    .push("Keep was interrupted, so your files were put back as they were.".into());
            }
            for notice in &notices {
                writeln!(out, "{notice}")?;
            }
            if session.meta().state == State::Applying {
                finish(&mut out, &mut session)?;
            } else {
                let screen = io::stdout().is_terminal() && screen::is_possible();
                conclude(&mut out, &mut session, &notices, screen, usize::MAX)?;
            }
        }
    }
    out.flush()?;
    Ok(())
}

/// Lets the user finish a keep that was interrupted halfway.
fn finish(out: &mut impl Write, session: &mut Session) -> anyhow::Result<()> {
    let id = session.meta().id.clone();
    let project = short_path(Path::new(&session.meta().project.0), std::env::home_dir());
    writeln!(
        out,
        "Keep was interrupted, so {project} has only part of the changes. The old versions are \
         safe. Do not work there before you finish."
    )?;
    let question = "Type \"keep\" to finish, or press Enter to leave it for now";
    if ask(out, question, &["keep"])?.is_some() {
        keep(out, session, &project)
    } else {
        writeln!(out, "Finish it with `recorder review {id}`.")?;
        Ok(())
    }
}

/// The line about the commands of a session, if they were recorded.
fn summarize_commands(session: &Session) -> Option<String> {
    let id = &session.meta().id;
    match session.log() {
        Ok(log) => log.map(|log| commands::summary(&log, id)),
        // The file changes can still be decided on.
        Err(error) => Some(format!(
            "The commands could not be read: {:#}.",
            anyhow::Error::new(error)
        )),
    }
}

fn list_commands(id: Option<String>, all: bool) -> anyhow::Result<()> {
    let store = Store::open(&Store::default_root()?)?;
    let id = match id {
        Some(id) => id,
        None => match store.list()?.into_iter().flatten().next() {
            Some(session) => session.meta.id,
            None => {
                println!("No sessions yet.");
                return Ok(());
            }
        },
    };
    let (session, log) = store.log(&id)?;
    let mut out = BufWriter::new(io::stdout().lock());
    writeln!(
        out,
        "Session {id}, {}, in {}",
        age(session.meta.started_at.age()),
        short_path(Path::new(&session.meta.project.0), std::env::home_dir()),
    )?;
    match log {
        Some(log) => {
            let options = commands::Options {
                id: &id,
                project: Path::new(&session.meta.project.0),
                running: session.state() == State::Running,
                all,
                limit: io::stdout().is_terminal().then_some(COMMAND_LENGTH),
            };
            commands::print(&mut out, &log, &options)?;
        }
        None => writeln!(out, "Its commands were not recorded.")?,
    }
    out.flush()?;
    Ok(())
}

fn describe(warning: &Warning) -> String {
    match warning {
        Warning::GitDataOutside(path) => format!(
            "this project's Git data is in {}, outside the project. Commits and other Git \
             changes happen there at once and cannot be discarded.",
            display::path(path)
        ),
        Warning::OtherOwner(path) => format!(
            "{} belongs to another user, so the command cannot change it.",
            display::path(path)
        ),
        Warning::AlreadyRunning(id) => format!(
            "session {id} is working on the same files right now. The two sessions do not see \
             each other's changes, and you can keep one only after the other has ended."
        ),
        Warning::AlreadyPending(id) => format!(
            "session {id} for this project is still pending. The new session does not contain \
             its changes."
        ),
    }
}

fn list() -> anyhow::Result<()> {
    let store = Store::open(&Store::default_root()?)?;
    let sessions = store.list()?;
    let mut out = io::stdout().lock();
    if sessions.is_empty() {
        writeln!(out, "No sessions yet.")?;
        return Ok(());
    }
    writeln!(
        out,
        "{:<4}  {:<9}  {:<11}  COMMAND",
        "ID", "STATE", "STARTED"
    )?;
    let mut damaged = Vec::new();
    for session in sessions {
        match session {
            Ok(session) => writeln!(out, "{}", line(&session))?,
            Err(error) => damaged.push(anyhow::Error::new(error)),
        }
    }
    out.flush()?;
    for error in damaged {
        eprintln!("recorder: {error:#}");
    }
    Ok(())
}

fn line(session: &Summary) -> String {
    let meta = &session.meta;
    let command: Vec<String> = meta
        .command
        .iter()
        .map(|arg| display::escape(&arg.0))
        .collect();
    format!(
        "{}  {:<9}  {:<11}  {} in {}",
        display::escape(OsStr::new(&meta.id)),
        session.state(),
        age(meta.started_at.age()),
        command.join(" "),
        short_path(Path::new(&meta.project.0), std::env::home_dir()),
    )
}

/// Writes the home directory as `~`.
fn short_path(path: &Path, home: Option<PathBuf>) -> String {
    match home.as_deref().map(|home| path.strip_prefix(home)) {
        Some(Ok(rest)) if rest.as_os_str().is_empty() => "~".into(),
        Some(Ok(rest)) => format!("~/{}", display::path(rest)),
        _ => display::path(path),
    }
}

fn age(age: Duration) -> String {
    let minutes = age.as_secs() / 60;
    match minutes {
        0 => "just now".into(),
        1..60 => format!("{minutes} min ago"),
        60..1440 => format!("{} h ago", minutes / 60),
        1440..2880 => "1 day ago".into(),
        _ => format!("{} days ago", minutes / 1440),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages_are_short() {
        let text = |seconds| age(Duration::from_secs(seconds));
        assert_eq!(text(59), "just now");
        assert_eq!(text(60), "1 min ago");
        assert_eq!(text(3600), "1 h ago");
        assert_eq!(text(86_400), "1 day ago");
        assert_eq!(text(200_000), "2 days ago");
    }

    #[test]
    fn the_install_commands_can_be_pasted() {
        let text = install_commands(Path::new("/home/joe's code/recorder-bpf"));
        assert!(text.contains(r"0755 '/home/joe'\''s code/recorder-bpf' /usr/local/libexec/"));
    }

    #[test]
    fn the_home_directory_is_shortened() {
        let short = |path| short_path(Path::new(path), Some("/home/joe".into()));
        assert_eq!(short("/home/joe/code/shop"), "~/code/shop");
        assert_eq!(short("/home/joe"), "~");
        assert_eq!(short("/home/joey/x"), "/home/joey/x");
    }
}
