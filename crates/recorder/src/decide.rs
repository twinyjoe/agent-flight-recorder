//! Asks what to do with a session's changes.

use std::io::{self, BufRead, Write};

/// Asks until the user types one of the words. An empty line or the end of the
/// input is no choice, which leaves everything as it is. Keeping and discarding
/// both take a whole word, so a stray key does neither.
pub fn ask(
    input: &mut impl BufRead,
    out: &mut impl Write,
    question: &str,
    words: &[&'static str],
) -> io::Result<Option<&'static str>> {
    loop {
        write!(out, "{question}: ")?;
        out.flush()?;
        let mut line = Vec::new();
        if input.read_until(b'\n', &mut line)? == 0 {
            writeln!(out)?;
            return Ok(None);
        }
        let answer = line.trim_ascii();
        if answer.is_empty() {
            return Ok(None);
        }
        if let Some(word) = words.iter().find(|word| word.as_bytes() == answer) {
            return Ok(Some(word));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_words_count() {
        let choice = |input: &str| {
            let words = ["keep", "discard"];
            ask(&mut input.as_bytes(), &mut Vec::new(), "?", &words).unwrap()
        };
        assert_eq!(choice("discard\n"), Some("discard"));
        assert_eq!(choice(" keep \n"), Some("keep"));
        assert_eq!(choice("\ndiscard\n"), None);
        assert_eq!(choice(""), None);
        for wrong in [
            "d\n",
            "k\n",
            "y\n",
            "Discard\n",
            "keep discard\n",
            "kee",
            "\u{1b}[A\n",
        ] {
            assert_eq!(choice(wrong), None, "{wrong}");
        }
        assert_eq!(choice("discrad\ndiscard\n"), Some("discard"));
    }
}
