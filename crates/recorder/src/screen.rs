//! The review screen. It only reads, and returns what the user decided, so a bug
//! in it cannot damage files.

mod detail;
mod paint;
mod terminal;
mod theme;
mod view;

use std::io::{self, BufWriter, IsTerminal};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::Duration;

use anyhow::bail;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm;
use ratatui::crossterm::event::{self, Event};
use recorder_core::changes::ChangeList;
use recorder_core::summary::Row;

use crate::commands;
use detail::Done;
use terminal::{Input, Open, PanicHook};
use theme::Theme;
use view::{HEIGHT_MIN, View, WIDTH_MIN};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Keep,
    Discard,
    Later,
}

/// What the screen shows. All text in it is safe to print.
pub struct Subject<'a> {
    pub id: &'a str,
    pub command: String,
    pub project: &'a str,
    /// Missing if the end of the session is not known.
    pub lasted: Option<Duration>,
    /// How many files changed.
    pub files: String,
    /// The commands, or in a few words why there are none.
    pub commands: Result<commands::List<'a>, &'static str>,
    /// What the user has to know before deciding, the most important first.
    pub notices: Vec<String>,
    pub rows: &'a [Row<'a>],
    pub list: &'a ChangeList,
    /// The project directory.
    pub old: &'a Path,
    /// The files of the session.
    pub new: &'a Path,
}

/// How long to wait before looking again whether something has changed.
const PAUSE: Duration = Duration::from_millis(250);
/// The same while something is still being read.
const PAUSE_READING: Duration = Duration::from_millis(20);
/// Most diffs are ready by then. So "Reading..." does not flicker while the user
/// moves through the list.
const PATIENCE: Duration = Duration::from_millis(30);

/// Whether there is a user in front of a terminal that can show the screen.
pub fn is_possible() -> bool {
    let known = std::env::var_os("TERM").is_some_and(|term| !term.is_empty() && term != "dumb");
    known
        && io::stdin().is_terminal()
        && io::stderr().is_terminal()
        && crossterm::terminal::size()
            .is_ok_and(|(width, height)| width >= WIDTH_MIN && height >= HEIGHT_MIN)
}

/// Shows the changes until the user decides. If the terminal is closed, that is
/// no decision.
pub fn show(subject: &Subject) -> anyhow::Result<Answer> {
    let _hook = PanicHook::install();
    // The user can still decide by typing.
    match catch_unwind(AssertUnwindSafe(|| run(subject))) {
        Ok(result) => result,
        Err(_) => bail!("it has a bug and stopped"),
    }
}

fn run(subject: &Subject) -> anyhow::Result<Answer> {
    let open = Open::enter()?;
    // Declared later, so that it is gone before the terminal is restored.
    let mut terminal = Terminal::new(CrosstermBackend::new(BufWriter::new(io::stderr())))?;
    let mut view = View::new(subject, Theme::of_terminal());
    thread::scope(|scope| {
        let (wanted, requests) = channel();
        let (results, done) = channel();
        scope.spawn(move || detail::work(subject, &requests, &results));
        let mut reader = Reader {
            wanted,
            done,
            last: None,
        };
        loop {
            if reader.request(&view)
                && view.is_opening()
                && let Ok(done) = reader.done.recv_timeout(PATIENCE)
            {
                view.receive(done);
            }
            let size = terminal.draw(|frame| view.draw(frame))?.area.as_size();
            // Only now it is known which rows are visible.
            reader.request(&view);
            let mut changed = false;
            while !changed {
                let pause = if view.is_reading() || view.is_painting() {
                    PAUSE_READING
                } else {
                    PAUSE
                };
                match open.wait(pause)? {
                    Input::Closed => return Ok(Answer::Later),
                    Input::Nothing => {}
                    Input::Ready => {
                        let mut stuck = true;
                        while event::poll(Duration::ZERO)? {
                            let answer = match event::read()? {
                                Event::Key(key) if key.is_press() => view.key(key),
                                Event::Mouse(mouse) => view.mouse(mouse),
                                _ => None,
                            };
                            if let Some(answer) = answer {
                                return Ok(answer);
                            }
                            (stuck, changed) = (false, true);
                        }
                        // The library reads only the start of a long pasted text,
                        // which is not meant for this screen anyway.
                        if stuck {
                            terminal::forget_input()?;
                        }
                    }
                }
                for done in reader.done.try_iter() {
                    view.receive(done);
                    changed = true;
                }
                changed |= terminal.size()? != size;
            }
        }
    })
}

/// The thread that reads the files, as seen from here. It ends when this is
/// dropped.
struct Reader {
    wanted: Sender<detail::Wanted>,
    done: Receiver<Done>,
    last: Option<detail::Wanted>,
}

impl Reader {
    /// Asks for what the view is missing, unless that was the last request.
    fn request(&mut self, view: &View) -> bool {
        let wanted = view.wanted();
        if self.last.as_ref() == Some(&wanted) {
            return false;
        }
        self.last = Some(wanted.clone());
        // The thread only ends early if it has a bug. The user can still decide.
        self.wanted.send(wanted).is_ok()
    }
}

#[cfg(test)]
mod tests;
