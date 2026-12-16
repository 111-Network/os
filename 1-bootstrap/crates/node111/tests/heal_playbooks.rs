//! Layer 9 playbooks (`9-evolution/README.md` §3.4, §6): the one vocabulary (row D3); rows D4 and
//! D5 add the grammar, the loader and the T0 evaluator over `tests/fixtures/playbooks/`.
//!
//! Row D3 (§3.4 "One subject id space, one source per failure"; §6.3 "One vocabulary, one source";
//! G25 (5)'s drift half), the tests named `vocabulary_*`
//! (`cargo test -p node111 --test heal_playbooks vocabulary`):
//! - the literal scan: every reason literal a row constructor of `src/daemon/services/mod.rs`
//!   publishes in state `error`, in its own body or in a helper it calls (`child_rule`), is a row
//!   of `daemon::heal::vocab::ROWS` sourced by that service row, unless it is a child code; every
//!   row a service row sources is still published; a code in `error` that is not a literal, or
//!   that no row constructor reaches, fails the scan instead of escaping it;
//! - a state's way in: a row's state and code reach `Computed::new` as a `ServiceState::` variant
//!   and its literal, or whole from one fn of that file; a state the scan cannot follow back to a
//!   literal (another module's rule, a facts type's method, a code remapped or set after the call,
//!   an alias of `ServiceState`, a `Computed` built in another file) fails it the same way;
//! - the rows no service row sources are §3.4's (`child_exit` for each supervised service and for
//!   `any` component; `111d`, `updater`, `storage`, `heal`), each subject at its layer; the child
//!   codes, the `unset` codes and the `gateway` and `codeagent` rows are no row;
//! - the committed `0-knowledge/_meta/playbook-vocabulary.toml`, which `build.py` reads, equals the
//!   table's rendering byte for byte (`UPDATE_PLAYBOOK_VOCABULARY=1` rewrites it; CI runs this
//!   test, so CI fails on drift);
//! - a literal missing from the table fails, and so does a state the scan cannot read: the scan
//!   run over mutated copies of the source.
//!
//! Row D4 (§6.1, §6.2 grammar v1, §6.3 the loader; §7.2 the action type; §19 hard rule 8; §24
//! D19, D21, D29; G21 (1), (8) and (11), G19 (5)'s unit half), the tests named `grammar_*`,
//! `loader_*` and `kb_*`:
//! - every case of `tests/fixtures/playbooks/cases.toml` (the one fixture directory, which
//!   `build.py --selftest` reads too): each accept parses, renders its filename, loads under it and
//!   opens; each reject is refused for its one rule, by the grammar and by the loader's start scan,
//!   and opens nothing (refused whole, never run in part); every rule but the loader's own two has
//!   a reject case;
//! - the limits at and past their bounds (depth 3 and 4, 16 and 17 leaves, a 2,048 and a 2,049 B
//!   block), `"@subject"` the one substitution, the loader's refusals of G21 (8) and (11), §6.2's
//!   example block (read from the spec) parsing and loading, `[match] {3, model, child_exit}`
//!   rendering `repair-model-child-exit.md`, no parsed playbook held after the last incident
//!   closes, and the held `[match]` table's size (§21 memory, printed);
//! - every file under `0-knowledge/playbooks/` loads (vacuous until row K3).
//!
//! Row D5 (§5.1 T0; §6.2 the predicates' reads, "Evaluating a predicate makes no request", "a
//! predicate reading something this node lacks evaluates false", the run-time rule on log text;
//! §7.3 rule 5; §24 C7, D21, D29; G21 (9) and (11)'s unit halves), the tests named `eval_*`
//! (`cargo test -p node111 --test heal_playbooks eval`):
//! - every case of `tests/fixtures/playbooks/facts.toml` (facts in, the checks that hold and the
//!   causes out): each check's value, the satisfied causes, those satisfied by log text alone,
//!   T0's diagnosis or T1's enum, each cause's `checks_satisfied` and what it files, the same
//!   through the loader's held playbook, with every `file_exists` and `log_contains` leaf read
//!   exactly once;
//! - every predicate evaluated through a `Facts` that panics on any read beyond the leaf's own,
//!   the one `metadata()` call and the tail read included; `restarts_at_least` reads
//!   `restarts_in_window`; the evaluator's source names no file, socket, process, task, clock or
//!   static (no request, no spawned child, no ring of past transitions);
//! - G21 (9): two causes satisfied make T1's enum those two, none make it the playbook's causes
//!   plus `unknown`, and a cause satisfied by `log_contains` leaves alone files `advise`;
//! - an evaluation allocates its result and nothing else (a counting allocator).

use mesh111::store::DiskSpace;
use node111::calver::Calver;
use node111::daemon::heal::action::{Action, Ref, SubjectField, Supervised, SUBJECT};
use node111::daemon::heal::playbook::eval::{
    self, AgentProbe, CauseValue, CheckValue, Evaluation, Facts, Files, Verdict, TAIL_BYTES,
    TAIL_LINES,
};
use node111::daemon::heal::playbook::grammar::{
    self, FileRoot, Playbook, Predicate, Refusal, Rule, Severity, MAX_BLOCK_BYTES, MAX_DEPTH,
    MAX_LEAVES,
};
use node111::daemon::heal::playbook::{Held, Library, LoadState, Opened};
use node111::daemon::heal::vocab::{self, VocabRow, ANY, CHILD_EXIT, ROWS};
use node111::daemon::health::HealthStatus;
use node111::daemon::services::{catalogue, Kind, ServiceId};
use node111::daemon::supervise::{ChildState, ExitFacts};
use serde::Deserialize;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------- the vocabulary (row D3)

/// The codes a row publishes in `error` that open nothing (§3.4): the child's state watch and exit
/// facts are the source (`spawn_pending` is `starting` today; listed as the spec lists it).
const CHILD_CODES: &[&str] = &[
    "child_backoff",
    "child_degraded",
    "child_stopped",
    "spawn_pending",
    "transport_degraded",
];

/// Set to `1`, the file test rewrites the committed vocabulary file instead of comparing it.
const UPDATE_ENV: &str = "UPDATE_PLAYBOOK_VOCABULARY";

/// How the row constructors write the state: `Computed::new(id, ServiceState::Error, "code", …)`
/// and `child_rule`'s `(ServiceState::Error, "code", reason)`.
const ERROR_STATE: &str = "ServiceState::Error";

/// The one way a row gets its state and its code: `Computed::new(id, state, code, reason)`.
const COMPUTED_NEW: &str = "Computed::new(";

/// The start of the module's tests, which the scan leaves out (their asserts name codes too).
const TESTS_START: &str = "\n#[cfg(test)]\nmod tests";

fn manifest_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn services_src() -> String {
    let p = manifest_dir().join("src/daemon/services/mod.rs");
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

/// Every `.rs` file under the crate's `src/` but `src/daemon/services/mod.rs`, by its path from
/// the crate root, sorted.
fn crate_sources() -> Vec<(String, String)> {
    let root = manifest_dir();
    let mut out = Vec::new();
    let mut dirs = vec![root.join("src")];
    while let Some(dir) = dirs.pop() {
        let entries =
            std::fs::read_dir(&dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display()));
        for entry in entries {
            let path = entry
                .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
                .path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|x| x == "rs")
                && !path.ends_with("src/daemon/services/mod.rs")
            {
                let text = std::fs::read_to_string(&path)
                    .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
                let rel = path.strip_prefix(root).unwrap_or(&path);
                out.push((rel.display().to_string(), text));
            }
        }
    }
    out.sort();
    out
}

/// `0-knowledge/_meta/playbook-vocabulary.toml`, from the repository root (`node111` is
/// `1-bootstrap/crates/node111`).
fn vocabulary_path() -> PathBuf {
    let root = manifest_dir()
        .ancestors()
        .nth(3)
        .expect("the crate sits three levels under the repository root");
    root.join("0-knowledge/_meta/playbook-vocabulary.toml")
}

/// §6.2: lower case, digits and `_`.
fn is_code(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The start of the identifier that ends at `end` in `text`.
fn ident_start(text: &str, end: usize) -> usize {
    text[..end]
        .char_indices()
        .rev()
        .find(|&(_, c)| !is_ident(c))
        .map_or(0, |(k, c)| k + c.len_utf8())
}

/// Where `word` stands alone in `text`: no identifier character on either side.
fn word_indices<'t>(text: &'t str, word: &'t str) -> impl Iterator<Item = usize> + 't {
    text.match_indices(word).map(|(i, _)| i).filter(move |&i| {
        !text[..i].ends_with(is_ident) && !text[i + word.len()..].starts_with(is_ident)
    })
}

/// `text` with every comment and the inside of every string and char literal blanked to spaces,
/// byte for byte (quotes and line breaks stay): offsets agree with `text`, and a search of it sees
/// code only, never a doc line, a sentence or a trailing comment.
fn mask(text: &str) -> String {
    fn blank(out: &mut [u8], from: usize, to: usize) {
        for b in &mut out[from..to] {
            if *b != b'\n' {
                *b = b' ';
            }
        }
    }
    let b = text.as_bytes();
    let mut out = b.to_vec();
    let mut i = 0;
    while i < b.len() {
        i = if b[i..].starts_with(b"//") {
            let end = text[i..].find('\n').map_or(b.len(), |e| i + e);
            blank(&mut out, i, end);
            end
        } else if b[i..].starts_with(b"/*") {
            let end = text[i + 2..].find("*/").map_or(b.len(), |e| i + e + 4);
            blank(&mut out, i, end);
            end
        } else if b[i] == b'"' {
            // a raw string (`r"…"`, `r#"…"#`) ends at `"` and its `#`s; any other string at the
            // first unescaped `"`
            let hashes = b[..i].iter().rev().take_while(|&&c| c == b'#').count();
            let (end, next) = if i > hashes && b[i - hashes - 1] == b'r' {
                let close = format!("\"{}", "#".repeat(hashes));
                let end = text[i + 1..].find(&close).map_or(b.len(), |e| i + 1 + e);
                (end, end + close.len())
            } else {
                let mut j = i + 1;
                while j < b.len() && b[j] != b'"' {
                    j += if b[j] == b'\\' { 2 } else { 1 };
                }
                (j.min(b.len()), j + 1)
            };
            blank(&mut out, i + 1, end);
            next
        } else if b[i] == b'\'' {
            // a char literal (`'x'`, `'"'`, `'\n'`) is blanked; a lifetime (`'static`) stays
            let end = if b.get(i + 1) == Some(&b'\\') {
                text.get(i + 3..)
                    .and_then(|t| t.find('\''))
                    .map(|e| i + 3 + e)
            } else {
                text[i + 1..]
                    .chars()
                    .next()
                    .map(|c| i + 1 + c.len_utf8())
                    .filter(|&e| b.get(e) == Some(&b'\''))
            };
            match end {
                Some(e) => {
                    blank(&mut out, i + 1, e);
                    e + 1
                }
                None => i + 1,
            }
        } else {
            i + 1
        };
    }
    String::from_utf8(out).expect("whole characters only are blanked")
}

/// One top-level `fn` of the scanned code: its name, where it starts, and its text through its
/// closing line.
struct Item<'a> {
    name: &'a str,
    at: usize,
    text: &'a str,
}

/// The name of the top-level `fn` a line declares (`fn x(`, `pub fn x(`, `pub(crate) const fn x(`).
fn fn_name(line: &str) -> Option<&str> {
    let mut rest = line;
    for vis in ["pub(crate) ", "pub(super) ", "pub "] {
        if let Some(r) = rest.strip_prefix(vis) {
            rest = r;
            break;
        }
    }
    for qualifier in ["const ", "async ", "unsafe "] {
        if let Some(r) = rest.strip_prefix(qualifier) {
            rest = r;
        }
    }
    let rest = rest.strip_prefix("fn ")?;
    let end = rest.find(|c: char| !is_ident(c))?;
    Some(&rest[..end]).filter(|n| !n.is_empty())
}

/// The top-level `fn` items of `src`, as rustfmt lays them out: the item starts at column 0 and
/// ends at the first line that is a lone `}` (or on its own line when it is one line long).
fn top_level_fns(src: &str) -> Result<Vec<Item<'_>>, String> {
    let mut items = Vec::new();
    let mut open: Option<(&str, usize)> = None;
    let mut at = 0;
    for line in src.split_inclusive('\n') {
        let start = at;
        at += line.len();
        let text = line.trim_end();
        match open {
            None => {
                if let Some(name) = fn_name(text) {
                    if text.ends_with('}') {
                        items.push(Item {
                            name,
                            at: start,
                            text: &src[start..at],
                        });
                    } else {
                        open = Some((name, start));
                    }
                }
            }
            Some((name, from)) => {
                if text == "}" {
                    items.push(Item {
                        name,
                        at: from,
                        text: &src[from..at],
                    });
                    open = None;
                }
            }
        }
    }
    match open {
        Some((name, _)) => Err(format!("fn {name} has no closing `}}` line")),
        None => Ok(items),
    }
}

/// The reason literals the masked `text` of an item publishes in state `error` (`raw`: the same
/// bytes unmasked). Each `ServiceState::Error` must be followed by `,` and a string literal:
/// anything else (a code in a variable, a struct literal, a pattern) is reported, never skipped,
/// so no code escapes the scan.
fn error_literals(raw: &str, text: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for (i, _) in text.match_indices(ERROR_STATE) {
        let after = &text[i + ERROR_STATE.len()..];
        if after.starts_with(is_ident) {
            continue; // a longer identifier
        }
        let literal = after
            .trim_start()
            .strip_prefix(',')
            .map(str::trim_start)
            .and_then(|r| r.strip_prefix('"'))
            .and_then(|r| {
                let at = text.len() - r.len();
                r.find('"').map(|end| &raw[at..at + end])
            });
        match literal {
            Some(code) if is_code(code) => out.push(code.to_string()),
            _ => {
                let at = text.len() - after.len();
                let shown: String = raw[at..].trim_start().chars().take(48).collect();
                return Err(format!(
                    "`{ERROR_STATE}` not followed by a reason literal: `{shown}`"
                ));
            }
        }
    }
    Ok(out)
}

/// Whether `text` calls the top-level fn `name`: `name(` not preceded by an identifier
/// character, `.` (a method) or `:` (a path).
fn calls(text: &str, name: &str) -> bool {
    let pattern = format!("{name}(");
    text.match_indices(&pattern).any(|(i, _)| {
        text[..i]
            .chars()
            .next_back()
            .is_none_or(|c| !(is_ident(c) || c == '.' || c == ':'))
    })
}

/// The arguments of the call or tuple whose `(` is at `open` in masked `text`: their spans, split
/// at its top-level commas (a trailing comma dropped), and the index of its `)`.
fn args_at(text: &str, open: usize) -> Option<(Vec<Range<usize>>, usize)> {
    let mut depth = 0usize;
    let mut from = open + 1;
    let mut out = Vec::new();
    for (j, c) in text.bytes().enumerate().skip(open + 1) {
        match c {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' if depth > 0 => depth -= 1,
            b')' => {
                if !text[from..j].trim().is_empty() {
                    out.push(from..j);
                }
                return Some((out, j));
            }
            b',' if depth == 0 => {
                out.push(from..j);
                from = j + 1;
            }
            _ => {}
        }
    }
    None
}

/// Whether `rest`, what follows a place, starts with a lone `=`: an assignment, not `==` or `=>`.
fn is_assignment(rest: &str) -> bool {
    let r = rest.trim_start();
    r.starts_with('=') && !r.starts_with("==") && !r.starts_with("=>")
}

/// How many `let` patterns of masked `text` bind `name`, and whether `text` assigns it (`name =`
/// outside a pattern): a name one `let` binds and nothing assigns holds that `let`'s value.
fn bindings(text: &str, name: &str) -> (usize, bool) {
    let mut patterns = Vec::new();
    for i in word_indices(text, "let") {
        let from = i + "let".len();
        // the pattern ends at its `=` (not `==`, `=>`, `<=`, `>=`, `!=`) or, with no value, its `;`
        let end = text[from..]
            .char_indices()
            .find(|&(k, c)| {
                c == ';'
                    || (c == '='
                        && is_assignment(&text[from + k..])
                        && !text[..from + k].ends_with(['=', '!', '<', '>']))
            })
            .map_or(text.len(), |(k, _)| from + k);
        patterns.push(from..end);
    }
    let lets = patterns
        .iter()
        .filter(|p| word_indices(&text[(*p).clone()], name).next().is_some())
        .count();
    let assigned = word_indices(text, name).any(|i| {
        !patterns.iter().any(|p| p.contains(&i))
            && !text[..i].ends_with('.')
            && is_assignment(&text[i + name.len()..])
    });
    (lets, assigned)
}

/// The `let (first, b, ..) = callee(..)` of masked `text` whose first name is `first`: its names
/// (`mut` dropped) and its callee as written (`child_rule`, `rules::child_rule`,
/// `g.state_and_code`; empty when the value is no call).
fn destructuring<'t>(text: &'t str, first: &str) -> Option<(Vec<&'t str>, &'t str)> {
    word_indices(text, "let").find_map(|i| {
        if !text[i..].starts_with("let (") {
            return None;
        }
        let (spans, close) = args_at(text, i + "let ".len())?;
        let names: Vec<&str> = spans
            .into_iter()
            .map(|r| {
                let n = text[r].trim();
                n.strip_prefix("mut ").unwrap_or(n).trim()
            })
            .collect();
        if names.first() != Some(&first) {
            return None;
        }
        let value = text[close + 1..]
            .trim_start()
            .strip_prefix('=')?
            .trim_start();
        let len = value
            .find(|c: char| !(is_ident(c) || c == ':' || c == '.'))
            .unwrap_or(value.len());
        let callee = if value[len..].starts_with('(') {
            &value[..len]
        } else {
            ""
        };
        Some((names, callee))
    })
}

/// R1, a state's way in: in each `Computed::new(id, state, code, reason)` of `it`, `state` is a
/// `ServiceState::` variant (an `Error` then followed by its literal, [`error_literals`]), or
/// `state` and `code` are the first two names of one `let (state, code, ..) = helper(..)` of the
/// fn, `helper` a fn of this file and each name bound by that `let` alone and never assigned. A
/// state from anywhere else (another module's rule, a facts type's method, a code remapped after
/// the call) publishes codes the scan cannot read: a problem, never a skip. Each `helper` goes on
/// to [`helper_calls`].
fn state_args<'a>(
    it: &Item<'a>,
    raw: &str,
    fns: &BTreeSet<&str>,
    helpers: &mut BTreeSet<&'a str>,
    problems: &mut Vec<String>,
) {
    let text = it.text;
    let shown = |r: &Range<usize>| {
        raw[r.clone()]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    for i in word_indices(text, "Computed").filter(|&i| text[i..].starts_with(COMPUTED_NEW)) {
        let Some((args, _)) =
            args_at(text, i + COMPUTED_NEW.len() - 1).filter(|(a, _)| a.len() == 4)
        else {
            problems.push(format!(
                "fn {}: a `Computed::new` the scan cannot split into its four arguments",
                it.name
            ));
            continue;
        };
        let (state, code) = (text[args[1].clone()].trim(), text[args[2].clone()].trim());
        if state
            .strip_prefix("ServiceState::")
            .is_some_and(|v| !v.is_empty() && v.chars().all(is_ident))
        {
            continue;
        }
        let why = if state.is_empty() || !state.chars().all(is_ident) {
            "it is no `ServiceState::` variant and no name".to_string()
        } else {
            match destructuring(text, state) {
                None => format!("no `let ({state}, ..)` binds it"),
                Some((names, _)) if names.get(1) != Some(&code) => {
                    format!("its code is not the second name of the `let` that binds `{state}`")
                }
                Some((_, "")) => format!("the `let` that binds `{state}` calls no fn"),
                Some((_, callee)) if !fns.contains(callee) => {
                    format!("`{callee}` is not a fn of this file")
                }
                Some((_, callee)) => {
                    match [state, code]
                        .into_iter()
                        .find(|n| bindings(text, n) != (1, false))
                    {
                        Some(n) => format!("`{n}` is bound again or assigned"),
                        None => {
                            helpers.insert(callee);
                            continue;
                        }
                    }
                }
            }
        };
        problems.push(format!(
            "fn {}: `Computed::new` takes the state `{}` and the code `{}`: {why}; the scan \
             follows a state only from a `ServiceState::` variant or, whole, from one fn of this \
             file, so it cannot read the codes this publishes",
            it.name,
            shown(&args[1]),
            shown(&args[2])
        ));
    }
}

/// The calls in masked `text` of a fn by its plain name (`f(`) or by a module path (`m::f(`), as
/// written; a method (`.f(`), a type's own fn (`T::f(`), a macro (`f!(`), a constructor
/// (`Some(`), a `fn(` type and the item's own `fn` line are none.
fn calls_in(text: &str) -> Vec<&str> {
    let lower = |s: &str| s.starts_with(|c: char| c.is_ascii_lowercase() || c == '_');
    let mut out = Vec::new();
    for (j, _) in text.match_indices('(') {
        let start = ident_start(text, j);
        let name = &text[start..j];
        if !lower(name) || ["fn", "if", "match", "while", "return"].contains(&name) {
            continue;
        }
        let mut from = start;
        while text[..from].ends_with("::") {
            from = ident_start(text, from - 2);
        }
        let path = &text[from..j];
        let lead = &text[..from];
        if lead.ends_with('.')
            || lead.ends_with("fn ")
            || path.rsplit("::").nth(1).is_some_and(|owner| !lower(owner))
        {
            continue;
        }
        out.push(path);
    }
    out
}

/// R2, a helper's tuples: a fn whose result is a row's state ([`state_args`]) calls, by plain
/// name or module path, only fns of this file, and those the same, so no rule of another module
/// hands it a state. A method or a type's own fn is not followed (`child_rule` calls `is_none`):
/// a state helper that reached a `ServiceState` through one is the form this scan cannot see.
fn helper_calls<'a>(items: &[Item<'a>], helpers: BTreeSet<&'a str>, problems: &mut Vec<String>) {
    let mut todo: Vec<&str> = helpers.into_iter().collect();
    let mut seen = BTreeSet::new();
    while let Some(name) = todo.pop() {
        let Some(it) = items.iter().find(|it| it.name == name) else {
            continue;
        };
        if !seen.insert(name) {
            continue;
        }
        for callee in calls_in(it.text) {
            if items.iter().any(|x| x.name == callee) {
                todo.push(callee);
            } else {
                problems.push(format!(
                    "fn {name}, whose result is a row's state, calls `{callee}`, not a fn of this \
                     file: the scan cannot read the states it hands on"
                ));
            }
        }
    }
}

/// The places masked `text` builds a `Computed` by struct literal: `Computed {` (a path before it
/// allowed) where a value goes, and `Self {` inside an `impl … Computed`; a declaration
/// (`struct`, `enum`, `impl`, `for`, `-> Computed {`) or a `let` pattern is none.
fn computed_literals(text: &str) -> usize {
    let builds = |at: usize| {
        let mut k = at;
        while text[..k].ends_with("::") {
            k = ident_start(text, k - 2);
        }
        let before = text[..k].trim_end();
        let word = &before[ident_start(before, before.len())..];
        !before.ends_with("->") && !["struct", "enum", "impl", "for", "let"].contains(&word)
    };
    let mut n = word_indices(text, "Computed")
        .filter(|&i| text[i + "Computed".len()..].trim_start().starts_with('{') && builds(i))
        .count();
    for i in word_indices(text, "impl") {
        let header = text[i..].split('{').next().unwrap_or_default().trim_end();
        if &header[ident_start(header, header.len())..] != "Computed" {
            continue;
        }
        let body = &text[i..text[i..].find("\n}").map_or(text.len(), |e| i + e)];
        n += word_indices(body, "Self")
            .filter(|&j| {
                body[j + "Self".len()..].trim_start().starts_with('{')
                    && !body[..j].trim_end().ends_with("->")
            })
            .count();
    }
    n
}

/// R3, the side doors of the scanned code: a row's state and code are set by `Computed::new`
/// alone, so no `reason_code` field is assigned (`c.reason_code = "…"`), nor a `state` field a
/// `ServiceState` may reach (`c.state = s`; a value of another type, such as `PanelState::Live`
/// or `Some(…)` for the file's other two `state` fields, is none), no `Computed` is built but by
/// `Computed::new`'s one struct literal, and no `use` or `type` aliases `ServiceState` (`use
/// ServiceState::*;` lets `Error` stand for the variant unread).
fn side_doors(code: &str, problems: &mut Vec<String>) {
    // a value that cannot be a `ServiceState`: another type's path or constructor, or a string
    let other_type = |value: &str| {
        let v = value.trim_start().trim_start_matches('=').trim_start();
        (v.starts_with(|c: char| c.is_ascii_uppercase()) && !v.starts_with("ServiceState"))
            || v.starts_with('"')
    };
    for field in ["state", "reason_code"] {
        let set = word_indices(code, field)
            .filter(|&i| {
                let rest = &code[i + field.len()..];
                code[..i].ends_with('.')
                    && is_assignment(rest)
                    && !(field == "state" && other_type(rest))
            })
            .count();
        if set > 0 {
            problems.push(format!(
                "{set} assignment(s) to a `.{field}` field: a row's state and code are set by \
                 `Computed::new` alone, where the scan reads them"
            ));
        }
    }
    let literals = computed_literals(code);
    if literals != 1 {
        problems.push(format!(
            "{literals} `Computed` struct literals: the scan reads rows built by \
             `Computed::new`, whose literal is the one it allows"
        ));
    }
    for i in word_indices(code, "use").chain(word_indices(code, "type")) {
        let stmt = code[i..].split(';').next().unwrap_or_default();
        let alias = match stmt.split_once('=') {
            Some((_, of)) if stmt.starts_with("type") => of.trim() == "ServiceState",
            _ => stmt.starts_with("use") && word_indices(stmt, "ServiceState").next().is_some(),
        };
        if alias {
            problems.push(format!(
                "`{}`: an alias of `ServiceState` hides a state from the scan",
                stmt.split_whitespace().collect::<Vec<_>>().join(" ")
            ));
        }
    }
}

/// R4: no file of `src/` but `services/mod.rs` builds a `Computed` (a `Computed::new` call or a
/// struct literal), so no row constructor hands back a row built where the scan does not read.
/// `files`: paths from the crate root with their text; each module's trailing tests are left out.
fn computed_built_elsewhere(files: &[(String, String)]) -> Vec<String> {
    files
        .iter()
        .filter_map(|(path, src)| {
            let code = mask(
                src.find(TESTS_START)
                    .map_or(src.as_str(), |cut| &src[..cut]),
            );
            let n = word_indices(&code, "Computed")
                .filter(|&i| code[i..].starts_with(COMPUTED_NEW))
                .count()
                + computed_literals(&code);
            (n > 0).then(|| {
                format!(
                    "{path} builds a `Computed` in {n} place(s): only the row constructors of \
                     src/daemon/services/mod.rs may, where the scan reads the codes they publish"
                )
            })
        })
        .collect()
}

/// The scan: each `(service row, reason literal)` a row constructor of `services/mod.rs` publishes
/// in state `error`. The row constructor of a service is `fn <service id>(f: &Facts)`, called by
/// `compute`; a literal in a helper counts for every row constructor that reaches it. It reads the
/// code with its comments and literal text blanked ([`mask`]) and fails, never skips, where it
/// cannot follow a row's state back to a literal: R1 [`state_args`], R2 [`helper_calls`], R3
/// [`side_doors`] (R4, the rest of `src/`, is [`computed_built_elsewhere`]).
fn scan(src: &str) -> Result<BTreeSet<(&'static str, String)>, Vec<String>> {
    let Some(cut) = src.find(TESTS_START) else {
        return Err(vec![
            "the scan expects the module's tests last, under `#[cfg(test)] mod tests`".into(),
        ]);
    };
    let raw = &src[..cut];
    let masked = mask(raw);
    let code = masked.as_str();
    let items = top_level_fns(code).map_err(|e| vec![e])?;
    let fns: BTreeSet<&str> = items.iter().map(|it| it.name).collect();
    let mut problems = Vec::new();
    for needle in [ERROR_STATE, COMPUTED_NEW] {
        let inside: usize = items.iter().map(|it| it.text.matches(needle).count()).sum();
        if inside != code.matches(needle).count() {
            problems.push(format!(
                "a `{needle}` outside a top-level fn: the scan cannot tell which row publishes it"
            ));
        }
    }
    side_doors(code, &mut problems);
    let mut literals: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    let mut helpers = BTreeSet::new();
    for it in &items {
        let unmasked = &raw[it.at..it.at + it.text.len()];
        match error_literals(unmasked, it.text) {
            Ok(found) if found.is_empty() => {}
            Ok(found) => {
                literals.insert(it.name, found);
            }
            Err(e) => problems.push(format!("fn {}: {e}", it.name)),
        }
        state_args(it, unmasked, &fns, &mut helpers, &mut problems);
    }
    helper_calls(&items, helpers, &mut problems);
    let compute = items.iter().find(|it| it.name == "compute");
    let mut reached: BTreeSet<&str> = BTreeSet::new();
    let mut published = BTreeSet::new();
    for id in ServiceId::ALL {
        let name = id.as_str();
        let called = compute.is_some_and(|c| c.text.contains(&format!("{name}(f)")));
        if !called || !items.iter().any(|it| it.name == name) {
            problems.push(format!(
                "no row constructor `fn {name}(f: &Facts)` called by `compute`: the scan cannot \
                 read the `{name}` row's codes"
            ));
            continue;
        }
        let mut seen = BTreeSet::from([name]);
        let mut stack = vec![name];
        while let Some(f) = stack.pop() {
            let Some(body) = items.iter().find(|it| it.name == f) else {
                continue;
            };
            for it in &items {
                if !seen.contains(it.name) && calls(body.text, it.name) {
                    seen.insert(it.name);
                    stack.push(it.name);
                }
            }
        }
        for f in seen {
            reached.insert(f);
            for code in literals.get(f).into_iter().flatten() {
                published.insert((name, code.clone()));
            }
        }
    }
    for (f, found) in &literals {
        if !reached.contains(f) {
            problems.push(format!(
                "fn {f} publishes {found:?} in state `error` but no row constructor calls it"
            ));
        }
    }
    if problems.is_empty() {
        Ok(published)
    } else {
        Err(problems)
    }
}

/// The table against a scan: a published literal the table lacks for its row, a row no
/// constructor publishes any more, a child code in the table.
fn vocabulary_problems(published: &BTreeSet<(&'static str, String)>) -> Vec<String> {
    let mut problems = Vec::new();
    for (id, code) in published {
        if CHILD_CODES.contains(&code.as_str()) {
            continue;
        }
        let service = ServiceId::parse(id).expect("the scan names service ids");
        if vocab::of_service_row(service, code).is_none() {
            problems.push(format!(
                "the `{id}` row publishes `{code}` in state `error` and the vocabulary has no row \
                 for it: add its row to ROWS in src/daemon/heal/vocab.rs and run with \
                 {UPDATE_ENV}=1 (a child code goes to CHILD_CODES in this test instead)"
            ));
        }
    }
    for r in ROWS {
        if let Some(id) = r.service_row {
            if !published.contains(&(id.as_str(), r.reason.to_string())) {
                problems.push(format!(
                    "stale row ({}, {}, {}): the `{}` row no longer publishes `{}` in state `error`",
                    r.layer,
                    r.subject,
                    r.reason,
                    id.as_str(),
                    r.reason
                ));
            }
        }
        if CHILD_CODES.contains(&r.reason) {
            problems.push(format!("a child code is a row: {r:?}"));
        }
    }
    problems
}

/// The file `build.py` reads: one `[[row]]` per entry of the table, sorted by `(layer, subject,
/// reason)`; `service_row` only where a service row is the source.
fn render(rows: &[VocabRow]) -> String {
    let mut sorted: Vec<&VocabRow> = rows.iter().collect();
    sorted.sort_by_key(|r| (r.layer, r.subject, r.reason));
    let mut out = String::from(
        "# node111's compiled (layer, subject, reason) vocabulary (9-evolution/README.md §3.4, §6.3):\n\
         # one [[row]] per fingerprint a playbook's [match] may name, sorted by layer, subject and\n\
         # reason in byte order. Subject \"any\" is every component. service_row names the service row\n\
         # whose state `error` publishes the reason; it is absent for an exit fact (child_exit), a\n\
         # start fact (111d, updater), Layer 8's storage state (storage) and Layer 9's own (heal).\n\
         # Generated from 1-bootstrap/crates/node111/src/daemon/heal/vocab.rs by\n\
         # `cargo test -p node111 --test heal_playbooks vocabulary`; do not edit it by hand:\n\
         # UPDATE_PLAYBOOK_VOCABULARY=1 rewrites it, and the test, in CI too, fails while it differs.\n\
         # The playbook lint (0-knowledge/_meta/build.py) reads it.\n\
         schema = 1\n",
    );
    for r in sorted {
        assert!(
            is_code(r.subject) && is_code(r.reason),
            "a token TOML would need to escape: {r:?}"
        );
        out.push_str(&format!(
            "\n[[row]]\nlayer = {}\nsubject = \"{}\"\nreason = \"{}\"\n",
            r.layer, r.subject, r.reason
        ));
        if let Some(id) = r.service_row {
            out.push_str(&format!("service_row = \"{}\"\n", id.as_str()));
        }
    }
    out
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VocabularyFile {
    schema: u32,
    row: Vec<FileRow>,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
struct FileRow {
    layer: u8,
    subject: String,
    reason: String,
    service_row: Option<String>,
}

/// §3.4's table: the layer of each subject.
fn spec_layer(subject: &str) -> u8 {
    match subject {
        "kb" => 0,
        "111d" | "updater" => 1,
        "identity" => 2,
        "agent" | "model" => 3,
        "fabric" | "meshtastic" => 5,
        "transport" | "radio" | ANY => 6,
        "storage" => 8,
        "heal" => 9,
        other => panic!("`{other}` is no subject of §3.4"),
    }
}

#[test]
fn vocabulary_holds_every_error_literal_the_rows_publish() {
    let published = scan(&services_src())
        .unwrap_or_else(|p| panic!("the literal scan failed:\n{}", p.join("\n")));
    // the scan reads every constructor, `child_rule` through the two rows that call it
    for (id, code) in [
        ("kb", "verify_failed"),
        ("agent", "health_503"),
        ("model", "health_unreachable"),
        ("model", "child_degraded"),
        ("transport", "transport_degraded"),
        ("radio", "stack_down"),
        ("fabric", "no_identity"),
        ("fabric", "store_full"),
        ("meshtastic", "port_busy"),
    ] {
        assert!(
            published.contains(&(id, code.to_string())),
            "the scan missed ({id}, {code}): {published:?}"
        );
    }
    // only `error`: an `unset` or `live` code is never read
    for (id, code) in [
        ("kb", "kb_absent"),
        ("agent", "binary_absent"),
        ("fabric", "hub_reachable"),
    ] {
        assert!(
            !published.contains(&(id, code.to_string())),
            "({id}, {code})"
        );
    }
    assert!(
        !published
            .iter()
            .any(|(id, _)| *id == "gateway" || *id == "codeagent"),
        "the gateway and codeagent rows publish no `error` code: {published:?}"
    );
    let problems = vocabulary_problems(&published);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn vocabulary_rows_no_service_row_sources_are_the_spec_s() {
    for r in ROWS {
        assert_eq!(r.layer, spec_layer(r.subject), "{r:?}");
    }
    let mut want: BTreeSet<(u8, String, String)> = BTreeSet::new();
    let mut fixed = |subject: &str, reason: &str| {
        want.insert((spec_layer(subject), subject.to_string(), reason.to_string()));
    };
    // an unrequested exit of each supervised child (the catalogue's `child` rows) and of any
    // component (§3.2, §3.4 rule 2)
    for id in ServiceId::ALL {
        if catalogue(id).kind == Kind::Child {
            fixed(id.as_str(), CHILD_EXIT);
        }
    }
    fixed(ANY, CHILD_EXIT);
    // §3.3's start facts and rule 7, §12.6's APK check
    for reason in [
        "unclean_exit",
        "watchdog_kill",
        "unclean_boot",
        "killed_by_os",
        "witness_absent",
        "apk_outdated",
    ] {
        fixed("111d", reason);
    }
    fixed("updater", "update_reverted");
    fixed("updater", "release_reverted_at_start");
    // Layer 8's one source; Layer 9's own
    fixed("storage", "disk_low");
    fixed("heal", "revert_failed");
    fixed("heal", "store_unavailable");
    let got: BTreeSet<(u8, String, String)> = ROWS
        .iter()
        .filter(|r| r.service_row.is_none())
        .map(|r| (r.layer, r.subject.to_string(), r.reason.to_string()))
        .collect();
    assert_eq!(got, want);
    assert_eq!(
        want.iter()
            .filter(|(_, _, reason)| reason == CHILD_EXIT)
            .count(),
        5,
        "agent, model, transport, meshtastic and any"
    );

    // not rows (§3.4): the child codes, the `unset` codes, Layer 7's `gateway`, the `codeagent` row
    for r in ROWS {
        assert!(!CHILD_CODES.contains(&r.reason), "{r:?}");
        assert!(
            !["kb_absent", "carrier_pending"].contains(&r.reason),
            "{r:?}"
        );
        assert!(!["gateway", "codeagent"].contains(&r.subject), "{r:?}");
    }
    // the fabric row's identity codes are layer 2's, never a Layer 5 fingerprint (§3.4 row 2)
    for reason in ["no_identity", "restore_pending"] {
        assert_eq!(vocab::lookup("fabric", reason), None);
        let r = vocab::of_service_row(ServiceId::Fabric, reason).unwrap();
        assert_eq!((r.layer, r.subject), (2, "identity"));
    }
    // a full fabric store opens only (5, fabric, store_full) (R3)
    let full: Vec<&VocabRow> = ROWS.iter().filter(|r| r.reason == "store_full").collect();
    assert_eq!(full.len(), 1);
    assert_eq!((full[0].layer, full[0].subject), (5, "fabric"));
}

#[test]
fn vocabulary_file_equals_the_table() {
    for pair in ROWS.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        assert!(
            (a.layer, a.subject, a.reason) < (b.layer, b.subject, b.reason),
            "the table is not sorted or holds a row twice: {a:?} then {b:?}"
        );
    }
    let text = render(ROWS);
    // what build.py reads with tomllib is the table, row for row
    let parsed: VocabularyFile = toml::from_str(&text).expect("the rendering is TOML");
    assert_eq!(parsed.schema, 1);
    let want: Vec<FileRow> = ROWS
        .iter()
        .map(|r| FileRow {
            layer: r.layer,
            subject: r.subject.to_string(),
            reason: r.reason.to_string(),
            service_row: r.service_row.map(|id| id.as_str().to_string()),
        })
        .collect();
    assert_eq!(parsed.row, want);

    let path = vocabulary_path();
    if std::env::var(UPDATE_ENV).as_deref() == Ok("1") {
        std::fs::write(&path, &text).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
        eprintln!("note: {UPDATE_ENV}=1: wrote {}", path.display());
        return;
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "read {}: {e} ({UPDATE_ENV}=1 writes it from the table)",
            path.display()
        )
    });
    assert!(
        committed == text,
        "{} differs from the compiled table in src/daemon/heal/vocab.rs ({UPDATE_ENV}=1 \
         rewrites it)\n--- committed\n{committed}\n--- the table\n{text}",
        path.display()
    );
}

#[test]
fn vocabulary_scan_fails_on_a_literal_missing_from_the_table() {
    let src = services_src();
    let cut = src.find(TESTS_START).expect("the module's tests");

    // (1) a row publishes in `error` a code the table lacks: the `kb` row's `kb_absent`, `unset` today
    let at = src[..cut]
        .find("\"kb_absent\"")
        .expect("the kb row's kb_absent");
    let unset = "ServiceState::Unset";
    let state = src[..at].rfind(unset).expect("its state");
    let mutated = format!(
        "{}{ERROR_STATE}{}",
        &src[..state],
        &src[state + unset.len()..]
    );
    let problems = vocabulary_problems(&scan(&mutated).expect("the mutated source scans"));
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].contains("the `kb` row publishes `kb_absent`"),
        "{problems:?}"
    );

    // (2) a new literal in a helper reaches every row that calls it: `child_rule`'s, for both the
    // agent and the model; the code it replaced is stale for both
    let mutated = format!(
        "{}{}",
        src[..cut].replacen("\"health_503\"", "\"health_418\"", 1),
        &src[cut..]
    );
    assert!(mutated != src, "the test is stale: child_rule's health_503");
    let problems = vocabulary_problems(&scan(&mutated).expect("the mutated source scans"));
    assert_eq!(problems.len(), 4, "{problems:?}");
    for id in ["agent", "model"] {
        let missing = format!("the `{id}` row publishes `health_418`");
        assert!(
            problems.iter().any(|p| p.contains(&missing)),
            "{problems:?}"
        );
        let stale = format!("the `{id}` row no longer publishes `health_503`");
        assert!(problems.iter().any(|p| p.contains(&stale)), "{problems:?}");
    }

    // (3) a code in `error` that is not a literal fails the scan itself
    let mutated = format!(
        "{}{}",
        src[..cut].replacen("\"stack_down\"", "stack_code", 1),
        &src[cut..]
    );
    assert!(
        mutated != src,
        "the test is stale: the radio row's stack_down"
    );
    let problems = scan(&mutated).expect_err("a code that is not a literal");
    assert!(
        problems
            .iter()
            .any(|p| p.starts_with("fn radio:") && p.contains("stack_code")),
        "{problems:?}"
    );

    // (4) a literal no row constructor reaches fails the scan
    let mutated = format!(
        "{}\nfn orphan() -> (ServiceState, &'static str) {{\n    ({ERROR_STATE}, \"orphan_code\")\n}}\n{}",
        &src[..cut],
        &src[cut..]
    );
    let problems = scan(&mutated).expect_err("an unreached literal");
    assert!(
        problems
            .iter()
            .any(|p| p.contains("fn orphan") && p.contains("orphan_code")),
        "{problems:?}"
    );

    // (5) a row constructor the scan cannot find fails it
    let mutated = format!(
        "{}{}",
        src[..cut].replacen("fn kb(f: &Facts)", "fn knowledge(f: &Facts)", 1),
        &src[cut..]
    );
    assert!(
        mutated != src,
        "the test is stale: the kb row's constructor"
    );
    let problems = scan(&mutated).expect_err("a renamed row constructor");
    assert!(
        problems.iter().any(|p| p.contains("`fn kb(f: &Facts)`")),
        "{problems:?}"
    );
}

#[test]
fn vocabulary_scan_fails_on_a_state_it_cannot_read() {
    let src = services_src();
    let (code, tests) = src.split_at(src.find(TESTS_START).expect("the module's tests"));
    let at = |what: &str, from: usize| {
        from + code[from..]
            .find(what)
            .unwrap_or_else(|| panic!("the test is stale: no `{what}` in services/mod.rs"))
    };
    let splice =
        |at: usize, cut: usize, with: &str| format!("{}{with}{}", &code[..at], &code[at + cut..]);
    // each case: what it does, the mutated code, a phrase only the rule that refuses it writes;
    // the scan before R1-R3 read every one of them clean
    let mut cases: Vec<(&str, String, &str)> = Vec::new();

    // R1: a facts type's method decides the gateway row's state
    let unset = at(
        "ServiceState::Unset",
        at("GatewayState::CarrierPending => Computed::new(", 0),
    );
    cases.push((
        "a facts type's method",
        splice(unset, "ServiceState::Unset".len(), "state.service_state()"),
        "the state `state.service_state()`",
    ));
    // R1: the agent's rule moved to another module
    cases.push((
        "a rule of another module",
        splice(at("child_rule(id, \"agent\"", 0), 0, "rules::"),
        "`rules::child_rule` is not a fn of this file",
    ));
    // R1: the agent row publishes the rule's state with a code of its own
    let new = "Computed::new(id, s, code, reason)";
    cases.push((
        "a code beside the rule's state",
        splice(
            at(new, 0),
            new.len(),
            "Computed::new(id, s, \"agent_down\", reason)",
        ),
        "its code is not the second name of the `let` that binds `s`",
    ));
    // R1: the model row remaps the rule's code after the call
    let semi = at(";\n", at("child_rule(id, \"model server\"", 0)) + 2;
    cases.push((
        "a code remapped after the call",
        splice(
            semi,
            0,
            "        let code = if code == \"health_pending\" {\n            \
             \"model_loading\"\n        } else {\n            code\n        };\n",
        ),
        "`code` is bound again or assigned",
    ));
    // R2: the rule hands on a state another module built
    let stopped = "ChildDisplay::Stopped => (";
    cases.push((
        "a rule handing on another module's state",
        splice(
            at(stopped, at("\nfn child_rule(", 0)),
            stopped.len(),
            "ChildDisplay::Stopped => super::probe::stopped_rule(what),\n        _ if false => (",
        ),
        "fn child_rule, whose result is a row's state, calls `super::probe::stopped_rule`",
    ));
    // R3: the kb row sets its code after the call
    cases.push((
        "a code set after the call",
        splice(
            at("out.detail = ", at("\nfn kb(f: &Facts) -> Computed {", 0)),
            0,
            "out.reason_code = \"verify_late\";\n    ",
        ),
        "assignment(s) to a `.reason_code` field",
    ));
    // R3: the meshtastic row sets a state after the call
    cases.push((
        "a state set after the call",
        splice(
            at(
                "out.actions = ",
                at("\nfn meshtastic(f: &Facts) -> Computed {", 0),
            ),
            0,
            "out.state = held_state(m);\n    ",
        ),
        "assignment(s) to a `.state` field",
    ));
    // R3: an alias of `ServiceState` (then `State::Error` in a rule is no `ServiceState::Error`)
    cases.push((
        "an alias of ServiceState",
        splice(
            at("\nfn child_rule(", 0),
            0,
            "\nuse ServiceState as State;\n",
        ),
        "an alias of `ServiceState`",
    ));
    // R3: a second struct literal sets a code `Computed::new` never saw
    cases.push((
        "a second Computed literal",
        format!(
            "{code}\nfn stray(c: Computed) -> Computed {{\n    Computed {{\n        \
             reason_code: \"verify_late\",\n        ..c\n    }}\n}}\n"
        ),
        "2 `Computed` struct literals",
    ));

    let mut missed = Vec::new();
    for (what, mutated, phrase) in &cases {
        let outcome = match scan(&format!("{mutated}{tests}")) {
            Ok(_) => "scanned clean".to_string(),
            Err(p) if p.iter().any(|x| x.contains(phrase)) => continue,
            Err(p) => p.join("; "),
        };
        missed.push(format!("{what}: {outcome}"));
    }
    assert!(
        missed.is_empty(),
        "the scan let these through:\n{}",
        missed.join("\n")
    );
}

#[test]
fn vocabulary_no_file_but_the_services_module_builds_a_row() {
    let problems = computed_built_elsewhere(&crate_sources());
    assert!(problems.is_empty(), "{}", problems.join("\n"));

    let file = |path: &str, text: &str| (path.to_string(), text.to_string());
    let problems = computed_built_elsewhere(&[
        // a module builds a row itself, by the constructor or by a struct literal, path and all
        file(
            "src/daemon/relay/gateway.rs",
            "fn row() -> Computed {\n    Computed::new(ServiceId::Gateway, ServiceState::Error, \
             \"carrier_down\", \"\")\n}\n",
        ),
        file(
            "src/daemon/kb.rs",
            "fn row(c: Computed) -> crate::daemon::services::Computed {\n    \
             crate::daemon::services::Computed {\n        reason_code: \"verify_late\",\n        \
             ..c\n    }\n}\n",
        ),
        // a doc line, a declaration, a return type, a pattern and the module's tests build none
        file(
            "src/daemon/other.rs",
            "/// Computed once.\nstruct Computed {\n    n: u8,\n}\n\n\
             fn n(c: &Computed) -> u8 {\n    let Computed { n } = c;\n    *n\n}\n\n\
             #[cfg(test)]\nmod tests {\n    fn t() -> super::Computed {\n        \
             super::Computed { n: 1 }\n    }\n}\n",
        ),
    ]);
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert!(
        problems[0].starts_with("src/daemon/relay/gateway.rs builds a `Computed` in 1 place"),
        "{problems:?}"
    );
    assert!(
        problems[1].starts_with("src/daemon/kb.rs builds a `Computed` in 1 place"),
        "{problems:?}"
    );
}

#[test]
fn vocabulary_scan_lets_the_other_state_fields_be_set() {
    // the file's other `state` fields (a panel's `PanelState`, the agent probe's `Option<String>`)
    // take no `ServiceState`: setting them is no side door
    let src = services_src();
    let (code, tests) = src.split_at(src.find(TESTS_START).expect("the module's tests"));
    let kb = code
        .find("\nfn kb(f: &Facts) -> Computed {")
        .expect("the kb row");
    let at = kb + code[kb..].find("out.detail = ").expect("its detail");
    for other in [
        "panel.state = PanelState::Live;\n    ",
        "probe.state = None;\n    ",
    ] {
        let mutated = format!("{}{other}{}{tests}", &code[..at], &code[at..]);
        assert!(
            scan(&mutated).is_ok(),
            "`{}` is no row state: {:?}",
            other.trim(),
            scan(&mutated).err()
        );
    }
}

// ---------------------------------------------------------------- grammar v1, the loader (row D4)

/// The running release the refusals name in these tests.
const RELEASE: &str = "2026.11.16";

/// The repository root (`node111` is `1-bootstrap/crates/node111`).
fn repo_root() -> &'static Path {
    manifest_dir()
        .ancestors()
        .nth(3)
        .expect("the crate sits three levels under the repository root")
}

/// The one fixture directory (§6.3).
fn fixtures_dir() -> PathBuf {
    manifest_dir().join("tests/fixtures/playbooks")
}

#[derive(Deserialize)]
struct Cases {
    schema: u32,
    case: Vec<Case>,
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct Case {
    file: String,
    verdict: String,
    rule: Option<String>,
    renders: Option<String>,
}

fn cases() -> Vec<Case> {
    let path = fixtures_dir().join("cases.toml");
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let cases: Cases = toml::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert_eq!(cases.schema, 1);
    cases.case
}

fn fixture(name: &str) -> String {
    let path = fixtures_dir().join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// A playbook directory holding `files` (name, text).
fn library_of(files: &[(&str, &str)]) -> (tempfile::TempDir, Library) {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    for (name, text) in files {
        std::fs::write(tmp.path().join(name), text).expect("write a playbook");
    }
    let lib = Library::scan(tmp.path(), RELEASE);
    (tmp, lib)
}

/// The held playbook of `open`, or a panic naming what it found.
fn held(opened: Opened) -> Held {
    match opened {
        Opened::Loaded(h) => h,
        other => panic!("no playbook held: {other:?}"),
    }
}

/// A document holding `block` under `### Checks`.
fn doc(block: &str) -> String {
    format!("## Details\n\n### Checks\n\n```toml\n{block}```\n")
}

/// §6.2's example block, read from the spec itself.
fn spec_block() -> String {
    let path = repo_root().join("9-evolution/README.md");
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let at = text
        .find("One valid block (`repair-model-child-exit.md`")
        .expect("§6.2's example");
    let start = at + text[at..].find("```toml\n").expect("its fence") + "```toml\n".len();
    let end = start + text[start..].find("```\n").expect("its closing fence");
    text[start..end].to_string()
}

#[test]
fn grammar_every_fixture_gets_its_verdict() {
    let cases = cases();
    // one case per .md file of the folder, and a file for each case
    let mut files: Vec<String> = std::fs::read_dir(fixtures_dir())
        .expect("the fixture folder")
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".md"))
        .collect();
    files.sort();
    let mut listed: Vec<String> = cases.iter().map(|c| c.file.clone()).collect();
    listed.sort();
    assert_eq!(
        files, listed,
        "cases.toml and the folder's .md files differ"
    );

    let mut rules_seen = BTreeSet::new();
    let (mut accepted, mut refused) = (0, 0);
    let mut wrong: Vec<String> = Vec::new();
    for case in &cases {
        let text = fixture(&case.file);
        let parsed = grammar::parse_document(&text);
        match (case.verdict.as_str(), &parsed) {
            ("accept", Ok(p)) => {
                accepted += 1;
                let renders = case
                    .renders
                    .as_deref()
                    .expect("an accept names its rendering");
                assert_eq!(p.filename(), renders, "{}", case.file);
                assert!(case.rule.is_none(), "{}", case.file);
                // the loader keeps it under its rendered name and parses it again on open
                let (_tmp, lib) = library_of(&[(renders, &text)]);
                let entry = &lib.entries()[0];
                assert_eq!(entry.state, LoadState::Loaded, "{}", case.file);
                let key = entry.key.expect("a loaded entry keeps its key");
                let subject = if key.subject == ANY {
                    "deltachat"
                } else {
                    key.subject
                };
                let h = held(lib.open(key.layer, subject, key.reason));
                assert_eq!(*h.playbook(), *p, "{}", case.file);
                assert_eq!(lib.held(), 1);
                drop(h);
                assert_eq!(lib.held(), 0);
            }
            ("reject", Err(r)) => {
                let want = case.rule.as_deref().expect("a reject names its rule");
                if r.rule.id() != want {
                    wrong.push(format!("{}: {want}, refused for {r}", case.file));
                    continue;
                }
                refused += 1;
                assert!(case.renders.is_none(), "{}", case.file);
                rules_seen.insert(r.rule.id());
                // refused whole by the start scan too, and never opened: nothing of it runs
                let (_tmp, lib) = library_of(&[("repair-model-child-exit.md", &text)]);
                let entry = &lib.entries()[0];
                match &entry.state {
                    LoadState::Refused { rule, reason } => {
                        assert_eq!(rule.id(), want, "{}", case.file);
                        assert!(
                            reason.starts_with("unsupported grammar ")
                                && reason.contains(", needs release newer than 2026.11.16 ("),
                            "{}: {reason}",
                            case.file
                        );
                    }
                    LoadState::Loaded => panic!("{} loaded", case.file),
                }
                assert!(matches!(
                    lib.open(3, "model", "child_exit"),
                    Opened::NoPlaybook
                ));
                assert_eq!(lib.held(), 0);
            }
            (verdict, got) => wrong.push(format!("{}: {verdict}, got {got:?}", case.file)),
        }
    }
    // every case is tried, and every one that does not get its verdict is named
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert!(
        accepted >= 10 && refused >= 60,
        "{accepted} accept, {refused} reject"
    );
    // every rule of the document has a reject case; the loader's two have their own tests
    for rule in Rule::ALL {
        if !matches!(rule, Rule::File | Rule::Filename) {
            assert!(
                rules_seen.contains(rule.id()),
                "no reject case for {}",
                rule.id()
            );
        }
    }
    eprintln!("note: {accepted} accept and {refused} reject cases");
}

#[test]
fn grammar_limits_at_and_past_their_bounds() {
    let base = spec_block();
    let leaf = "{ p = \"unclean_exit\" }";
    let with_test = |test: &str| {
        format!(
            "{base}\n[[check]]\nid = \"extra\"\ntest = {test}\n\n[[cause]]\nid = \"extra\"\n\
             when = [\"extra\"]\naction = {{ action = \"advise\", text = \"x\" }}\n"
        )
    };
    let nested = |depth: usize| {
        let mut t = leaf.to_string();
        for _ in 1..depth {
            t = format!("{{ p = \"not\", of = {t} }}");
        }
        t
    };
    // depth: 3 parses, 4 is refused whole
    let p = grammar::parse_block(&with_test(&nested(MAX_DEPTH))).unwrap();
    assert_eq!(p.check("extra").unwrap().test.depth(), MAX_DEPTH);
    let r = grammar::parse_block(&with_test(&nested(MAX_DEPTH + 1))).unwrap_err();
    assert_eq!(r.rule, Rule::Depth, "{r}");

    // leaves, the whole block's: the example holds 3, so 13 more reach 16 and 14 more 17
    let all = |n: usize| format!("{{ p = \"all\", of = [{}] }}", vec![leaf; n].join(", "));
    let p = grammar::parse_block(&with_test(&all(MAX_LEAVES - 3))).unwrap();
    assert_eq!(p.leaves(), MAX_LEAVES);
    let r = grammar::parse_block(&with_test(&all(MAX_LEAVES - 2))).unwrap_err();
    assert_eq!(r.rule, Rule::Leaves, "{r}");
    // 17 leaves in one check as well
    let one = format!(
        "schema = 1\n[match]\nlayer = 3\nsubject = \"model\"\nreason = \"child_exit\"\n\
         [[check]]\nid = \"c\"\ntest = {}\n[[cause]]\nid = \"k\"\nwhen = [\"c\"]\n\
         action = {{ action = \"advise\", text = \"x\" }}\n",
        all(MAX_LEAVES + 1)
    );
    assert_eq!(grammar::parse_block(&one).unwrap_err().rule, Rule::Leaves);

    // whatever form a test takes: serde would read an array as a table's fields in order, so
    // v1 refuses one where it takes a table, and a depth of 5 or 40 leaves written as arrays
    // is refused whole, by the parse and by the start scan (review finding 1)
    let deep = "[\"all\", [[\"all\", [[\"all\", [[\"all\", [[\"unclean_exit\"]]]]]]]]]";
    let wide = format!(
        "[\"any\", [{}]]",
        vec!["[\"incident_count_at_least\", 1]"; 40].join(", ")
    );
    for test in [deep.to_string(), wide] {
        let b = format!(
            "schema = 1\n[match]\nlayer = 3\nsubject = \"model\"\nreason = \"child_exit\"\n\
             [[check]]\nid = \"c\"\ntest = {test}\n[[cause]]\nid = \"k\"\nwhen = [\"c\"]\n\
             action = {{ action = \"advise\", text = \"x\" }}\n"
        );
        assert!(b.len() <= MAX_BLOCK_BYTES, "{} B", b.len());
        let r = grammar::parse_block(&b).unwrap_err();
        assert_eq!(r.rule, Rule::Value, "{test}: {r}");
        let (_tmp, lib) = library_of(&[("repair-model-child-exit.md", &doc(&b))]);
        assert!(
            matches!(
                lib.entries()[0].state,
                LoadState::Refused {
                    rule: Rule::Value,
                    ..
                }
            ),
            "{test}: {:?}",
            lib.entries()[0].state
        );
        assert!(matches!(
            lib.open(3, "model", CHILD_EXIT),
            Opened::NoPlaybook
        ));
    }

    // the block's size: 2,048 B parses, 2,049 B is refused before any parse
    let pad = |n: usize| {
        let mut b = base.clone();
        let need = n - b.len();
        b.push('#');
        b.push_str(&"x".repeat(need - 2));
        b.push('\n');
        assert_eq!(b.len(), n);
        b
    };
    assert!(grammar::parse_block(&pad(MAX_BLOCK_BYTES)).is_ok());
    let r = grammar::parse_block(&pad(MAX_BLOCK_BYTES + 1)).unwrap_err();
    assert_eq!((r.rule, r.schema), (Rule::BlockSize, None), "{r}");
    assert!(r.detail.contains("2049 B"), "{r}");
    // and in a document, as the two fixtures hold them exactly
    for (name, len) in [
        ("accept-block-2048.md", MAX_BLOCK_BYTES),
        ("reject-block-2049.md", MAX_BLOCK_BYTES + 1),
    ] {
        let text = fixture(name);
        let block = grammar::checks_block(&text).unwrap();
        assert_eq!(block.len(), len, "{name}");
        assert!(block.starts_with(&base), "{name}");
    }
}

#[test]
fn grammar_subject_is_the_only_substitution() {
    // bound: every subject field of the model playbook names the incident's subject
    let text = fixture("accept-subject-bound.md");
    let (_tmp, lib) = library_of(&[("repair-model-child-exit.md", &text)]);
    let h = held(lib.open(3, "model", "child_exit"));
    assert_eq!(h.subject(), "model");
    let mut refs = 0;
    for c in &h.checks {
        c.test.for_each_leaf(&mut |p| {
            let id: &Ref<Supervised> = match p {
                Predicate::ServiceState { id, .. }
                | Predicate::RestartsAtLeast { id, .. }
                | Predicate::LogContains { id, .. } => id,
                Predicate::ExitIs(e) => &e.id,
                other => panic!("{other:?}"),
            };
            assert!(id.is_subject());
            assert_eq!(id.resolve(h.subject()), "model");
            refs += 1;
        });
    }
    assert_eq!(refs, 4);
    let restart = h.causes[0]
        .action
        .subject_ref()
        .expect("service.restart's field");
    assert_eq!(restart.resolve(h.subject()), "model");
    // serialised back, the action still says "@subject": the binding is the reader's, at plan()
    assert_eq!(
        serde_json::to_value(&h.causes[0].action).unwrap(),
        serde_json::json!({"action": "service.restart", "service_id": SUBJECT})
    );

    // no other substitution: an `@` value anywhere else is refused whole ...
    let model = "schema = 1\n[match]\nlayer = 3\nsubject = \"model\"\nreason = \"child_exit\"\n\
                 [[check]]\nid = \"c\"\ntest = { p = \"service_state\", id = \"model\", \
                 is = \"degraded\" }\n";
    let with_action =
        |a: &str| format!("{model}[[cause]]\nid = \"k\"\nwhen = [\"c\"]\naction = {a}\n");
    for a in [
        "{ action = \"service.restart\", service_id = \"@service\" }",
        "{ action = \"service.restart\", service_id = \"@model\" }",
        "{ action = \"advise\", text = \"@subject\" }",
        "{ action = \"human_step\", steps = [\"@subject\"] }",
        "{ action = \"radio.region.set\", region = \"@region\" }",
        "{ action = \"component.enable\", id = \"@subject\" }",
        "{ action = \"settings.set\", key = \"@subject\", value = true }",
    ] {
        let r = grammar::parse_block(&with_action(a)).unwrap_err();
        assert_eq!(r.rule, Rule::Subject, "{a}: {r}");
    }
    for test in [
        "{ p = \"log_contains\", id = \"model\", literal = \"@subject\" }",
        "{ p = \"file_exists\", root = \"state\", rel = \"@subject\" }",
        "{ p = \"service_reason\", id = \"model\", is = \"@subject\" }",
        "{ p = \"release_at_least\", calver = \"@release\" }",
        "{ p = \"component_enabled\", id = \"@subject\", is = true }",
    ] {
        let b = format!(
            "{model}[[check]]\nid = \"d\"\ntest = {test}\n[[cause]]\nid = \"k\"\n\
             when = [\"c\", \"d\"]\naction = {{ action = \"advise\", text = \"x\" }}\n"
        );
        let r = grammar::parse_block(&b).unwrap_err();
        assert_eq!(r.rule, Rule::Subject, "{test}: {r}");
    }
    // ... and text that only looks like a template is plain text, kept as written
    for literal in [
        "restart @subject now",
        "{{subject}}",
        "${SUBJECT}",
        "%s",
        "$(id)",
    ] {
        let b = with_action(&format!("{{ action = \"advise\", text = \"{literal}\" }}"));
        let p = grammar::parse_block(&b).unwrap();
        match &p.causes[0].action {
            Action::Advise { text } => assert_eq!(text.as_str(), literal),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn loader_refuses_g21_8_forms() {
    // each file named for its [match], so only the grammar's rule can refuse it
    let key = |layer: u8, subject: &str, reason: &str| {
        format!(
            "schema = 1\n[match]\nlayer = {layer}\nsubject = \"{subject}\"\nreason = \"{reason}\"\n"
        )
    };
    let check = |id: &str, test: &str| format!("[[check]]\nid = \"{id}\"\ntest = {test}\n");
    let cause = |when: &str, action: &str| {
        format!("[[cause]]\nid = \"k\"\nwhen = [\"{when}\"]\naction = {action}\n")
    };
    let state = "{ p = \"service_state\", id = \"model\", is = \"degraded\" }";
    let oom = "{ p = \"log_contains\", id = \"model\", literal = \"failed to allocate\" }";
    let open = "{ p = \"incident_count_at_least\", n = 1 }";
    let cases: Vec<(&str, String, Rule)> = vec![
        // a typed action on log text alone (§24 D21)
        (
            "repair-model-child-exit.md",
            key(3, "model", "child_exit")
                + &check("oom", oom)
                + &cause(
                    "oom",
                    "{ action = \"service.restart\", service_id = \"@subject\" }",
                ),
            Rule::LogOnly,
        ),
        // a bridge action and an interface action (§7.2's †, §24 D19)
        (
            "repair-model-child-exit.md",
            key(3, "model", "child_exit")
                + &check("c", state)
                + &cause("c", "{ action = \"bridge.order.set\", order = [\"lxmf\"] }"),
            Rule::HumanOnly,
        ),
        (
            "repair-model-child-exit.md",
            key(3, "model", "child_exit")
                + &check("c", state)
                + &cause(
                    "c",
                    "{ action = \"rns.interface.remove\", name = \"RNode\" }",
                ),
            Rule::HumanOnly,
        ),
        // `@subject` outside the compiled subject table: a component's, then 111d's
        (
            "repair-any-child-exit.md",
            key(6, ANY, CHILD_EXIT)
                + &check("c", open)
                + &cause(
                    "c",
                    "{ action = \"service.restart\", service_id = \"@subject\" }",
                ),
            Rule::Subject,
        ),
        (
            "repair-111d-unclean-exit.md",
            key(1, "111d", "unclean_exit")
                + &check("c", "{ p = \"exit_is\", id = \"@subject\", signal = 9 }")
                + &cause("c", "{ action = \"advise\", text = \"x\" }"),
            Rule::Subject,
        ),
    ];
    for (name, block, rule) in cases {
        // the same block with an advise (or a literal id) loads: the one rule refuses it
        let (_tmp, lib) = library_of(&[(name, &doc(&block))]);
        let entry = &lib.entries()[0];
        match &entry.state {
            LoadState::Refused { rule: got, reason } => {
                assert_eq!(*got, rule, "{block}");
                assert!(
                    reason
                        .starts_with("unsupported grammar 1, needs release newer than 2026.11.16"),
                    "{reason}"
                );
            }
            LoadState::Loaded => panic!("loaded:\n{block}"),
        }
        let row = vocab::ROWS
            .iter()
            .find(|r| grammar::render_filename(r) == name)
            .unwrap();
        let subject = if row.subject == ANY {
            "lxmf"
        } else {
            row.subject
        };
        assert!(matches!(
            lib.open(row.layer, subject, row.reason),
            Opened::NoPlaybook
        ));
    }
}

#[test]
fn loader_refuses_g21_11_forms() {
    // §24 D29: `within_events` is gone, and the agent's health reads ok or error only
    for (test, rule) in [
        (
            "{ p = \"restarts_at_least\", id = \"model\", n = 5, within_events = 10 }",
            Rule::UnknownField,
        ),
        (
            "{ p = \"health_is\", of = \"agent\", is = \"degraded\" }",
            Rule::Value,
        ),
        (
            "{ p = \"health_is\", of = \"daemon\", is = \"degraded\" }",
            Rule::Value,
        ),
    ] {
        let block = format!(
            "schema = 1\n[match]\nlayer = 3\nsubject = \"model\"\nreason = \"child_exit\"\n\
             [[check]]\nid = \"c\"\ntest = {test}\n[[cause]]\nid = \"k\"\nwhen = [\"c\"]\n\
             action = {{ action = \"advise\", text = \"x\" }}\n"
        );
        let (_tmp, lib) = library_of(&[("repair-model-child-exit.md", &doc(&block))]);
        match &lib.entries()[0].state {
            LoadState::Refused { rule: got, .. } => assert_eq!(*got, rule, "{test}"),
            LoadState::Loaded => panic!("loaded: {test}"),
        }
        assert!(matches!(
            lib.open(3, "model", "child_exit"),
            Opened::NoPlaybook
        ));
        // the forms v1 keeps parse
        let kept = block
            .replace(", within_events = 10", "")
            .replace("is = \"degraded\"", "is = \"error\"");
        assert!(grammar::parse_block(&kept).is_ok(), "{kept}");
    }
}

#[test]
fn grammar_spec_example_parses_and_loads() {
    let block = spec_block();
    // the fixture holds it byte for byte, in a whole Layer 0 entry
    let entry = fixture("accept-spec-example.md");
    assert_eq!(grammar::checks_block(&entry).unwrap(), block);

    let p = grammar::parse_block(&block).unwrap();
    assert_eq!(p.schema, 1);
    assert_eq!(p.severity, Severity::Error);
    assert_eq!(
        (p.key.layer, p.key.subject, p.key.reason),
        (3, "model", CHILD_EXIT)
    );
    let ids: Vec<&str> = p.checks.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["degraded", "oom"]);
    assert_eq!(p.check("oom").unwrap().test.leaves(), 2);
    assert_eq!(p.leaves(), 3);
    let causes: Vec<(&str, &str)> = p
        .causes
        .iter()
        .map(|c| (c.id.as_str(), c.action.name()))
        .collect();
    assert_eq!(
        causes,
        [
            ("held_degraded", "service.restart"),
            ("out_of_memory", "advise")
        ]
    );
    assert_eq!(
        p.causes[0].verify.as_ref().map(|v| v.0.as_str()),
        Some("the model row leaves error and the child stays up")
    );

    let (_tmp, lib) = library_of(&[("repair-model-child-exit.md", &entry)]);
    assert_eq!(lib.entries()[0].state, LoadState::Loaded);
    assert_eq!(lib.entries()[0].schema, Some(1));
    let h = held(lib.open(3, "model", CHILD_EXIT));
    assert_eq!(*h.playbook(), p);
    // a severity left out reads warning (§6.2's layout)
    let quiet = block.replace("severity = \"error\"\n", "");
    assert_eq!(
        grammar::parse_block(&quiet).unwrap().severity,
        Severity::Warning
    );
}

#[test]
fn grammar_match_renders_the_filename() {
    let row = vocab::lookup("model", CHILD_EXIT).unwrap();
    assert_eq!(
        (row.layer, row.subject, row.reason),
        (3, "model", CHILD_EXIT)
    );
    assert_eq!(grammar::render_filename(row), "repair-model-child-exit.md");
    assert_eq!(
        grammar::render_filename(vocab::lookup(ANY, CHILD_EXIT).unwrap()),
        "repair-any-child-exit.md"
    );
    // every row renders its own name, a Layer 0 slug (N01: `^[a-z0-9]+(-[a-z0-9]+)*\.md$`)
    let mut names = BTreeSet::new();
    for r in ROWS {
        let name = grammar::render_filename(r);
        let stem = name.strip_suffix(".md").unwrap();
        assert!(
            stem.split('-').all(|p| !p.is_empty()
                && p.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())),
            "{name}"
        );
        assert!(names.insert(name.clone()), "{name} twice");
    }
}

#[test]
fn loader_holds_no_parsed_playbook_after_the_last_incident_closes() {
    // G19 (5)'s unit half: a playbook is parsed when an incident with its fingerprint opens and
    // dropped when none is open; the library keeps only its [match] table
    let model = fixture("accept-spec-example.md");
    let any = fixture("accept-any-component.md");
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("repair-model-child-exit.md"), &model).unwrap();
    std::fs::write(tmp.path().join("repair-any-child-exit.md"), &any).unwrap();
    let lib = Library::scan(tmp.path(), RELEASE);
    assert_eq!(lib.held(), 0, "the start scan keeps no parsed playbook");

    // the observer's open incidents, each holding its playbook while it is open
    let mut open: BTreeMap<(u8, String, String), Held> = BTreeMap::new();
    for (layer, subject) in [(3, "model"), (6, "deltachat"), (6, "lxmf")] {
        let h = held(lib.open(layer, subject, CHILD_EXIT));
        open.insert((layer, subject.to_string(), CHILD_EXIT.to_string()), h);
    }
    assert_eq!(lib.held(), 3);
    // an incident no playbook serves holds nothing
    assert!(matches!(
        lib.open(1, "111d", "unclean_exit"),
        Opened::NoPlaybook
    ));
    let keys: Vec<_> = open.keys().cloned().collect();
    for (i, k) in keys.iter().enumerate() {
        open.remove(k);
        assert_eq!(lib.held(), keys.len() - i - 1);
    }
    assert_eq!(
        lib.held(),
        0,
        "after the last incident closes no parsed playbook is held"
    );

    // a re-open parses the file again (no copy was kept)
    let edited = model.replace(
        "a smaller model or more free memory is needed.",
        "a smaller model is needed.",
    );
    std::fs::write(tmp.path().join("repair-model-child-exit.md"), edited).unwrap();
    let h = held(lib.open(3, "model", CHILD_EXIT));
    match &h.causes[1].action {
        Action::Advise { text } => assert!(text.as_str().ends_with("a smaller model is needed.")),
        other => panic!("{other:?}"),
    }
    drop(h);
    assert_eq!(lib.held(), 0);
}

#[test]
fn loader_held_table_figure() {
    // §21 memory, the held [match] table: one loaded playbook per vocabulary row, the most a
    // release ships; printed for the Pi-floor record
    let tmp = tempfile::tempdir().unwrap();
    for r in ROWS {
        let block = format!(
            "schema = 1\n[match]\nlayer = {}\nsubject = \"{}\"\nreason = \"{}\"\n[[check]]\n\
             id = \"open\"\ntest = {{ p = \"incident_count_at_least\", n = 1 }}\n[[cause]]\n\
             id = \"seen\"\nwhen = [\"open\"]\n\
             action = {{ action = \"advise\", text = \"Seen.\" }}\n",
            r.layer, r.subject, r.reason
        );
        std::fs::write(tmp.path().join(grammar::render_filename(r)), doc(&block)).unwrap();
    }
    let started = std::time::Instant::now();
    let lib = Library::scan(tmp.path(), RELEASE);
    let took = started.elapsed();
    assert_eq!(lib.entries().len(), ROWS.len());
    assert!(lib.entries().iter().all(|e| e.is_loaded()));
    for r in ROWS {
        let subject = if r.subject == ANY { "kiwix" } else { r.subject };
        assert_eq!(
            lib.find(r.layer, subject, r.reason).and_then(|e| e.key),
            Some(r)
        );
    }
    let bytes = lib.table_bytes();
    eprintln!(
        "note: the held [match] table for {} playbooks: {bytes} B ({} B per entry), the start \
         scan {:?} (this build), no parsed playbook held",
        ROWS.len(),
        std::mem::size_of::<node111::daemon::heal::playbook::PlaybookEntry>(),
        took
    );
    assert!(bytes < 8 * 1024, "{bytes} B");
    assert_eq!(lib.held(), 0);
}

#[test]
fn kb_every_playbook_loads() {
    // §6.3: a node111 test loads every file under 0-knowledge/playbooks/ and fails on any
    // refusal (vacuous until row K3 writes the first playbooks)
    let dir = repo_root().join("0-knowledge/playbooks");
    let lib = Library::scan(&dir, RELEASE);
    let refused: Vec<String> = lib
        .entries()
        .iter()
        .filter_map(|e| match &e.state {
            LoadState::Refused { reason, .. } => Some(format!("{}.md: {reason}", e.slug)),
            LoadState::Loaded => None,
        })
        .collect();
    assert!(refused.is_empty(), "refused:\n{}", refused.join("\n"));
    assert_eq!(lib.skipped(), 0);
    eprintln!(
        "note: {} playbook(s) under {} load",
        lib.entries().len(),
        dir.display()
    );
}

#[test]
fn grammar_a_refusal_names_its_grammar_and_the_release() {
    let r = Refusal::new(Some(2), Rule::Schema, "this release reads grammar 1 to 1");
    assert_eq!(
        r.reason(RELEASE),
        "unsupported grammar 2, needs release newer than 2026.11.16 (schema: this release reads \
         grammar 1 to 1)"
    );
    let r = grammar::parse_document("no heading\n").unwrap_err();
    assert!(r
        .reason("dev")
        .starts_with("unsupported grammar ?, needs release newer than this one (checks_block: "));
}

// ---------------------------------------------------------------- the T0 evaluator (row D5)

/// Counts this thread's allocations while armed: row D5 adds no allocation beyond the parsed
/// playbook and its result.
struct Counting;

thread_local! {
    static ARMED: Cell<bool> = const { Cell::new(false) };
    static ALLOCATED: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

fn note_alloc(bytes: usize) {
    if ARMED.try_with(Cell::get).unwrap_or(false) {
        let _ = ALLOCATED.try_with(|a| {
            let (n, b) = a.get();
            a.set((n + 1, b + bytes));
        });
    }
}

// SAFETY: every call is forwarded to the system allocator unchanged; the counters are
// const-initialised thread-locals without a destructor (no allocation on access).
unsafe impl std::alloc::GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        note_alloc(layout.size());
        // SAFETY: forwarded with the caller's layout.
        unsafe { std::alloc::GlobalAlloc::alloc(&std::alloc::System, layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
        // SAFETY: `ptr` came from the system allocator with this layout.
        unsafe { std::alloc::GlobalAlloc::dealloc(&std::alloc::System, ptr, layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: std::alloc::Layout) -> *mut u8 {
        note_alloc(layout.size());
        // SAFETY: forwarded with the caller's layout.
        unsafe { std::alloc::GlobalAlloc::alloc_zeroed(&std::alloc::System, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: std::alloc::Layout, new: usize) -> *mut u8 {
        note_alloc(new);
        // SAFETY: `ptr` came from the system allocator with this layout.
        unsafe { std::alloc::GlobalAlloc::realloc(&std::alloc::System, ptr, layout, new) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// `f`'s value, and the allocations it made on this thread and their bytes.
fn allocations<R>(f: impl FnOnce() -> R) -> (R, usize, usize) {
    ALLOCATED.with(|a| a.set((0, 0)));
    ARMED.with(|a| a.set(true));
    let r = f();
    ARMED.with(|a| a.set(false));
    let (n, bytes) = ALLOCATED.with(Cell::get);
    (r, n, bytes)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FactsCases {
    schema: u32,
    case: Vec<FactsCase>,
}

/// One case of `facts.toml` (its header names every key).
#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct FactsCase {
    name: String,
    playbook: String,
    subject: Option<String>,
    holds: Vec<String>,
    satisfied: Vec<String>,
    #[serde(default)]
    log_only: Vec<String>,
    diagnosis: Option<String>,
    t1_enum: Vec<String>,
    per_mille: BTreeMap<String, u16>,
    files: BTreeMap<String, String>,
    #[serde(default)]
    facts: FactsIn,
}

#[derive(Deserialize, Debug, Default)]
#[serde(deny_unknown_fields)]
struct FactsIn {
    #[serde(default)]
    incident_count: u64,
    daemon_health: Option<String>,
    agent: Option<toml::Value>,
    unclean_exit: Option<bool>,
    release: Option<String>,
    disk: Option<DiskIn>,
    #[serde(default)]
    components: BTreeMap<String, bool>,
    roots: Option<Vec<String>>,
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    services: BTreeMap<String, String>,
    #[serde(default)]
    child: BTreeMap<String, ChildIn>,
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct DiskIn {
    free: u64,
    total: u64,
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct ChildIn {
    state: Option<String>,
    exit: Option<ExitIn>,
    seq: Option<u64>,
    #[serde(default)]
    restarts_in_window: u32,
    log: Option<Vec<String>>,
    log_fill: Option<FillIn>,
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct ExitIn {
    code: Option<i32>,
    signal: Option<i32>,
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct FillIn {
    lines: usize,
    bytes: usize,
}

fn facts_cases() -> Vec<FactsCase> {
    let path = fixtures_dir().join("facts.toml");
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let cases: FactsCases =
        toml::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert_eq!(cases.schema, 1);
    cases.case
}

/// A node's facts held in memory, as a facts case gives them: no read allocates, and none
/// touches a file.
#[derive(Debug, Default)]
struct NodeFacts {
    count: u64,
    daemon: Option<HealthStatus>,
    agent: Option<AgentProbe>,
    unclean: Option<bool>,
    release: Option<Calver>,
    disk: Option<DiskSpace>,
    components: BTreeMap<String, bool>,
    roots: Vec<FileRoot>,
    files: Vec<(FileRoot, String)>,
    services: BTreeMap<String, String>,
    children: BTreeMap<String, Child>,
}

/// A child this node supervises.
#[derive(Debug)]
struct Child {
    state: ChildState,
    exit: ExitFacts,
    log: Option<Vec<String>>,
}

const ROOTS: [(&str, FileRoot); 3] = [
    ("state", FileRoot::State),
    ("run", FileRoot::Run),
    ("data", FileRoot::Data),
];

fn root_of(name: &str) -> FileRoot {
    ROOTS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, r)| *r)
        .unwrap_or_else(|| panic!("no root {name:?}"))
}

impl NodeFacts {
    fn of(f: &FactsIn) -> NodeFacts {
        let children = f
            .child
            .iter()
            .map(|(id, c)| {
                assert!(ServiceId::parse(id).is_some(), "child {id:?}");
                let state = match c.state.as_deref().unwrap_or("running") {
                    "running" => ChildState::Running,
                    "backoff" => ChildState::Backoff,
                    "degraded" => ChildState::Degraded,
                    "stopped" => ChildState::Stopped,
                    other => panic!("child state {other:?}"),
                };
                let exit = match &c.exit {
                    None => ExitFacts {
                        seq: c.seq.unwrap_or(0),
                        restarts_in_window: c.restarts_in_window,
                        ..ExitFacts::default()
                    },
                    Some(e) => {
                        assert!(
                            e.code.is_some() != e.signal.is_some(),
                            "{id}: code or signal"
                        );
                        ExitFacts {
                            seq: c.seq.unwrap_or(1),
                            code: e.code,
                            signal: e.signal,
                            requested: false,
                            restarts_in_window: c.restarts_in_window,
                        }
                    }
                };
                assert!(
                    c.log.is_some() || c.log_fill.is_none(),
                    "{id}: a fill needs a log"
                );
                let log = c.log.clone().map(|mut lines| {
                    if let Some(fill) = &c.log_fill {
                        lines.extend((0..fill.lines).map(|_| ".".repeat(fill.bytes)));
                    }
                    lines
                });
                (id.clone(), Child { state, exit, log })
            })
            .collect();
        NodeFacts {
            count: f.incident_count,
            daemon: f.daemon_health.as_deref().map(|h| match h {
                "ok" => HealthStatus::Ok,
                "error" => HealthStatus::Error,
                other => panic!("daemon_health {other:?}"),
            }),
            agent: f.agent.as_ref().map(|a| match a {
                toml::Value::Integer(code) => AgentProbe::Status(u16::try_from(*code).unwrap()),
                toml::Value::String(s) if s == "unreachable" => AgentProbe::Unreachable,
                other => panic!("agent {other:?}"),
            }),
            unclean: f.unclean_exit,
            release: f.release.as_deref().map(|r| r.parse().expect("a calver")),
            disk: f.disk.as_ref().map(|d| DiskSpace {
                free: d.free,
                total: d.total,
            }),
            components: f.components.clone(),
            roots: match &f.roots {
                Some(names) => names.iter().map(|n| root_of(n)).collect(),
                None => ROOTS.iter().map(|(_, r)| *r).collect(),
            },
            files: f
                .files
                .iter()
                .map(|p| {
                    let (root, rel) = p.split_once('/').expect("<root>/<rel>");
                    (root_of(root), rel.to_string())
                })
                .collect(),
            services: f.services.clone(),
            children,
        }
    }
}

impl Facts for NodeFacts {
    fn child_state(&self, id: ServiceId) -> Option<ChildState> {
        self.children.get(id.as_str()).map(|c| c.state)
    }
    fn exit_facts(&self, id: ServiceId) -> Option<ExitFacts> {
        self.children.get(id.as_str()).map(|c| c.exit)
    }
    fn service_reason(&self, id: ServiceId) -> Option<&str> {
        self.services.get(id.as_str()).map(String::as_str)
    }
    fn incident_count(&self) -> u64 {
        self.count
    }
    fn daemon_health(&self) -> Option<HealthStatus> {
        self.daemon
    }
    fn agent_probe(&self) -> Option<AgentProbe> {
        self.agent
    }
    fn file_exists(&self, root: FileRoot, rel: &str) -> Option<bool> {
        self.roots
            .contains(&root)
            .then(|| self.files.iter().any(|(r, p)| *r == root && p == rel))
    }
    fn log_tail(&self, id: ServiceId) -> Option<Cow<'_, [String]>> {
        self.children
            .get(id.as_str())?
            .log
            .as_deref()
            .map(Cow::Borrowed)
    }
    fn disk_space(&self) -> Option<DiskSpace> {
        self.disk
    }
    fn unclean_exit(&self) -> Option<bool> {
        self.unclean
    }
    fn component_enabled(&self, id: &str) -> Option<bool> {
        self.components.get(id).copied()
    }
    fn release(&self) -> Option<Calver> {
        self.release
    }
}

/// Every read a [`Facts`] offers, by its method's name.
const READS: [&str; 12] = [
    "child_state",
    "exit_facts",
    "service_reason",
    "incident_count",
    "daemon_health",
    "agent_probe",
    "file_exists",
    "log_tail",
    "disk_space",
    "unclean_exit",
    "component_enabled",
    "release",
];

/// A [`Facts`] that answers from a node's facts and panics on any read the evaluation may not make
/// (G21 (11)'s unit half): a read `allow` does not name, a `file_exists` (the one `metadata()`
/// call of a `file_exists` leaf) past `metadata`, a `log_tail` past `tails` or a second one of
/// the same child (§6.2 "one file tail": one tail read a child a run, however many
/// `log_contains` leaves name it). Every read is recorded.
struct Strict<'a> {
    node: &'a NodeFacts,
    allow: &'a [&'a str],
    metadata: usize,
    tails: usize,
    reads: RefCell<Vec<&'static str>>,
    tailed: RefCell<BTreeSet<&'static str>>,
}

impl<'a> Strict<'a> {
    fn new(node: &'a NodeFacts, allow: &'a [&'a str], metadata: usize, tails: usize) -> Self {
        Strict {
            node,
            allow,
            metadata,
            tails,
            reads: RefCell::default(),
            tailed: RefCell::default(),
        }
    }

    fn read(&self, name: &'static str) {
        assert!(
            self.allow.contains(&name),
            "a read the evaluation may not make: {name}"
        );
        let mut reads = self.reads.borrow_mut();
        reads.push(name);
        let n = reads.iter().filter(|r| **r == name).count();
        match name {
            "file_exists" => assert!(
                n <= self.metadata,
                "metadata() call {n} of {}",
                self.metadata
            ),
            "log_tail" => assert!(n <= self.tails, "tail read {n} of {}", self.tails),
            _ => {}
        }
    }

    fn count(&self, name: &str) -> usize {
        self.reads.borrow().iter().filter(|r| **r == name).count()
    }
}

impl Facts for Strict<'_> {
    fn child_state(&self, id: ServiceId) -> Option<ChildState> {
        self.read("child_state");
        self.node.child_state(id)
    }
    fn exit_facts(&self, id: ServiceId) -> Option<ExitFacts> {
        self.read("exit_facts");
        self.node.exit_facts(id)
    }
    fn service_reason(&self, id: ServiceId) -> Option<&str> {
        self.read("service_reason");
        self.node.service_reason(id)
    }
    fn incident_count(&self) -> u64 {
        self.read("incident_count");
        self.node.incident_count()
    }
    fn daemon_health(&self) -> Option<HealthStatus> {
        self.read("daemon_health");
        self.node.daemon_health()
    }
    fn agent_probe(&self) -> Option<AgentProbe> {
        self.read("agent_probe");
        self.node.agent_probe()
    }
    fn file_exists(&self, root: FileRoot, rel: &str) -> Option<bool> {
        self.read("file_exists");
        self.node.file_exists(root, rel)
    }
    fn log_tail(&self, id: ServiceId) -> Option<Cow<'_, [String]>> {
        self.read("log_tail");
        assert!(
            self.tailed.borrow_mut().insert(id.as_str()),
            "a second tail read of {} in one run",
            id.as_str()
        );
        self.node.log_tail(id)
    }
    fn disk_space(&self) -> Option<DiskSpace> {
        self.read("disk_space");
        self.node.disk_space()
    }
    fn unclean_exit(&self) -> Option<bool> {
        self.read("unclean_exit");
        self.node.unclean_exit()
    }
    fn component_enabled(&self, id: &str) -> Option<bool> {
        self.read("component_enabled");
        self.node.component_enabled(id)
    }
    fn release(&self) -> Option<Calver> {
        self.read("release");
        self.node.release()
    }
}

/// The leaves of `p` named `name`.
fn leaves_named(p: &Playbook, name: &str) -> usize {
    let mut n = 0;
    for c in &p.checks {
        c.test
            .for_each_leaf(&mut |l| n += usize::from(l.name() == name));
    }
    n
}

/// The children whose tail the `log_contains` leaves of `p` read for an incident on `subject`:
/// each once a run, however many leaves name it.
fn tail_children(p: &Playbook, subject: &str) -> BTreeSet<&'static str> {
    let mut ids = BTreeSet::new();
    for c in &p.checks {
        c.test.for_each_leaf(&mut |l| {
            if let Predicate::LogContains { id, .. } = l {
                let child = match id {
                    Ref::Id(s) => Some(s.0),
                    Ref::Subject => Supervised::parse(subject).map(|s| s.0),
                };
                ids.extend(child.map(ServiceId::as_str));
            }
        });
    }
    ids
}

/// What an evaluation says, in a facts case's terms.
#[derive(Debug, PartialEq)]
struct Outcome {
    holds: Vec<String>,
    satisfied: Vec<String>,
    log_only: Vec<String>,
    diagnosis: Option<String>,
    t1_enum: Vec<String>,
    per_mille: BTreeMap<String, u16>,
    files: BTreeMap<String, String>,
}

impl Outcome {
    fn of(e: &Evaluation) -> Outcome {
        Outcome {
            holds: e
                .checks()
                .filter(|(_, v)| v.holds)
                .map(|(id, _)| id.to_string())
                .collect(),
            satisfied: e.satisfied().map(|c| c.id.clone()).collect(),
            log_only: e
                .causes()
                .filter(|(_, v)| v.log_only)
                .map(|(c, _)| c.id.clone())
                .collect(),
            diagnosis: match e.verdict() {
                Verdict::Diagnosed(c) => Some(c.id.clone()),
                Verdict::Several | Verdict::NoCause => None,
            },
            t1_enum: e.t1_enum().into_iter().map(String::from).collect(),
            per_mille: e
                .causes()
                .map(|(c, v)| (c.id.clone(), v.checks_satisfied))
                .collect(),
            files: e
                .causes()
                .map(|(c, _)| {
                    (
                        c.id.clone(),
                        e.files(&c.id).expect("its cause").name().into(),
                    )
                })
                .collect(),
        }
    }

    fn want(case: &FactsCase) -> Outcome {
        Outcome {
            holds: case.holds.clone(),
            satisfied: case.satisfied.clone(),
            log_only: case.log_only.clone(),
            diagnosis: case.diagnosis.clone(),
            t1_enum: case.t1_enum.clone(),
            per_mille: case.per_mille.clone(),
            files: case.files.clone(),
        }
    }
}

/// A facts case's playbook: an accept case of `cases.toml`, parsed.
fn facts_playbook(case: &FactsCase, accepts: &BTreeSet<String>) -> (Playbook, String) {
    assert!(
        accepts.contains(&case.playbook),
        "{}: {} is no accept case of cases.toml",
        case.name,
        case.playbook
    );
    let text = fixture(&case.playbook);
    let p = grammar::parse_document(&text).unwrap_or_else(|r| panic!("{}: {r}", case.playbook));
    (p, text)
}

#[test]
fn eval_every_facts_case() {
    // §6.2's window is the log route's 100 lines (`N/services/log.rs`), and 8 KiB of them
    assert_eq!(TAIL_LINES, node111::daemon::services::log::DEFAULT_LINES);
    assert_eq!(TAIL_BYTES, 8 * 1024);

    let accepts: BTreeSet<String> = cases()
        .into_iter()
        .filter(|c| c.verdict == "accept")
        .map(|c| c.file)
        .collect();
    let cases = facts_cases();
    let mut names = BTreeSet::new();
    let mut predicates = BTreeSet::new();
    let mut wrong: Vec<String> = Vec::new();
    // log_contains leaves served from a tail their run had already read
    let mut shared_tails = 0usize;
    for case in &cases {
        assert!(names.insert(case.name.as_str()), "{} twice", case.name);
        let (p, text) = facts_playbook(case, &accepts);
        for c in &p.checks {
            c.test.for_each_leaf(&mut |l| {
                predicates.insert(l.name());
            });
        }
        let subject = case.subject.as_deref().unwrap_or(p.key.subject);
        let node = NodeFacts::of(&case.facts);

        // every leaf read once: one metadata() call per file_exists leaf, one read per other
        // leaf, and one tail read per child the log_contains leaves name (§6.2 "one file tail")
        let (metadata, logs, tails) = (
            leaves_named(&p, "file_exists"),
            leaves_named(&p, "log_contains"),
            tail_children(&p, subject).len(),
        );
        let strict = Strict::new(&node, &READS, metadata, tails);
        let e = eval::evaluate(&p, subject, &strict);
        assert_eq!(strict.count("file_exists"), metadata, "{}", case.name);
        assert_eq!(strict.count("log_tail"), tails, "{}", case.name);
        assert_eq!(
            strict.reads.borrow().len() - tails,
            p.leaves() - logs,
            "{}",
            case.name
        );
        shared_tails += logs - tails;

        let got = Outcome::of(&e);
        let want = Outcome::want(case);
        if got != want {
            wrong.push(format!("{}:\n want {want:?}\n  got {got:?}", case.name));
            continue;
        }

        // the T0 result the incident records (row D6): each check's word, the satisfied causes,
        // the others ruled out, the playbook's severity
        let t0 = e
            .t0_result()
            .unwrap_or_else(|e| panic!("{}: {e}", case.name));
        let words: Vec<(String, String)> = t0
            .checks
            .iter()
            .map(|c| (c.check_id().to_string(), c.result().to_string()))
            .collect();
        let expect: Vec<(String, String)> = p
            .checks
            .iter()
            .map(|c| {
                let word = if case.holds.contains(&c.id) {
                    "true"
                } else {
                    "false"
                };
                (c.id.clone(), word.to_string())
            })
            .collect();
        assert_eq!(words, expect, "{}", case.name);
        assert_eq!(t0.satisfied, case.satisfied, "{}", case.name);
        let ruled_out: Vec<&String> = p
            .causes
            .iter()
            .map(|c| &c.id)
            .filter(|id| !case.satisfied.contains(id))
            .collect();
        assert_eq!(
            t0.ruled_out.iter().collect::<Vec<_>>(),
            ruled_out,
            "{}",
            case.name
        );
        assert_eq!(
            t0.severity.map(|s| format!("{s:?}").to_lowercase()),
            Some(p.severity.as_str().to_string()),
            "{}",
            case.name
        );

        // the same through the loader: the playbook held while the incident is open, its
        // subject the incident's
        let name = p.filename();
        let (_tmp, lib) = library_of(&[(name.as_str(), text.as_str())]);
        let h = held(lib.open(p.key.layer, subject, p.key.reason));
        assert_eq!(h.subject(), subject);
        assert_eq!(
            eval::evaluate_held(&h, &node),
            eval::evaluate(&p, subject, &node),
            "{}",
            case.name
        );
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    // the twelve predicates are each read in some case
    let twelve: BTreeSet<&str> = grammar::PREDICATES.into_iter().collect();
    assert_eq!(predicates, twelve);
    assert!(cases.len() >= 30, "{} facts cases", cases.len());
    assert!(
        shared_tails > 0,
        "some case has two log_contains leaves on one child"
    );
    eprintln!("note: {} facts cases", cases.len());
}

/// A playbook of one check `c` testing `test` (a `[3, model, child_exit]` playbook) and one
/// `advise` cause on it.
fn one_check(test: &str) -> Playbook {
    let block = format!(
        "schema = 1\n[match]\nlayer = 3\nsubject = \"model\"\nreason = \"child_exit\"\n\
         [[check]]\nid = \"c\"\ntest = {test}\n[[cause]]\nid = \"k\"\nwhen = [\"c\"]\n\
         action = {{ action = \"advise\", text = \"x\" }}\n"
    );
    grammar::parse_block(&block).unwrap_or_else(|r| panic!("{r}\n{block}"))
}

/// A node whose every fact is there and makes every leaf of
/// [`eval_every_predicate_reads_only_its_fact`] hold.
fn full_node() -> NodeFacts {
    let mut children = BTreeMap::new();
    children.insert(
        "model".to_string(),
        Child {
            state: ChildState::Running,
            exit: ExitFacts {
                seq: 7,
                code: Some(1),
                signal: None,
                requested: false,
                restarts_in_window: 2,
            },
            log: Some(vec!["one line".into(), "a literal x".into()]),
        },
    );
    NodeFacts {
        count: 2,
        daemon: Some(HealthStatus::Ok),
        agent: Some(AgentProbe::Status(200)),
        unclean: Some(true),
        release: Some("2026.11.16".parse().unwrap()),
        disk: Some(DiskSpace {
            free: 4,
            total: 100,
        }),
        components: [("kiwix".to_string(), true)].into_iter().collect(),
        roots: ROOTS.iter().map(|(_, r)| *r).collect(),
        files: vec![(FileRoot::State, "heal/run".into())],
        services: [("model".to_string(), "health_error".to_string())]
            .into_iter()
            .collect(),
        children,
    }
}

#[test]
fn eval_every_predicate_reads_only_its_fact() {
    // G21 (11)'s unit half: every predicate evaluated through a Facts that panics on any read
    // beyond the leaf's own; the one metadata() call and the tail read at most once each
    let node = full_node();
    let leaves = [
        (
            "{ p = \"service_state\", id = \"model\", is = \"running\" }",
            "child_state",
        ),
        (
            "{ p = \"service_reason\", id = \"model\", is = \"health_error\" }",
            "service_reason",
        ),
        (
            "{ p = \"restarts_at_least\", id = \"model\", n = 2 }",
            "exit_facts",
        ),
        (
            "{ p = \"incident_count_at_least\", n = 2 }",
            "incident_count",
        ),
        (
            "{ p = \"exit_is\", id = \"model\", code = 1 }",
            "exit_facts",
        ),
        (
            "{ p = \"health_is\", of = \"daemon\", is = \"ok\" }",
            "daemon_health",
        ),
        (
            "{ p = \"health_is\", of = \"agent\", is = \"ok\" }",
            "agent_probe",
        ),
        (
            "{ p = \"file_exists\", root = \"state\", rel = \"heal/run\" }",
            "file_exists",
        ),
        (
            "{ p = \"log_contains\", id = \"@subject\", literal = \"literal x\" }",
            "log_tail",
        ),
        ("{ p = \"disk_free_below\", percent = 5 }", "disk_space"),
        ("{ p = \"unclean_exit\" }", "unclean_exit"),
        (
            "{ p = \"component_enabled\", id = \"kiwix\", is = true }",
            "component_enabled",
        ),
        (
            "{ p = \"release_at_least\", calver = \"2026.11.16\" }",
            "release",
        ),
    ];
    let mut named = BTreeSet::new();
    for (test, read) in leaves {
        let p = one_check(test);
        named.insert(p.checks[0].test.name());
        let strict = Strict::new(&node, std::slice::from_ref(&read), 1, 1);
        let e = eval::evaluate(&p, "model", &strict);
        assert!(e.check("c").unwrap().holds, "{test}");
        assert_eq!(*strict.reads.borrow(), [read], "{test}: its one read");
    }
    let twelve: BTreeSet<&str> = grammar::PREDICATES.into_iter().collect();
    assert_eq!(named, twelve);

    // a second metadata() call or tail read would panic: two leaves, two of each, and a budget
    // of one fails the run
    let p = one_check(
        "{ p = \"all\", of = [{ p = \"file_exists\", root = \"run\", rel = \"a\" }, \
         { p = \"file_exists\", root = \"run\", rel = \"b\" }] }",
    );
    let strict = Strict::new(&node, &READS, 1, 1);
    let twice = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        eval::evaluate(&p, "model", &strict);
    }));
    assert!(
        twice.is_err(),
        "the budget panics on a second metadata() call"
    );
    let strict = Strict::new(&node, &READS, 2, 0);
    eval::evaluate(&p, "model", &strict);
    assert_eq!(strict.count("file_exists"), 2, "one call per leaf");
}

/// A node's facts whose child log grows between two reads: each tail read returns
/// `<child> snapshot <n>`, `n` the reads made before it; every read is counted, by child.
struct Growing {
    reads: RefCell<Vec<&'static str>>,
}

impl Facts for Growing {
    fn child_state(&self, _: ServiceId) -> Option<ChildState> {
        None
    }
    fn exit_facts(&self, _: ServiceId) -> Option<ExitFacts> {
        None
    }
    fn service_reason(&self, _: ServiceId) -> Option<&str> {
        None
    }
    fn incident_count(&self) -> u64 {
        0
    }
    fn daemon_health(&self) -> Option<HealthStatus> {
        None
    }
    fn agent_probe(&self) -> Option<AgentProbe> {
        None
    }
    fn file_exists(&self, _: FileRoot, _: &str) -> Option<bool> {
        None
    }
    fn log_tail(&self, id: ServiceId) -> Option<Cow<'_, [String]>> {
        let mut reads = self.reads.borrow_mut();
        let line = format!("{} snapshot {}", id.as_str(), reads.len());
        reads.push(id.as_str());
        Some(Cow::Owned(vec![line]))
    }
    fn disk_space(&self) -> Option<DiskSpace> {
        None
    }
    fn unclean_exit(&self) -> Option<bool> {
        None
    }
    fn component_enabled(&self, _: &str) -> Option<bool> {
        None
    }
    fn release(&self) -> Option<Calver> {
        None
    }
}

#[test]
fn eval_one_tail_read_per_child_a_run() {
    // §6.2 "one file tail": however many log_contains leaves name a child (by its id or by
    // `@subject`), its tail is read once a run and every such leaf matches the lines of that one
    // read, so one run's checks rest on one snapshot of each log; another child's tail is its
    // own read; the next run reads afresh
    let p = grammar::parse_block(
        "schema = 1\n[match]\nlayer = 3\nsubject = \"model\"\nreason = \"child_exit\"\n\
         [[check]]\nid = \"first\"\n\
         test = { p = \"log_contains\", id = \"model\", literal = \"model snapshot 0\" }\n\
         [[check]]\nid = \"again\"\n\
         test = { p = \"log_contains\", id = \"@subject\", literal = \"model snapshot 0\" }\n\
         [[check]]\nid = \"both\"\ntest = { p = \"all\", of = [\
         { p = \"log_contains\", id = \"model\", literal = \"snapshot 0\" }, \
         { p = \"log_contains\", id = \"agent\", literal = \"agent snapshot 1\" }] }\n\
         [[check]]\nid = \"agent_again\"\n\
         test = { p = \"log_contains\", id = \"agent\", literal = \"agent snapshot 1\" }\n\
         [[cause]]\nid = \"k\"\nwhen = [\"first\", \"again\", \"both\", \"agent_again\"]\n\
         action = { action = \"advise\", text = \"x\" }\n",
    )
    .unwrap_or_else(|r| panic!("{r}"));
    assert_eq!(leaves_named(&p, "log_contains"), 5);
    let growing = Growing {
        reads: RefCell::default(),
    };
    let e = eval::evaluate(&p, "model", &growing);
    assert_eq!(
        *growing.reads.borrow(),
        ["model", "agent"],
        "one read a child"
    );
    for id in ["first", "again", "both", "agent_again"] {
        assert!(e.check(id).unwrap().holds, "{id}: the run's one snapshot");
    }
    assert_eq!(e.verdict(), Verdict::Diagnosed(&p.causes[0]));
    // the next run reads each child afresh: nothing is held between runs
    let e = eval::evaluate(&p, "model", &growing);
    assert_eq!(growing.reads.borrow().len(), 4);
    assert!(!e.check("first").unwrap().holds, "the log grew: snapshot 2");
    // a subject that names no supervised child reads no tail for `@subject`
    let growing = Growing {
        reads: RefCell::default(),
    };
    eval::evaluate(&p, "kb", &growing);
    assert_eq!(*growing.reads.borrow(), ["model", "agent"]);
}

#[test]
fn eval_restarts_at_least_reads_restarts_in_window() {
    // §3.2, §24 D29: the window the back-off schedule holds, never `seq` (every exit since the
    // spawn) nor the incident's count; `within_events` is refused by the grammar (row D4)
    let mut node = full_node();
    node.count = 100;
    if let Some(c) = node.children.get_mut("model") {
        c.exit.seq = 100;
        c.exit.restarts_in_window = 2;
    }
    for (n, holds) in [(1, true), (2, true), (3, false), (100, false)] {
        let p = one_check(&format!(
            "{{ p = \"restarts_at_least\", id = \"model\", n = {n} }}"
        ));
        let strict = Strict::new(&node, &["exit_facts"], 0, 0);
        let e = eval::evaluate(&p, "model", &strict);
        assert_eq!(e.check("c").unwrap().holds, holds, "n = {n}");
    }
}

#[test]
fn eval_g21_9_the_t1_enum_and_log_text_alone() {
    let model = |state, exit: ExitFacts, log: &[&str]| NodeFacts {
        children: [(
            "model".to_string(),
            Child {
                state,
                exit,
                log: Some(log.iter().map(|l| l.to_string()).collect()),
            },
        )]
        .into_iter()
        .collect(),
        ..NodeFacts::default()
    };
    let killed = ExitFacts {
        seq: 5,
        signal: Some(9),
        restarts_in_window: 5,
        ..ExitFacts::default()
    };

    // two causes satisfied: T1's enum is those two
    let p = grammar::parse_document(&fixture("accept-spec-example.md")).unwrap();
    let both = model(ChildState::Degraded, killed, &["failed to allocate"]);
    let e = eval::evaluate(&p, "model", &both);
    assert_eq!(e.verdict(), Verdict::Several);
    assert_eq!(e.t1_enum(), ["held_degraded", "out_of_memory"]);
    // none: the playbook's causes plus `unknown`
    let e = eval::evaluate(&p, "model", &NodeFacts::default());
    assert_eq!(e.verdict(), Verdict::NoCause);
    assert_eq!(e.t1_enum(), ["held_degraded", "out_of_memory", "unknown"]);
    // a cause whose checks are not all satisfied (T1's pick, `model_only`) files advise only
    assert_eq!(e.files("held_degraded"), Some(Files::Advise));
    // one: T0's diagnosis, no T1 enum
    let one = model(ChildState::Degraded, ExitFacts::default(), &[]);
    let e = eval::evaluate(&p, "model", &one);
    match e.verdict() {
        Verdict::Diagnosed(c) => assert_eq!(c.id, "held_degraded"),
        other => panic!("{other:?}"),
    }
    assert!(e.t1_enum().is_empty());

    // a cause satisfied by log_contains leaves alone files advise: its check held through its
    // log leaf, the degraded leaf false
    let p = grammar::parse_document(&fixture("accept-log-or-state.md")).unwrap();
    let logged = model(
        ChildState::Running,
        ExitFacts::default(),
        &["failed to allocate"],
    );
    let e = eval::evaluate(&p, "model", &logged);
    assert_eq!(
        e.check("either"),
        Some(CheckValue {
            holds: true,
            grounded: false
        })
    );
    match e.verdict() {
        Verdict::Diagnosed(c) => assert_eq!(c.id, "restart_it"),
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        e.cause("restart_it"),
        Some(CauseValue {
            satisfied: true,
            log_only: true,
            checks_satisfied: 1000
        })
    ));
    assert_eq!(e.files("restart_it"), Some(Files::Advise));
    // the same check held through the degraded child: the restart stands
    let degraded = model(
        ChildState::Degraded,
        ExitFacts::default(),
        &["failed to allocate"],
    );
    let e = eval::evaluate(&p, "model", &degraded);
    assert!(matches!(
        e.files("restart_it"),
        Some(Files::Action(Action::ServiceRestart {
            service_id: Ref::Subject
        }))
    ));
}

#[test]
fn eval_the_evaluator_names_no_io_and_keeps_no_state() {
    // §6.2 "Evaluating a predicate makes no request (no HTTP, no socket, no child spawned)"
    // and "no ring of past transitions is kept": the evaluator reaches the node only through
    // `Facts`; its code (comments and literals masked, its tests left out) names no file,
    // socket, process, thread, task, clock, lock or static
    let path = manifest_dir().join("src/daemon/heal/playbook/eval.rs");
    let raw =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let code = raw.split(TESTS_START).next().unwrap_or_default();
    let text = mask(code);
    let mut found: Vec<String> = Vec::new();
    for word in [
        "std::fs",
        "std::net",
        "std::process",
        "std::thread",
        "std::io",
        "std::os",
        "std::time",
        "std::sync",
        "std::cell",
        "std::env",
        "tokio",
        "libc",
        "nix",
        "reqwest",
        "hyper",
        "File",
        "OpenOptions",
        "TcpStream",
        "UdpSocket",
        "UnixStream",
        "Command",
        "spawn",
        "spawn_blocking",
        "sleep",
        "interval",
        "Instant",
        "SystemTime",
        "thread_local",
        "Mutex",
        "RwLock",
        "OnceLock",
        "OnceCell",
        "LazyLock",
        "Cell",
        "RefCell",
        "VecDeque",
        "log",
        "probe",
    ] {
        if word_indices(&text, word).next().is_some() {
            found.push(word.to_string());
        }
    }
    if text.contains("Atomic") {
        found.push("Atomic".into());
    }
    // a `static` item (a lifetime `'static` is no item)
    for i in word_indices(&text, "static") {
        if !text[..i].ends_with('\'') {
            found.push(format!("static at byte {i}"));
        }
    }
    // the imports: types and pure functions of these modules only
    for line in text
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("use "))
    {
        let path = &line["use ".len()..];
        let ok = [
            "crate::calver::",
            "crate::daemon::health::",
            "crate::daemon::heal::",
            "crate::daemon::services::{",
            "crate::daemon::supervise::{",
            "mesh111::store::DiskSpace",
            "std::borrow::Cow",
        ]
        .iter()
        .any(|p| path.starts_with(p));
        if !ok {
            found.push(format!("use {path}"));
        }
    }
    assert!(found.is_empty(), "eval.rs names: {found:?}");
    assert!(
        code.contains("pub trait Facts"),
        "the scan read the evaluator"
    );

    // the same facts, the same result, whatever ran before: nothing is held between runs
    let p = grammar::parse_document(&fixture("accept-every-predicate.md")).unwrap();
    let full = full_node();
    let empty = NodeFacts::default();
    let first = eval::evaluate(&p, "model", &full);
    let other = eval::evaluate(&p, "model", &empty);
    assert_ne!(first, other);
    assert_eq!(eval::evaluate(&p, "model", &full), first);
}

#[test]
fn eval_allocates_its_result_and_nothing_else() {
    // row D5's "never adds an allocation beyond the parsed playbook and its result": two
    // vectors sized to the playbook's checks and causes, over facts whose reads allocate
    // nothing
    let accepts: BTreeSet<String> = cases()
        .into_iter()
        .filter(|c| c.verdict == "accept")
        .map(|c| c.file)
        .collect();
    let mut most = 0usize;
    for case in facts_cases() {
        let (p, _) = facts_playbook(&case, &accepts);
        let node = NodeFacts::of(&case.facts);
        let subject = case.subject.as_deref().unwrap_or(p.key.subject);
        let (e, n, bytes) = allocations(|| eval::evaluate(&p, subject, &node));
        let result = p.checks.len() * std::mem::size_of::<CheckValue>()
            + p.causes.len() * std::mem::size_of::<CauseValue>();
        assert!(
            n <= 2 && bytes <= result,
            "{}: {n} allocations, {bytes} B; the result is {result} B",
            case.name
        );
        assert_eq!(e.checks().count(), p.checks.len());
        most = most.max(bytes);
    }
    // the counter sees an allocation when there is one
    let (v, n, _) = allocations(|| vec![0u8; 3]);
    assert_eq!((v.len(), n), (3, 1));
    eprintln!("note: an evaluation allocates its result only, at most {most} B in these cases");
}
