//! Makes names safe to print. The agent chooses file names and arguments, and
//! raw control characters in them could alter the terminal.

use std::ffi::OsStr;
use std::fmt::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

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

pub fn path(path: &Path) -> String {
    escape(path.as_os_str())
}

/// Characters that hide or reorder the text around them.
fn is_invisible(c: char) -> bool {
    matches!(c,
        '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{feff}')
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
    }

    #[test]
    fn escapes_cannot_be_forged() {
        assert_eq!(escaped(b"a\\n"), "a\\\\n");
        assert_eq!(escaped(b"\xff\xfe"), "\\xff\\xfe");
    }
}
