//! The `recorder` command.

mod report;

use std::ffi::{OsStr, OsString};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use recorder_core::project::{self, Warning};
use recorder_core::run::{self, Notice};
use recorder_core::session::{State, Store, Summary};
use recorder_core::{Error, display};

/// A long list would push the agent's own last words off the screen.
const ROWS_AFTER_RUN: usize = 40;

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
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Run { command } => run(&command),
        Command::List => list().map(|()| ExitCode::SUCCESS),
        Command::Review { id } => {
            report::ignore_closed_pipe(review(id)).map(|()| ExitCode::SUCCESS)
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
        _ => ExitCode::from(125),
    }
}

fn run(command: &[OsString]) -> anyhow::Result<ExitCode> {
    let store = Store::open(&Store::default_root()?)?;
    let project = project::check(&store, Path::new("."))?;
    for warning in project::warnings(&store, &project)? {
        eprintln!("recorder: warning: {}", describe(&warning));
    }
    let shown = short_path(&project, std::env::home_dir());
    let session = run::run(
        &store,
        &project,
        command,
        |session| {
            eprintln!(
                "recorder: recording session {} in {shown}. Your files change only if you keep \
                 them. Commands are not recorded yet.",
                session.meta().id
            );
        },
        |notice| match notice {
            Notice::StillRunning(count) => eprintln!(
                "recorder: the command has ended, but {count} of its processes are still \
                 running. Waiting for them. Press Ctrl-C to stop them."
            ),
            Notice::Stopping => eprintln!("recorder: stopping the remaining processes."),
        },
    )?;
    let id = &session.meta().id;
    eprint!("recorder: session {id} has ended. ");
    // The agent's exit status matters more than a list that `review` can repeat.
    if let Err(error) = report::print(&mut io::stderr(), &session, ROWS_AFTER_RUN) {
        eprintln!("The changes could not be listed: {error:#}");
    }
    eprintln!(
        "recorder: session {id} is pending. Your files have not changed. Keep and discard are \
         not built yet."
    );
    Ok(ExitCode::from(session.meta().exit_code.unwrap_or(125)))
}

fn review(id: Option<String>) -> anyhow::Result<()> {
    let store = Store::open(&Store::default_root()?)?;
    let id = match id {
        Some(id) => id,
        None => {
            let pending = store
                .list()?
                .into_iter()
                .flatten()
                .find(|session| session.state() == State::Pending);
            match pending {
                Some(session) => session.meta.id,
                None => {
                    println!("No session is pending.");
                    return Ok(());
                }
            }
        }
    };
    let session = store.session(&id)?;
    let meta = session.meta();
    let mut out = BufWriter::new(io::stdout().lock());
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
    match meta.state {
        State::Kept | State::Discarded => {
            writeln!(
                out,
                "Its changes were {}, and are no longer stored here.",
                meta.state
            )?;
        }
        State::Running | State::Pending | State::Applying => {
            if meta.state == State::Running {
                writeln!(
                    out,
                    "The recorder was interrupted, so this may be incomplete."
                )?;
            }
            report::print(&mut out, &session, usize::MAX)?;
        }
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
    fn the_home_directory_is_shortened() {
        let short = |path| short_path(Path::new(path), Some("/home/joe".into()));
        assert_eq!(short("/home/joe/code/shop"), "~/code/shop");
        assert_eq!(short("/home/joe"), "~");
        assert_eq!(short("/home/joey/x"), "/home/joey/x");
    }
}
