//! Asks what to do with a session's changes.

use std::io::{self, BufRead, Write};

#[derive(Debug, PartialEq, Eq)]
pub enum Choice {
    Discard,
    Later,
}

/// Discarding cannot be undone, so the user has to type the word. An empty line
/// or the end of the input leaves the session as it is.
pub fn ask(input: &mut impl BufRead, out: &mut impl Write) -> io::Result<Choice> {
    loop {
        write!(
            out,
            "Type \"discard\" to delete the changes for good, or press Enter to decide later: "
        )?;
        out.flush()?;
        let mut line = Vec::new();
        if input.read_until(b'\n', &mut line)? == 0 {
            writeln!(out)?;
            return Ok(Choice::Later);
        }
        match line.trim_ascii() {
            b"" => return Ok(Choice::Later),
            b"discard" => return Ok(Choice::Discard),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_word_discards() {
        let choice = |input: &str| ask(&mut input.as_bytes(), &mut Vec::new()).unwrap();
        assert_eq!(choice("discard\n"), Choice::Discard);
        assert_eq!(choice(" discard \n"), Choice::Discard);
        assert_eq!(choice("\ndiscard\n"), Choice::Later);
        assert_eq!(choice(""), Choice::Later);
        for wrong in [
            "d\n",
            "y\n",
            "Discard\n",
            "discard all\n",
            "discar",
            "\u{1b}[A\n",
        ] {
            assert_eq!(choice(wrong), Choice::Later, "{wrong}");
        }
        assert_eq!(choice("discrad\ndiscard\n"), Choice::Discard);
    }
}
