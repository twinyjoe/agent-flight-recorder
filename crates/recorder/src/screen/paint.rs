//! Finds out what the parts of source code are, so that they can be coloured as
//! in an editor. It never changes the text: whatever it returns only says where a
//! part ends.

use std::path::Path;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use recorder_core::diff::LineKind;
use recorder_core::display;
use syntect::parsing::{ParseState, Scope, ScopeStack, ScopeStackOp, SyntaxReference, SyntaxSet};

use super::detail::Line;

/// Longer lines were mostly written by a program. The time can grow with the square
/// of the length, and nothing can stop it within a line, not even the end of the
/// review.
const LINE_LENGTH_MAX: usize = 400;
/// How long one step takes. Between two of them, something else can be done.
const STEP: Duration = Duration::from_millis(30);
/// The rest of a very long file stays without colours.
const TIME_MAX: Duration = Duration::from_secs(8);
/// The same for a command, for which the screen has to wait. Only the first one
/// takes a noticeable part of it, because the rules of the language are prepared.
const TIME_MAX_COMMAND: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    Text,
    Comment,
    Keyword,
    Type,
    Function,
    String,
    Escape,
    Constant,
    Property,
    Parameter,
    Punctuation,
    Operator,
    Heading,
    Strong,
    Link,
}

/// Where the parts of a line end, in bytes, and what they are. What comes after
/// the last one is unknown.
pub type Pieces = Vec<(usize, Token)>;

static LANGUAGES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);

/// What the names mean that the languages give to their parts. The first that
/// fits counts, so an exception comes before its rule.
static RULES: LazyLock<Vec<(Scope, Token)>> = LazyLock::new(|| {
    let rules = [
        ("punctuation.definition.string", Token::String),
        ("punctuation.definition.comment", Token::Comment),
        ("punctuation.definition.heading", Token::Heading),
        ("punctuation.definition.bold", Token::Strong),
        ("punctuation.definition.raw", Token::String),
        ("punctuation.definition.variable", Token::Property),
        ("punctuation.definition.parameter", Token::Parameter),
        ("punctuation.definition.annotation", Token::Escape),
        ("punctuation.definition.entity", Token::Property),
        ("punctuation", Token::Punctuation),
        ("comment", Token::Comment),
        ("string", Token::String),
        ("constant.character.escape", Token::Escape),
        ("constant.other.placeholder", Token::Escape),
        ("constant", Token::Constant),
        ("keyword.operator.word", Token::Keyword),
        ("keyword.operator", Token::Operator),
        ("keyword", Token::Keyword),
        ("storage.modifier.lifetime", Token::Constant),
        ("storage", Token::Keyword),
        ("entity.name.function", Token::Function),
        ("entity.name.section", Token::Heading),
        ("entity.name.tag", Token::Property),
        ("entity.name", Token::Type),
        ("entity.other.attribute-name", Token::Parameter),
        ("entity.other.inherited-class", Token::Type),
        ("support.type.property-name", Token::Property),
        ("support.type", Token::Type),
        ("support.class", Token::Type),
        ("support.constant", Token::Constant),
        ("support.function", Token::Function),
        ("support.macro", Token::Function),
        ("variable.function", Token::Function),
        ("variable.annotation", Token::Escape),
        ("variable.language", Token::Constant),
        ("variable.parameter", Token::Parameter),
        ("variable.other.member", Token::Property),
        ("markup.heading", Token::Heading),
        ("markup.bold", Token::Strong),
        ("markup.raw", Token::String),
        ("markup.underline.link", Token::Link),
    ];
    let known = |(name, token)| Some((Scope::new(name).ok()?, token));
    rules.into_iter().filter_map(known).collect()
});

/// Keys look like any other string otherwise.
static KEY: LazyLock<Option<Scope>> = LazyLock::new(|| Scope::new("meta.mapping.key").ok());

fn token(stack: &ScopeStack) -> Token {
    let fits = |scope: &Scope| {
        let rule = RULES.iter().find(|(rule, _)| rule.is_prefix_of(*scope));
        rule.map(|(_, token)| *token)
    };
    let token = stack.scopes.iter().rev().find_map(fits);
    let is_key = |scope: &Scope| KEY.is_some_and(|key| key.is_prefix_of(*scope));
    match token {
        Some(Token::String) if stack.scopes.iter().any(is_key) => Token::Property,
        token => token.unwrap_or(Token::Text),
    }
}

/// The language of a file, from its name or its first line.
pub fn language(path: &Path, content: &[u8]) -> Option<&'static SyntaxReference> {
    let name = path.file_name()?.to_str();
    let ending = path.extension().and_then(|ending| ending.to_str());
    let named = [name, ending].into_iter().flatten();
    let mut named = named.filter_map(|name| LANGUAGES.find_syntax_by_extension(name));
    let found = named.next().or_else(|| {
        let first = content.split(|byte| *byte == b'\n').next()?;
        let first = std::str::from_utf8(first.get(..first.len().min(200))?).ok()?;
        LANGUAGES.find_syntax_by_first_line(first)
    });
    found.filter(|language| language.name != "Plain Text")
}

/// What users call a language.
pub fn name(language: &'static SyntaxReference) -> &'static str {
    match language.name.as_str() {
        "Bourne Again Shell (bash)" => "Shell",
        "Gomod" => "Go module",
        name => name,
    }
}

/// One version of a file, read from the top.
struct Side {
    bytes: Vec<u8>,
    /// Where the next line begins, and how many are before it.
    next: usize,
    lines: usize,
    state: ParseState,
    stack: ScopeStack,
    /// Whether names that the language says nothing about can be guessed.
    guess: bool,
}

impl Side {
    fn new(bytes: Vec<u8>, language: &SyntaxReference) -> Self {
        let scope = language.scope.build_string();
        Self {
            bytes,
            next: 0,
            lines: 0,
            state: ParseState::new(language),
            stack: ScopeStack::new(),
            guess: scope.starts_with("source.") && !scope.starts_with("source.shell"),
        }
    }

    /// Reads one more line. Without pieces, nothing is known about it.
    fn line(&mut self) -> Pieces {
        let rest = &self.bytes[self.next..];
        let length = rest.iter().position(|byte| *byte == b'\n');
        let bytes = &rest[..length.map_or(rest.len(), |length| length + 1)];
        self.next += bytes.len();
        self.lines += 1;
        if bytes.len() > LINE_LENGTH_MAX {
            return Pieces::new();
        }
        let text = String::from_utf8_lossy(bytes);
        let exact = text.len() == bytes.len();
        let mut text = text.into_owned();
        if !text.ends_with('\n') {
            // The languages expect one everywhere.
            text.push('\n');
        }
        let Ok(changes) = self.state.parse_line(&text, &LANGUAGES) else {
            return Pieces::new();
        };
        let mut pieces = Pieces::new();
        let last = (text.len(), ScopeStackOp::Noop);
        let mut start = 0;
        for (end, change) in changes.iter().chain([&last]) {
            if *end > start {
                let token = token(&self.stack);
                match text.get(start..*end) {
                    Some(part) if token == Token::Text && self.guess => {
                        guess(part, start, &text, &mut pieces);
                    }
                    _ => add(&mut pieces, *end, token),
                }
                start = *end;
            }
            if self.stack.apply(change).is_err() {
                return Pieces::new();
            }
        }
        if !exact {
            return Pieces::new();
        }
        // On the screen, a tab has several characters, for example.
        let same = |byte: &u8| (b' '..=b'~').contains(byte) || *byte == b'\n';
        if !bytes.iter().all(same) {
            for (end, _) in &mut pieces {
                let before = &bytes[..(*end).min(bytes.len())];
                *end = display::line(before, usize::MAX).0.len();
            }
        }
        pieces
    }
}

fn add(pieces: &mut Pieces, end: usize, token: Token) {
    match pieces.last_mut() {
        Some(last) if last.1 == token => last.0 = end,
        _ => pieces.push((end, token)),
    }
}

/// Most languages do not say what an ordinary name stands for. As in most code, a
/// name before a parenthesis is a function, and one with a capital is a type.
fn guess(part: &str, start: usize, line: &str, pieces: &mut Pieces) {
    let in_name = |c: char| c.is_alphanumeric() || c == '_';
    let mut rest = part;
    while let Some(first) = rest.chars().next() {
        let is_name = in_name(first);
        let length = rest.find(|c| in_name(c) != is_name).unwrap_or(rest.len());
        let (name, after) = rest.split_at(length);
        let end = start + part.len() - after.len();
        let capitals = name.len() > 1 && !name.contains(|c: char| c.is_lowercase());
        let token = if !is_name || first.is_numeric() {
            Token::Text
        } else if first.is_uppercase() && capitals {
            Token::Constant
        } else if first.is_uppercase() {
            Token::Type
        } else if line[end..].starts_with('(') {
            Token::Function
        } else {
            Token::Text
        };
        add(pieces, end, token);
        rest = after;
    }
}

/// Colours the lines of a diff, a few at a time.
pub struct Painter {
    /// The row that the diff belongs to.
    pub row: usize,
    /// Before and after.
    sides: [Side; 2],
    /// Lines of the detail, each with its side and its number there.
    lines: Vec<(usize, usize, usize)>,
    next: usize,
    spent: Duration,
}

impl Painter {
    pub fn new(
        row: usize,
        sides: [Vec<u8>; 2],
        language: &SyntaxReference,
        lines: &[Line],
    ) -> Self {
        let lines = lines.iter().enumerate();
        let lines = lines.filter_map(|(index, line)| match line {
            Line::Code(code) => {
                let side = usize::from(code.line.kind != LineKind::Removed);
                Some((index, side, code.line.number))
            }
            _ => None,
        });
        Self {
            row,
            sides: sides.map(|bytes| Side::new(bytes, language)),
            lines: lines.collect(),
            next: 0,
            spent: Duration::ZERO,
        }
    }

    pub fn is_done(&self) -> bool {
        self.next == self.lines.len() || self.spent > TIME_MAX
    }

    /// Goes on for a moment, and returns what is known about more lines.
    pub fn step(&mut self) -> Vec<(usize, Pieces)> {
        let start = Instant::now();
        let mut painted = Vec::new();
        while let Some((index, side, number)) = self.lines.get(self.next).copied() {
            let side = &mut self.sides[side];
            let pieces = side.line();
            if side.lines >= number {
                painted.push((index, pieces));
                self.next += 1;
            }
            if start.elapsed() > STEP {
                break;
            }
        }
        self.spent += start.elapsed();
        painted
    }
}

/// The same for every line of a shell command. Has no lines for the end of one that
/// takes too long.
pub fn command(text: &[u8]) -> Vec<Pieces> {
    let Some(language) = LANGUAGES.find_syntax_by_extension("sh") else {
        return Vec::new();
    };
    let start = Instant::now();
    let mut side = Side::new(text.to_owned(), language);
    let mut lines = Vec::new();
    while side.next < text.len() && start.elapsed() < TIME_MAX_COMMAND {
        lines.push(side.line());
    }
    lines
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    /// The parts of a file that are not plain text, as shown on the screen.
    fn parts(name: &str, content: &str) -> Vec<(String, Token)> {
        let language = language(Path::new(name), content.as_bytes()).unwrap();
        let mut side = Side::new(content.into(), language);
        let mut parts = Vec::new();
        for line in content.lines() {
            let shown = display::line(line.as_bytes(), usize::MAX).0;
            let mut start = 0;
            for (end, token) in side.line() {
                let end = end.min(shown.len());
                let part = shown[start..end].trim();
                if token != Token::Text && !part.is_empty() {
                    parts.push((part.to_owned(), token));
                }
                start = end;
            }
        }
        parts
    }

    #[track_caller]
    fn has(name: &str, content: &str, expected: &[(&str, Token)]) {
        let parts = parts(name, content);
        for (text, token) in expected {
            let found = parts.iter().any(|(t, k)| t == text && k == token);
            assert!(found, "no {text:?} as {token:?} in {parts:?}");
        }
    }

    #[test]
    fn code_is_understood() {
        has(
            "src/cart.rs",
            "/* a\n fn b */ pub fn total(&self) -> Money { sum(1, \"x\\n\") } // end\n",
            &[
                ("fn b */", Token::Comment),
                ("fn", Token::Keyword),
                ("total", Token::Function),
                ("Money", Token::Type),
                ("sum", Token::Function),
                ("1", Token::Constant),
                ("\\n", Token::Escape),
                ("// end", Token::Comment),
            ],
        );
        has("a.json", "{\"a\": \"b\"}", &[("\"a\"", Token::Property)]);
        has("a.json", "{\"a\": \"b\"}", &[("\"b\"", Token::String)]);
        has("Cargo.toml", "a = true", &[("true", Token::Constant)]);
        has("a.tsx", "const a = 1;", &[("const", Token::Keyword)]);
        has("run", "#!/bin/bash\nls -la\n", &[("ls", Token::Function)]);
        assert!(language(Path::new("notes"), b"hello\n").is_none());
        assert!(language(Path::new("notes.txt"), b"hello\n").is_none());
    }

    #[test]
    fn tabs_and_codes_do_not_move_the_colours() {
        has(
            "a.rs",
            "\tlet\u{202e} a = \"日本\"; // b",
            &[
                ("let", Token::Keyword),
                ("\"日本\"", Token::String),
                ("// b", Token::Comment),
            ],
        );
    }

    #[test]
    fn odd_lines_are_left_alone() {
        let language = language(Path::new("a.rs"), b"").unwrap();
        let long = format!("let a = \"{}\";\n", "x".repeat(LINE_LENGTH_MAX));
        let content = [long.as_bytes(), b"let \xff = 1;\n", b"let b", b""].concat();
        let mut side = Side::new(content, language);
        assert_eq!(side.line(), []);
        assert_eq!(side.line(), []);
        assert_eq!(side.line()[0], (3, Token::Keyword));
        // After the end as well.
        side.line();
    }
}
