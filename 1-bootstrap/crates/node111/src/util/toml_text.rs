//! TOML text, read only once its size, its marks and its nesting are within bounds: what a neighbour, a
//! file or a download holds, and what this node wrote itself (a damaged file must not end a start).
//!
//! **Depth.** The `toml` crate bounds its inline tables and the dots of one key at 80 each, not their
//! product, and it recurses once a level. Inline tables under keys of 78 dots overflow the 2 MiB stack
//! of a thread with 800 bytes in a debug build and with 1,611 in a release one (measured, 2026-12-25).
//! An overflow is an abort: nothing catches it.
//!
//! **Cost.** The crate's memory goes by the marks of a text, about 1 KB each, not by its bytes: 1 MiB
//! of dotted keys took 363 MB (measured, 2026-12-25).
//!
//! So every read of TOML outside a test is [`read`]; a test below holds the crate, the one of ours that
//! links a TOML parser, to it.

use serde::de::DeserializeOwned;
use std::fmt;
use std::ops::Range;

/// The nesting of a format that needs no other: ours take 2 brackets and 3 dots at most, and a newer
/// release's may take more.
pub const NESTING: usize = 8;
/// The marks of a small format: those the release ships hold 46 at most.
pub const MARKS: usize = 1_024;
/// The deepest [`read`] goes, whatever it is asked: the parser recurses about the square of it, which
/// takes 1 MiB of stack at most (measured, a debug build).
pub const MOST_NESTING: usize = 10;

/// The most a format holds, each checked before the parser sees the text.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub bytes: usize,
    /// Brackets, braces, commas, dots and equals signs outside strings and comments.
    pub marks: usize,
    /// Brackets and braces open at once, and the dots of any one key.
    pub nesting: usize,
    /// Is `a.b = 1` read? The header of a table may be dotted either way.
    pub dotted_keys: bool,
}

impl Limits {
    /// A format nested at most [`NESTING`] deep, with no dotted key.
    pub const fn of(bytes: usize, marks: usize) -> Limits {
        Limits {
            bytes,
            marks,
            nesting: NESTING,
            dotted_keys: false,
        }
    }
}

/// Why a text was not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TomlError {
    TooLarge { bytes: usize, most: usize },
    TooManyMarks,
    TooDeep,
    DottedKey,
    Parse(toml::de::Error),
}

impl TomlError {
    /// The reason without the lines of the text that the `toml` crate's [`fmt::Display`] shows.
    pub fn message(&self) -> String {
        match self {
            TomlError::Parse(e) => e.message().to_string(),
            other => other.to_string(),
        }
    }
}

impl fmt::Display for TomlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TomlError::TooLarge { bytes, most } => write!(f, "{bytes} bytes (at most {most})"),
            TomlError::TooManyMarks => f.write_str("more keys and values than it may hold"),
            TomlError::TooDeep => f.write_str("nested too deeply"),
            TomlError::DottedKey => f.write_str("a dotted key, which this file never holds"),
            TomlError::Parse(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for TomlError {}

/// `text` as a `T`, once it is within `limits`.
pub fn read<T: DeserializeOwned>(text: &str, limits: Limits) -> Result<T, TomlError> {
    if text.len() > limits.bytes {
        return Err(TomlError::TooLarge {
            bytes: text.len(),
            most: limits.bytes,
        });
    }
    let held = count(text.as_bytes());
    if held.marks > limits.marks {
        return Err(TomlError::TooManyMarks);
    }
    if held.nesting > limits.nesting.min(MOST_NESTING) {
        return Err(TomlError::TooDeep);
    }
    if held.dotted_keys && !limits.dotted_keys {
        return Err(TomlError::DottedKey);
    }
    toml::from_str(text).map_err(TomlError::Parse)
}

/// What [`Limits`] bounds, counted over the bytes of `toml` without recursion. What is not TOML is
/// counted as far as the parser would read it, at least.
fn count(toml: &[u8]) -> Limits {
    let mut held = Limits {
        bytes: toml.len(),
        marks: 0,
        nesting: 0,
        dotted_keys: false,
    };
    let (mut open, mut dots) = (0usize, 0usize);
    for (c, at) in tokens(toml) {
        held.marks += usize::from(b"{[=,.".contains(&c)) * at.len();
        held.dotted_keys |= c == b'=' && dots > 0;
        match c {
            b'{' | b'[' => (open, dots) = (open + at.len(), 0),
            b'}' | b']' => (open, dots) = (open.saturating_sub(1), 0),
            b'=' | b',' | b'\n' => dots = 0,
            b'.' => dots += 1,
            _ => {}
        }
        held.nesting = held.nesting.max(open).max(dots);
    }
    held
}

/// What a count over `toml` tells apart: a string, a comment, `[[`, or any other single byte, each
/// with its first byte and its place.
pub fn tokens(toml: &[u8]) -> impl Iterator<Item = (u8, Range<usize>)> + '_ {
    let mut at = 0;
    std::iter::from_fn(move || {
        let rest = &toml[at..];
        let c = *rest.first()?;
        let len = match c {
            b'#' => (rest.iter().position(|b| *b == b'\n')).unwrap_or(rest.len()),
            b'"' | b'\'' => string_len(rest, c),
            b'[' if rest.starts_with(b"[[") => 2,
            _ => 1,
        };
        at += len;
        Some((c, at - len..at))
    })
}

/// The length of the TOML string `s` starts with; all of `s` when nothing closes it.
fn string_len(s: &[u8], quote: u8) -> usize {
    let long = s.starts_with(&[quote; 3]);
    let mut i = if long { 3 } else { 1 };
    while i < s.len() {
        if s[i] == b'\\' && quote == b'"' {
            i += 2;
        } else if s[i] != quote {
            i += 1;
        } else if !long {
            return i + 1;
        } else {
            // three close it, and up to two more just before them are its own
            let run = s[i..].iter().take_while(|b| **b == quote).count();
            i += run;
            if run >= 3 {
                return i;
            }
        }
    }
    s.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::bridge::core::parse_manifest;
    use crate::daemon::panels::shim::ShimRegistry;
    use crate::daemon::transport::interfaces;
    use crate::daemon::{components, panels};
    use crate::manifest::ChannelManifest;
    use std::path::Path;
    use toml::Table;

    /// `f` on the stack a spawned thread has.
    fn on_a_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let thread = std::thread::Builder::new().stack_size(2 << 20);
        thread.spawn(f).unwrap().join().unwrap()
    }

    /// `levels` inline tables, each under a key of `dots` dots, around `inner`.
    fn nested(levels: usize, dots: usize, inner: &str) -> String {
        let open = format!("{}a = {{", "a . ".repeat(dots));
        format!("{}{inner}{}\n", open.repeat(levels), "}".repeat(levels))
    }

    /// `marks` marks, `nesting` deep, dotted keys among them.
    fn at_most(marks: usize, nesting: usize) -> Limits {
        Limits {
            bytes: 1 << 20,
            marks,
            nesting,
            dotted_keys: true,
        }
    }

    #[test]
    fn no_reader_of_foreign_or_kept_toml_overflows_a_stack() {
        // each is TOML the parser itself takes, within its own bound of 80 on either
        let deep = "nested too deeply";
        // `interfaces.toml`, whose own reason is the second, is read as widely as is safe
        for (text, why, kept) in [
            (nested(5, 78, ""), deep, deep),
            (nested(6, 0, "a = [[[]]]"), deep, "no schema"),
            (nested(8, 0, "a = [[[]]]"), deep, deep),
            (nested(40, 78, ""), "", ""),
            (
                format!("a = [{}]\n", "[],".repeat(5_000)),
                "may hold",
                "may hold",
            ),
            ("a.b = 1\n".to_string(), "never holds", "no schema"),
        ] {
            let read = move || {
                let bytes = text.as_bytes();
                let shims = ShimRegistry::default();
                let kept = interfaces::parse(&text).unwrap_err().to_string();
                let others = [
                    ChannelManifest::parse(&text).unwrap_err().to_string(),
                    (components::manifest::parse("a.toml", bytes, |_| None).unwrap_err())
                        .to_string(),
                    (panels::manifest::parse("a.toml", bytes, &shims).unwrap_err()).to_string(),
                    parse_manifest("a.toml", bytes).unwrap_err(),
                ];
                (others, kept)
            };
            let (others, e) = on_a_thread(read);
            assert!(e.ends_with(kept), "{e}");
            for e in others {
                assert!(e.ends_with(why), "{e}");
            }
        }
    }

    #[test]
    fn the_deepest_text_read_fits_a_stack() {
        let key = format!("{}a", "a.".repeat(MOST_NESTING));
        let inner = nested(MOST_NESTING, MOST_NESTING, &format!("{key} = 1"));
        let deepest = format!("[{key}]\n{inner}");
        let any = at_most(usize::MAX, usize::MAX);
        let whole = on_a_thread(move || {
            let kept = interfaces::parse(&format!("schema = 2\n{deepest}"));
            assert_eq!(kept, Err(interfaces::LoadError::Newer(2)));
            read::<Table>(&deepest, any)
        });
        assert_eq!(whole.unwrap().len(), 1);
        // whatever a caller asks for, no deeper
        let most = MOST_NESTING + 1;
        for text in [
            nested(most, 0, ""),
            nested(1, most, ""),
            format!("a = {}{}\n", "[".repeat(most), "]".repeat(most)),
            format!("[{key}.a]\n"),
            format!("{key}.'a' = 1\n"),
            "a.".repeat(30_000),
            "a = {".repeat(10_000),
        ] {
            let e = on_a_thread(move || read::<Table>(&text, any));
            assert_eq!(e, Err(TomlError::TooDeep));
        }
        // wide is not deep
        let wide = "a = [1.5, {b.c = [2.5]}, [3.5]]\n[[d.e]]\n[[d.e]]\n".to_string();
        assert!(read::<Table>(&wide, at_most(99, 3)).is_ok());
        let e = read::<Table>(&wide, at_most(99, 2));
        assert_eq!(e, Err(TomlError::TooDeep));
    }

    #[test]
    fn the_size_comes_first_and_a_message_quotes_no_text() {
        let text = "{".repeat(100);
        let too_large = TomlError::TooLarge {
            bytes: 100,
            most: 99,
        };
        for (limits, e) in [
            (Limits::of(99, 99), too_large),
            (Limits::of(100, 99), TomlError::TooManyMarks),
            (Limits::of(100, 100), TomlError::TooDeep),
        ] {
            assert_eq!(read::<Table>(&text, limits), Err(e));
        }
        let e = read::<Table>("word word\n", Limits::of(100, MARKS)).unwrap_err();
        assert!(matches!(e, TomlError::Parse(_)));
        assert!(!e.message().contains("word") && e.to_string().contains("word word"));
    }

    /// A key is dotted, a header and a number are not.
    #[test]
    fn a_dotted_key_is_told_from_a_header_and_a_number() {
        for (text, dotted) in [
            ("a.b = 1\n", true),
            ("[x]\n'a' . \"b.c\" = 1\n", true),
            ("a = {b = 1.5, c.d = 1}\n", true),
            ("a = [[1.5], {b.c = 1}]\n", true),
            ("[a.b]\nc = 1.5\nd = 1\n", false),
            ("[[a.b]]\nc = [1.5, 2.5\n]\nd = {e = 1.5, f = 2}\n", false),
            ("'a.b' = 'c.d = 1' # e.f = 1\ng = 1\n", false),
        ] {
            assert!(read::<Table>(text, at_most(99, NESTING)).is_ok(), "{text}");
            let e = read::<Table>(text, Limits::of(99, 99)).err();
            assert_eq!(e, dotted.then_some(TomlError::DottedKey), "{text}");
        }
    }

    /// The count sees where each string and comment ends as the parser does: what one hides from it
    /// would be read uncounted.
    #[test]
    fn strings_and_comments_hide_nothing_from_the_count() {
        for string in [
            r#""""#,
            r#"" \" ""#,
            r#""\\""#,
            r#""""""""#,
            r#""""a"""""#,
            r#""""a""""""#,
            r#""""a\"""""#,
            r#""""a""b""""#,
            "\"\"\"\n'\n\"\"\"",
            "''",
            r"'\'",
            "''''''",
            "'''a''''",
            "'''a'''''",
            "'''a''b\n\"'''",
            "1 # \" ' '''",
        ] {
            let value = format!("b = {string}\n");
            assert!(toml::from_str::<Table>(&value).is_ok(), "{string}");
            assert_eq!(count(value.as_bytes()).marks, 1, "{string}");
            let deep = value + &nested(NESTING + 1, 0, "");
            assert_eq!(count(deep.as_bytes()).nesting, NESTING + 1, "{string}");
        }
        let marks = "[[ {=,. ".repeat(120);
        for text in [
            format!("\"{marks}\""),
            format!("'''{marks}'''"),
            format!("1 #{marks}"),
        ] {
            let held = count(format!("a = {text}\n").as_bytes());
            assert_eq!((held.marks, held.nesting), (1, 0), "{text}");
        }
    }

    /// Every `.rs` file of `src/` but this one, up to its first test module, as [`plain`] leaves it.
    fn sources(dir: &Path, out: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs")
                && !path.ends_with("src/util/toml_text.rs")
            {
                let text = std::fs::read_to_string(&path).unwrap();
                let code = tests_from(&text).map_or(&text[..], |at| &text[..at]);
                out.push((path.display().to_string(), plain(code)));
            }
        }
    }

    fn in_word(c: char) -> bool {
        c == '_' || c.is_alphanumeric()
    }

    /// `code` without its comment lines, and no white space but one space between two words.
    fn plain(code: &str) -> String {
        let mut out = String::new();
        let lines = code.lines().filter(|l| !l.trim_start().starts_with("//"));
        for part in lines.flat_map(str::split_whitespace) {
            if out.ends_with(in_word) && part.starts_with(in_word) {
                out.push(' ');
            }
            out += part;
        }
        out
    }

    /// Where the first test module of a file starts: nothing but others may follow it (clippy).
    fn tests_from(text: &str) -> Option<usize> {
        let line = |at: usize| text[at..].lines().next().unwrap_or("");
        text.match_indices("\n#[cfg(test)]\n")
            .find(|(at, m)| {
                let next = line(at + m.len());
                next.contains("mod ") && next.ends_with('{')
            })
            .map(|(at, _)| at)
    }

    /// What in `code` ([`plain`]) can parse TOML. The crate is named only for its two types, its
    /// writer and its error, each under its own name; and a file that names a type says at each
    /// `parse` what it parses into. What another file's field or function has inferred is not seen.
    fn parse_in(code: &str) -> Option<&str> {
        let after = |word: &'static str| {
            code.match_indices(word)
                .filter(|(at, _)| !code[..*at].ends_with(in_word))
                .map(move |(at, _)| &code[at + word.len()..])
        };
        let mut types = false;
        for rest in after("toml::") {
            let end = |c| !in_word(c) && c != ':';
            let (items, next) = match rest.strip_prefix('{').and_then(|r| r.split_once('}')) {
                Some((group, _)) => (group.split(',').filter(|i| !i.is_empty()).collect(), ""),
                None => {
                    let (item, next) = rest.split_at(rest.find(end).unwrap_or(rest.len()));
                    // a variant or a method of either type is not a parse, but for one
                    let of = ["Table::", "Value::"]
                        .iter()
                        .find(|t| item.starts_with(**t));
                    let item = match of.filter(|_| !item.contains("from_str")) {
                        Some(of) => of.trim_end_matches(':'),
                        None => item.trim_end_matches("::"),
                    };
                    (vec![item], next)
                }
            };
            types |= items.iter().any(|i| ["Table", "Value"].contains(i));
            let known = |i: &&str| ["Table", "Value", "to_string", "de::Error"].contains(i);
            if !items.iter().all(known) || next.starts_with(" as ") {
                return Some(rest);
            }
        }
        if let Some(renamed) = after("toml as ").next() {
            return Some(renamed);
        }
        if !types {
            return None;
        }
        if let Some(rest) = after("FromStr").find(|r| !r.starts_with(" for ")) {
            return Some(rest);
        }
        code.match_indices("parse").find_map(|(at, m)| {
            let rest = &code[at + m.len()..];
            let path = code[..at].ends_with("str::");
            if !(path || code[..at].ends_with('.')) || rest.starts_with(in_word) {
                return None;
            }
            let inferred = match rest.strip_prefix("::<") {
                Some(into) => into
                    .split('>')
                    .next()
                    .unwrap()
                    .split(|c| !in_word(c))
                    .any(|w| ["_", "Table", "Value", "Map"].contains(&w)),
                None => path || rest.starts_with("()"),
            };
            inferred.then_some(&code[at..])
        })
    }

    #[test]
    fn nothing_else_in_the_crate_parses_toml() {
        let mut files = Vec::new();
        sources(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        assert!(files.len() > 90, "{}", files.len());
        for (path, code) in &files {
            if let Some(at) = parse_in(code) {
                let at: String = at.chars().take(60).collect();
                panic!("{path}: read TOML with `toml_text::read`, and name what `.parse::<T>()` parses: {at}");
            }
        }
    }

    #[test]
    fn the_scan_knows_each_spelling_of_a_parse() {
        for code in [
            "let t: X = toml::from_str(s)?;",
            "let t = ::toml :: de\n    ::from_str::<X>(s)?;",
            "let d = toml::Deserializer::new(s);",
            "use toml::{from_str, Table};",
            "use toml::{self as t};",
            "use toml::Table as T;",
            "use toml::*;",
            "use toml::value::Table;",
            "use toml as t;",
            "use {std::fmt, toml as t};",
            "let v = toml::Value::from_str(s)?;",
            "let v = <toml::Table as std::str::FromStr>::from_str(s)?;",
            "let v = s.parse::<toml::Value>()?;",
            "use toml::Value;\nlet v = s.parse::<Value>()?;",
            "use toml::Value;\nuse std::str::FromStr;\nlet v = Value::from_str(s)?;",
            "use toml::{Table, Value};\nlet t: Table = block\n    .parse()?;",
            "let v: toml::Value = s.parse()?;",
            "let v: toml::Value = s.parse::<_>()?;",
            "let v: Option<toml::Table> = s.and_then(|s| str::parse(s).ok());",
            "let v: Vec<toml::Table> = all.map(str::parse).collect()?;",
        ] {
            assert!(parse_in(&plain(code)).is_some(), "{code}");
        }
        for code in [
            "// toml::from_str is never called here",
            "let n: u64 = s.parse()?;",
            "let v = serde_json::from_str::<Value>(s)?;",
            "let t: X = toml_text::read(s, limits)?;",
            "use toml::{Table, Value,};\nlet n = s.parse::<u64>()?;\nlet c = Catalogue::parse(s)?;",
            "let v = toml::Value::Integer(s.parse::<i64>()?);\nlet t = toml::Table::new();",
            "let s = toml::to_string(&v)? + &toml::to_string::<X>(x)?;\nParse(toml::de::Error)",
            "impl std::str::FromStr for Kept {}\nstruct Kept(toml::Table);",
        ] {
            assert_eq!(parse_in(&plain(code)), None, "{code}");
        }
    }
}
