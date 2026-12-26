//! The `recorder` command.

use std::ffi::OsStr;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use recorder_core::display;
use recorder_core::session::{Store, Summary};

/// Record what an AI coding agent does, then keep or discard its file changes.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List sessions and their state
    List,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::List => list(),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("recorder: {error:#}");
            ExitCode::FAILURE
        }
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
