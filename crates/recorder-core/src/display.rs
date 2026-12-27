//! Makes names safe to print. The agent chooses file names and arguments, and
//! raw control characters in them could alter the terminal.

use std::ffi::OsStr;
use std::fmt::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// Columns between tab stops.
const TAB: usize = 4;

/// Escapes control characters, invisible direction marks, backslashes and bytes
/// that are not UTF-8. Everything else is unchanged.
pub fn escape(text: &OsStr) -> String {
    let mut out = String::new();
    for chunk in text.as_bytes().utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '\n' => out.push_str("\\n"),
                '\t' => out.push_str("\\t"),
                '\\' => out.push_str("\\\\"),
                c if c.is_control() || is_invisible(c) => {
                    out.extend(c.escape_unicode());
                }
                c => out.push(c),
            }
        }
        for byte in chunk.invalid() {
            // Writing to a String cannot fail.
            let _ = write!(out, "\\x{byte:02x}");
        }
    }
    out
}

/// Escapes a line of a file, and returns it with whether it was cut after `max`
/// characters. Tabs become spaces, and a backslash stays single, because source
/// code is full of them.
pub fn line(text: &[u8], max: usize) -> (String, bool) {
    let mut out = String::new();
    // Counted along, because a line can be very long.
    let mut length = 0;
    for chunk in text.utf8_chunks() {
        for c in chunk.valid().chars() {
            let before = out.len();
            match c {
                '\t' => out.extend(std::iter::repeat_n(' ', TAB - length % TAB)),
                '\r' => out.push_str("\\r"),
                c if c.is_control() || is_invisible(c) => out.extend(c.escape_unicode()),
                c => out.push(c),
            }
            length += out[before..].chars().count();
            if length > max {
                return (out.chars().take(max).collect(), true);
            }
        }
        for byte in chunk.invalid() {
            // Writing to a String cannot fail.
            let _ = write!(out, "\\x{byte:02x}");
            length += 4;
        }
    }
    (out.chars().take(max).collect(), length > max)
}

pub fn path(path: &Path) -> String {
    escape(path.as_os_str())
}

/// Characters that reorder the text around them, or that cannot be seen. Whole
/// sentences can be hidden in the last range. The two selectors that choose
/// between text and emoji are left out, because they are common.
fn is_invisible(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{034f}' | '\u{061c}' | '\u{115f}'..='\u{1160}'
        | '\u{17b4}'..='\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}'
        | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}'
        | '\u{fe00}'..='\u{fe0d}' | '\u{feff}' | '\u{ffa0}' | '\u{fff9}'..='\u{fffb}'
        | '\u{e0000}'..='\u{e0fff}')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn escaped(bytes: &[u8]) -> String {
        escape(OsStr::from_bytes(bytes))
    }

    #[test]
    fn ordinary_names_are_unchanged() {
        assert_eq!(
            escaped("src/naïve file-1.rs 日本".as_bytes()),
            "src/naïve file-1.rs 日本"
        );
    }

    #[test]
    fn terminal_control_is_escaped() {
        assert_eq!(
            escaped(b"a\x1b[2Jb\r\n\t\x7f"),
            "a\\u{1b}[2Jb\\u{d}\\n\\t\\u{7f}"
        );
        assert_eq!(escaped("\u{9b}2J".as_bytes()), "\\u{9b}2J");
        assert_eq!(escaped("exe\u{202e}txt".as_bytes()), "exe\\u{202e}txt");
        // A letter from a hidden message, and an emoji.
        assert_eq!(escaped("a\u{e0041}".as_bytes()), "a\\u{e0041}");
        assert_eq!(escaped("❤\u{fe0f}".as_bytes()), "❤\u{fe0f}");
    }

    #[test]
    fn lines_look_as_in_an_editor() {
        let shown = |bytes: &[u8]| line(bytes, 12).0;
        assert_eq!(shown(b"\ta\tb\\n"), "    a   b\\n");
        assert_eq!(shown("日\t\u{ad}".as_bytes()), "日   \\u{ad}");
        assert_eq!(line(b"abcdefghijkl", 12), ("abcdefghijkl".into(), false));
        assert_eq!(line(b"abcdefghijklm", 12), ("abcdefghijkl".into(), true));
        assert_eq!(line(b"\xff\xff\xff\xff", 12).0, r"\xff\xff\xff");
        assert!(line(b"\xff\xff\xff\xff", 12).1);
    }

    #[test]
    fn escapes_cannot_be_forged() {
        assert_eq!(escaped(b"a\\n"), "a\\\\n");
        assert_eq!(escaped(b"\xff\xfe"), "\\xff\\xfe");
    }
}
