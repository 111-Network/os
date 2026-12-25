//! "Applies cleanly" (Layer 9 §8.4): whether the unified diff a `patch` task
//! drafted applies to the pinned source tree (§8.3), found in memory with
//! `diffy`. No git, no `patch`, no process, no write.
//!
//! The diff is a model's text, so it is read as hostile: [`sections`] takes
//! the one shape a draft may have, and checks its size, files, hunks, lines
//! and paths, before `diffy` sees a byte. A line it cannot place refuses the
//! diff: `diffy`, like git, would pass over it, and the draft would read
//! "applies cleanly" with a part of it lost. An accepted draft leaves the hub
//! as a `git am` mail (§9 item 1), so what git would refuse is refused here
//! too, whatever `diffy` makes of it ([`place`]).

use std::borrow::Cow;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read};
use std::path::Path;

use diffy::{Hunk, Line, Patch};

/// The diff's bounds. Its bytes are what a `patch` task collects at most.
const MAX_DIFF: usize = 256 * 1024;
const MAX_FILES: usize = 64;
const MAX_HUNKS: usize = 512;
/// Lines of all hunks together.
const MAX_LINES: usize = 10_000;
const MAX_PATH: usize = 255;
/// Digits of a line number or a count in a hunk's header.
const MAX_DIGITS: usize = 7;
/// A file of the tree. `diffy` may look for a hunk at every line of it, so
/// its lines are bounded too.
const MAX_FILE: usize = 2 * 1024 * 1024;
const MAX_FILE_LINES: usize = 50_000;

const NO_NEWLINE: &str = "\\ No newline at end of file";

/// What a drafted diff comes to (§8.4). It says nothing of a build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    AppliesCleanly,
    DoesNotApply(Refusal),
}

impl Verdict {
    /// The proposal's words for it, normative in §8.4.
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::AppliesCleanly => "drafted and applies cleanly, not built",
            Verdict::DoesNotApply(_) => "drafted, does not apply",
        }
    }
}

impl std::fmt::Display for Verdict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why a diff does not apply, and the line of the diff it was found at (from
/// 1). It never repeats that line: it is a model's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refusal {
    pub line: usize,
    pub why: Why,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "line {} of the diff: {}", self.line, self.why)
    }
}

impl std::error::Error for Refusal {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// The diff, or a file it changes, is past a bound.
    TooLarge,
    /// A line that belongs to no file of a unified diff, or no diff at all.
    NotADiff,
    /// The text ends inside a file's part.
    Cut,
    /// A path that is absolute, climbs, enters `.git`, lacks git's `a/` or
    /// `b/`, or is not printable ASCII without a space, as the tree's are.
    Path,
    /// Two parts for one path, or for a file and a path below it.
    Twice,
    /// A mode change, or a mode that is not a plain file's: a symlink, a
    /// submodule.
    Mode,
    Rename,
    Binary,
    /// A file's header lines that contradict each other.
    Header,
    /// A hunk whose header does not count the lines that follow it.
    Hunk,
    /// A hunk without an added or a deleted line.
    NoChange,
    /// The tree has no such file.
    Missing,
    /// A new file the tree has already.
    Exists,
    /// A symlink, a directory or another thing on the path in the tree, or a
    /// file that is not text.
    NotAFile,
    /// The tree's file does not hold the lines the diff changes.
    Conflict,
    /// It holds them more than once, and not where the hunk's header says.
    Ambiguous,
}

impl std::fmt::Display for Why {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Why::TooLarge => "the diff or a file it changes is too large to check",
            Why::NotADiff => "not a line of a unified diff",
            Why::Cut => "it ends before a hunk",
            Why::Path => "not a path of the source tree",
            Why::Twice => "a path the diff names already",
            Why::Mode => "a mode change, a symlink or a submodule",
            Why::Rename => "a rename or a copy",
            Why::Binary => "a binary patch",
            Why::Header => "a file header that contradicts itself",
            Why::Hunk => "a hunk that does not count its own lines",
            Why::NoChange => "a hunk that changes nothing",
            Why::Missing => "the source tree has no such file",
            Why::Exists => "a new file the source tree has already",
            Why::NotAFile => "not a text file in the source tree",
            Why::Conflict => "the source tree does not hold the lines this changes",
            Why::Ambiguous => "the source tree holds the lines this changes more than once",
        })
    }
}

/// Whether `diff` applies to the source tree unpacked at `tree`, and the text
/// this is true of. That text is the draft to keep and export: git refuses a
/// trimmed one, and a collected one is trimmed ([`whole`]). An error means the
/// tree could not be read: the task failed and there is no verdict. It blocks on
/// the files it reads, one at a time.
pub fn judge<'a>(diff: &'a str, tree: &Path) -> io::Result<(Verdict, Cow<'a, str>)> {
    if !fs::symlink_metadata(tree)?.is_dir() {
        return Err(io::Error::new(
            ErrorKind::NotADirectory,
            "the source tree is not a directory",
        ));
    }
    let text = whole(diff);
    match check(&text, tree) {
        Ok(()) => Ok((Verdict::AppliesCleanly, text)),
        Err(Stop::Refused(refusal)) => Ok((Verdict::DoesNotApply(refusal), text)),
        Err(Stop::Tree(e)) => Err(e),
    }
}

enum Stop {
    Refused(Refusal),
    Tree(io::Error),
}

impl From<Refusal> for Stop {
    fn from(refusal: Refusal) -> Self {
        Stop::Refused(refusal)
    }
}

impl From<io::Error> for Stop {
    fn from(e: io::Error) -> Self {
        Stop::Tree(e)
    }
}

/// `text` is a [`whole`] one.
fn check(text: &str, tree: &Path) -> Result<(), Stop> {
    if text.len() > MAX_DIFF {
        return Err(at(1, Why::TooLarge).into());
    }
    if let Some(nul) = text.find('\0') {
        let line = 1 + text[..nul].matches('\n').count();
        return Err(at(line, Why::Binary).into());
    }
    // Each path comes once, so the files are independent: one is in memory at
    // a time.
    for section in sections(text)? {
        let base = match (section.op, base(tree, section.path)?) {
            (Op::Create, Base::Absent) => String::new(),
            (Op::Create, _) => return Err(at(section.line, Why::Exists).into()),
            (_, Base::Text(text)) => text,
            (_, Base::Absent) => return Err(at(section.line, Why::Missing).into()),
            (_, Base::Not(why)) => return Err(at(section.line, why).into()),
        };
        section.apply(&base).map_err(|why| at(section.line, why))?;
    }
    Ok(())
}

fn at(line: usize, why: Why) -> Refusal {
    Refusal { line, why }
}

// ------------------------------------------------------------------ the diff

/// The diff with the end a trim took from it. A last line without its newline
/// is a trimmed text, not a file without one: that is what the marker says.
/// The lines a trim takes whole are blank context, so those its last hunk
/// still counts are put back, and the tree says whether it holds them.
fn whole(diff: &str) -> Cow<'_, str> {
    let mut text = Cow::Borrowed(diff);
    if diff.len() <= MAX_DIFF && !diff.ends_with('\n') {
        let text = text.to_mut();
        text.push('\n');
        for _ in 0..short(text).unwrap_or(0) {
            text.push_str(" \n");
        }
    }
    text
}

/// How many context lines the last hunk lacks, if it lacks nothing else.
fn short(text: &str) -> Option<usize> {
    let (_, hunk) = text.rsplit_once("\n@@ ")?;
    let (header, body) = hunk.split_once('\n')?;
    let (mut old, mut new) = hunk_counts(header)?;
    for line in body.split_terminator('\n') {
        let (o, n) = line_counts(line)?;
        (old, new) = (old.checked_sub(o)?, new.checked_sub(n)?);
    }
    (old == new && old <= MAX_LINES).then_some(old)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Create,
    Modify,
    Delete,
}

/// One file's part of the diff.
struct Section<'a> {
    op: Op,
    /// In the tree, without git's `a/` or `b/`.
    path: &'a str,
    /// Its `--- ` line, by number.
    line: usize,
    /// From that line to the end of its last hunk: all that `diffy` parses.
    text: &'a str,
}

/// The diff's lines, without their newlines.
struct Lines<'a> {
    text: &'a str,
    /// The byte the next line starts at, and its number.
    at: usize,
    no: usize,
}

impl<'a> Lines<'a> {
    fn peek(&self) -> Option<&'a str> {
        let rest = &self.text[self.at..];
        rest.split_once('\n').map(|(line, _)| line)
    }

    fn skip(&mut self) {
        if let Some(line) = self.peek() {
            self.at += line.len() + 1;
            self.no += 1;
        }
    }

    fn refuse<T>(&self, why: Why) -> Result<T, Refusal> {
        Err(at(self.no, why))
    }

    /// The next line has no place where it stands: says what it is.
    fn misplaced<T>(&self) -> Result<T, Refusal> {
        let Some(line) = self.peek() else {
            return Err(at(self.no - 1, Why::Cut));
        };
        let is = |heads: &[&str]| heads.iter().any(|h| line.starts_with(h));
        self.refuse(if is(&["old mode ", "new mode "]) {
            Why::Mode
        } else if is(&["rename ", "copy ", "similarity ", "dissimilarity "]) {
            Why::Rename
        } else if is(&["Binary files ", "GIT binary patch"]) {
            Why::Binary
        } else {
            Why::NotADiff
        })
    }
}

/// The diff's files, each part checked and complete. Blank lines may stand
/// between two parts, and nothing else.
fn sections(text: &str) -> Result<Vec<Section<'_>>, Refusal> {
    let mut lines = Lines { text, at: 0, no: 1 };
    let mut found: Vec<Section<'_>> = Vec::new();
    let (mut hunks, mut body) = (0, 0);
    loop {
        while lines.peek() == Some("") {
            lines.skip();
        }
        if lines.peek().is_none() {
            break;
        }
        if found.len() == MAX_FILES {
            return lines.refuse(Why::TooLarge);
        }
        let section = section(&mut lines, &mut hunks, &mut body)?;
        let below = |a: &str, b: &str| a.strip_prefix(b).is_some_and(|r| r.starts_with('/'));
        if found.iter().any(|s| {
            s.path == section.path || below(s.path, section.path) || below(section.path, s.path)
        }) {
            return Err(at(section.line, Why::Twice));
        }
        found.push(section);
    }
    if found.is_empty() {
        return Err(at(1, Why::NotADiff));
    }
    Ok(found)
}

/// One file: git's header lines or none, `--- `, `+++ ` and the hunks.
fn section<'a>(
    lines: &mut Lines<'a>,
    hunks: &mut usize,
    body: &mut usize,
) -> Result<Section<'a>, Refusal> {
    let git = git_header(lines)?;
    let (line, start) = (lines.no, lines.at);
    let old = file_name(lines, "--- ", "a/")?;
    let new = file_name(lines, "+++ ", "b/")?;
    let (op, path) = match (old, new) {
        (None, Some(path)) => (Op::Create, path),
        (Some(path), None) => (Op::Delete, path),
        (Some(old), Some(new)) if old == new => (Op::Modify, new),
        (Some(_), Some(_)) => return Err(at(line, Why::Rename)),
        (None, None) => return Err(at(line, Why::Path)),
    };
    if let Some(git) = git {
        // git takes a file for new or deleted from its mode line alone.
        if git.op != op
            || git.names.split_once(' ') != Some((&format!("a/{path}"), &format!("b/{path}")))
        {
            return Err(at(line, Why::Header));
        }
    }

    let (first, mut old_lines, mut new_lines) = (*hunks, 0, 0);
    while let Some(header) = lines.peek().and_then(|l| l.strip_prefix("@@ ")) {
        if *hunks == MAX_HUNKS {
            return lines.refuse(Why::TooLarge);
        }
        *hunks += 1;
        let Some((old, new)) = hunk_counts(header) else {
            return lines.refuse(Why::Hunk);
        };
        hunk_body(lines, old, new, body)?;
        old_lines += old;
        new_lines += new;
    }
    // A new file has no old lines and a deleted one none left: one hunk each.
    let whole = match op {
        Op::Modify => true,
        Op::Create => old_lines == 0 && *hunks == first + 1,
        Op::Delete => new_lines == 0 && *hunks == first + 1,
    };
    if *hunks == first {
        return lines.misplaced();
    }
    if !whole {
        return Err(at(line, Why::Header));
    }
    Ok(Section {
        op,
        path,
        line,
        text: &lines.text[start..lines.at],
    })
}

struct GitHeader<'a> {
    /// What follows `diff --git `.
    names: &'a str,
    op: Op,
}

/// `diff --git` and the lines git writes under it for a plain text file.
fn git_header<'a>(lines: &mut Lines<'a>) -> Result<Option<GitHeader<'a>>, Refusal> {
    let Some(names) = lines.peek().and_then(|l| l.strip_prefix("diff --git ")) else {
        return Ok(None);
    };
    lines.skip();
    let mut op = Op::Modify;
    while let Some(line) = lines.peek() {
        let (says, mode) = if let Some(mode) = line.strip_prefix("new file mode ") {
            (Op::Create, Some(mode))
        } else if let Some(mode) = line.strip_prefix("deleted file mode ") {
            (Op::Delete, Some(mode))
        } else if let Some(index) = line.strip_prefix("index ") {
            (op, index.split_once(' ').map(|(_, mode)| mode))
        } else {
            break;
        };
        if mode.is_some_and(|m| m != "100644" && m != "100755") {
            return lines.refuse(Why::Mode);
        }
        if op != Op::Modify && op != says {
            return lines.refuse(Why::Header);
        }
        op = says;
        lines.skip();
    }
    Ok(Some(GitHeader { names, op }))
}

/// The path of a `--- ` or `+++ ` line, or `None` for `/dev/null`. What
/// follows a tab is a time, and git reads the epoch as `/dev/null`.
fn file_name<'a>(
    lines: &mut Lines<'a>,
    head: &str,
    side: &str,
) -> Result<Option<&'a str>, Refusal> {
    let Some(rest) = lines.peek().and_then(|l| l.strip_prefix(head)) else {
        return lines.misplaced();
    };
    let (name, time) = rest.split_once('\t').unwrap_or((rest, ""));
    let path = match name {
        "/dev/null" => None,
        _ if time.contains("1970-01-01") || time.contains("1969-12-31") => {
            return lines.refuse(Why::Header)
        }
        _ => match name.strip_prefix(side).filter(|p| path_ok(p)) {
            Some(path) => Some(path),
            None => return lines.refuse(Why::Path),
        },
    };
    lines.skip();
    Ok(path)
}

/// A path that stays in the tree: relative, no `.` or `..`, nothing in a
/// `.git` (`git~1` and `.git.` are one on Windows, and git refuses them
/// everywhere), and no byte that reads differently to a human, `diffy` and git.
fn path_ok(path: &str) -> bool {
    path.len() <= MAX_PATH
        && path
            .bytes()
            .all(|b| b.is_ascii_graphic() && !b"\"\\~:".contains(&b))
        && path
            .split('/')
            .all(|c| !c.is_empty() && !c.ends_with('.') && !c.eq_ignore_ascii_case(".git"))
}

/// The two counts of `-start[,count] +start[,count] @@`, what follows a hunk's
/// `@@ `.
fn hunk_counts(header: &str) -> Option<(usize, usize)> {
    let (ranges, _) = header.strip_prefix('-')?.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let number = |s: &str| {
        let plain = s.len() <= MAX_DIGITS && s.bytes().all(|b| b.is_ascii_digit());
        plain.then(|| s.parse().ok()).flatten()
    };
    let count = |range: &str| match range.split_once(',') {
        Some((start, count)) => number(start).and(number(count)),
        None => number(range).map(|_: usize| 1),
    };
    Some((count(old)?, count(new)?))
}

/// What a line of a hunk counts for in the old file and in the new one.
fn line_counts(line: &str) -> Option<(usize, usize)> {
    match line.as_bytes().first() {
        // git writes an empty context line with its space or without it.
        None | Some(b' ') => Some((1, 1)),
        Some(b'-') => Some((1, 0)),
        Some(b'+') => Some((0, 1)),
        _ => (line == NO_NEWLINE).then_some((0, 0)),
    }
}

/// A hunk's header and exactly the lines it counts.
fn hunk_body(
    lines: &mut Lines<'_>,
    mut old: usize,
    mut new: usize,
    body: &mut usize,
) -> Result<(), Refusal> {
    let header = lines.no;
    lines.skip();
    let mut changed = false;
    while old > 0 || new > 0 {
        let Some((o, n)) = lines.peek().and_then(line_counts) else {
            return Err(at(header, Why::Hunk));
        };
        if o > old || n > new {
            return Err(at(header, Why::Hunk));
        }
        (old, new) = (old - o, new - n);
        changed |= o != n;
        *body += 1;
        if *body > MAX_LINES {
            return lines.refuse(Why::TooLarge);
        }
        lines.skip();
    }
    if lines.peek() == Some(NO_NEWLINE) {
        lines.skip();
    }
    if !changed {
        return Err(at(header, Why::NoChange));
    }
    Ok(())
}

// ------------------------------------------------------------------ the tree

/// What the tree holds at a path.
enum Base {
    Text(String),
    Absent,
    Not(Why),
}

/// The file at `path` in memory. No symlink is followed on the way, and its
/// size is checked before it is read.
fn base(tree: &Path, path: &str) -> io::Result<Base> {
    let mut file = tree.to_path_buf();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        file.push(part);
        let meta = match fs::symlink_metadata(&file) {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Base::Absent),
            Err(e) => return Err(e),
        };
        let plain = match parts.peek() {
            Some(_) => meta.is_dir(),
            None => meta.is_file(),
        };
        if !plain {
            return Ok(Base::Not(Why::NotAFile));
        }
    }
    let mut bytes = Vec::new();
    File::open(&file)?
        .take(MAX_FILE as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_FILE || bytes.iter().filter(|b| **b == b'\n').count() >= MAX_FILE_LINES {
        return Ok(Base::Not(Why::TooLarge));
    }
    Ok(match String::from_utf8(bytes) {
        Ok(text) if !text.contains('\0') => Base::Text(text),
        _ => Base::Not(Why::NotAFile),
    })
}

impl Section<'_> {
    /// Applies this part to a copy of its file, `base`, and drops the result.
    fn apply(&self, base: &str) -> Result<(), Why> {
        let patch = Patch::from_str(self.text).map_err(|_| Why::Hunk)?;
        let lines: Vec<&str> = base.split_inclusive('\n').collect();
        let (mut free, mut shift) = (0, 0);
        let mut placed = String::with_capacity(base.len() + self.text.len());
        for hunk in patch.hunks() {
            let (old, new) = (hunk.old_range().len(), hunk.new_range().len());
            let at = place(hunk, &lines, free, shift)?;
            placed.extend(lines[free..at].iter().copied());
            placed.extend(hunk.lines().iter().filter_map(|line| match line {
                Line::Context(text) | Line::Insert(text) => Some(*text),
                Line::Delete(_) => None,
            }));
            free = at + old;
            shift += new as isize - old as isize;
        }
        placed.extend(lines[free..].iter().copied());
        let after = diffy::apply(base, &patch).map_err(|_| Why::Conflict)?;
        // Of two places, `diffy` took the one git does not.
        if after != placed {
            return Err(Why::Ambiguous);
        }
        // A deleted file's hunk holds all of it.
        if self.op == Op::Delete && !after.is_empty() {
            return Err(Why::Conflict);
        }
        Ok(())
    }
}

/// The line of the file, from 0, that git puts the hunk at, if it takes it.
/// `free` is the first line past the hunk before it, and `shift` what the hunks
/// before it add. `diffy` looks for a hunk's lines anywhere, and puts one
/// without old lines at any place. git (`apply.c`) wants a hunk of line 1 at
/// the top of the file and one that ends in a change at its end, and moves one
/// without old lines to the end unasked. Both look for any other hunk around
/// the line its header says, each in its own order: so it is at that line, or
/// at the only place that holds it. Neither looks in what an earlier hunk wrote.
fn place(hunk: &Hunk<'_, str>, file: &[&str], free: usize, shift: isize) -> Result<usize, Why> {
    let old: Vec<&str> = hunk
        .lines()
        .iter()
        .filter_map(|line| match line {
            Line::Context(text) | Line::Delete(text) => Some(*text),
            Line::Insert(_) => None,
        })
        .collect();
    if old.is_empty() {
        return if file.is_empty() {
            Ok(0)
        } else {
            Err(Why::Conflict)
        };
    }
    let last = file.len().checked_sub(old.len()).ok_or(Why::Conflict)?;
    let holds = |at: usize| at <= last && file[at..].starts_with(&old);

    let (start, new_start) = (hunk.old_range().start(), hunk.new_range().start());
    let ends = !matches!(hunk.lines().last(), Some(Line::Context(_)));
    let at = if start <= 1 {
        0
    } else if ends {
        last
    } else if start as isize + shift == new_start as isize && holds(start - 1) {
        start - 1
    } else {
        let mut places = (0..=last).filter(|&at| holds(at));
        match (places.next(), places.next()) {
            (Some(_), Some(_)) => return Err(Why::Ambiguous),
            (at, _) => at.ok_or(Why::Conflict)?,
        }
    };
    if at < free || !holds(at) || (ends && at != last) {
        return Err(Why::Conflict);
    }
    Ok(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIB: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n";
    const MAIN: &str = "fn main() {\n    run();\n}\n\n// the end, without a newline";

    /// A pinned tree of a few files.
    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src/deep")).unwrap();
        fs::write(root.join("src/lib.rs"), LIB).unwrap();
        fs::write(root.join("src/main.rs"), MAIN).unwrap();
        fs::write(root.join("src/deep/old.rs"), "gone\nsoon\n").unwrap();
        fs::write(root.join("empty"), "").unwrap();
        fs::write(root.join("blob"), [0xff, 0xfe, b'\n']).unwrap();
        dir
    }

    /// Every path of the tree with its bytes.
    fn listing(dir: &Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
        let mut all = Vec::new();
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                all.push((path.clone(), Vec::new()));
                all.extend(listing(&path));
            } else {
                let bytes = fs::read(&path).unwrap();
                all.push((path, bytes));
            }
        }
        all.sort();
        all
    }

    fn verdict_of(diff: &str, tree: &Path) -> Verdict {
        judge(diff, tree).unwrap().0
    }

    fn refused(diff: &str, tree: &Path) -> Refusal {
        match verdict_of(diff, tree) {
            Verdict::DoesNotApply(refusal) => refusal,
            Verdict::AppliesCleanly => panic!("applies:\n{diff}"),
        }
    }

    /// `diff --git`, the lines of `extra`, `--- ` and `+++ ` for one path.
    fn head(path: &str, extra: &str) -> String {
        format!("diff --git a/{path} b/{path}\n{extra}--- a/{path}\n+++ b/{path}\n")
    }

    /// A change of line 4 of `src/lib.rs`, three lines around it.
    const HUNK: &str = "@@ -1,7 +1,7 @@\n one\n two\n three\n-four\n+FOUR\n five\n six\n seven\n";

    /// As git writes it: a change moved by two lines, a new file, a deleted
    /// one, and a last line without its newline.
    fn clean() -> String {
        [
            head("src/lib.rs", "index 1111111..2222222 100644\n").as_str(),
            "@@ -1,3 +1,4 @@ fn first()\n one\n+one and a half\n two\n three\n",
            "@@ -5,4 +6,3 @@\n seven\n-eight\n nine\n ten\n",
            "diff --git a/src/new.sh b/src/new.sh\nnew file mode 100755\nindex 0000000..3333333\n",
            "--- /dev/null\n+++ b/src/new.sh\n@@ -0,0 +1,2 @@\n+#!/bin/sh\n+true\n",
            "diff --git a/src/deep/old.rs b/src/deep/old.rs\ndeleted file mode 100644\n",
            "--- a/src/deep/old.rs\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-gone\n-soon\n",
            "--- a/src/main.rs\t2026-01-01 00:00:00\n+++ b/src/main.rs\n@@ -3,3 +3,3 @@\n }\n\n",
            "-// the end, without a newline\n\\ No newline at end of file\n+// the end\n",
        ]
        .concat()
    }

    /// G24 (3): the two verdicts, in §8.4's words, and nothing of the tree
    /// touched by either.
    #[test]
    fn a_clean_diff_applies_and_a_conflicting_one_does_not() {
        let dir = tree();
        let before = listing(dir.path());

        let verdict = verdict_of(&clean(), dir.path());
        assert_eq!(verdict, Verdict::AppliesCleanly);
        assert_eq!(
            verdict.to_string(),
            "drafted and applies cleanly, not built"
        );

        let conflicting = clean().replace("-eight\n", "-another eight\n");
        let verdict = verdict_of(&conflicting, dir.path());
        assert_eq!(verdict.to_string(), "drafted, does not apply");
        assert_eq!(
            verdict,
            Verdict::DoesNotApply(Refusal {
                line: 3,
                why: Why::Conflict
            })
        );

        assert_eq!(listing(dir.path()), before);
    }

    #[test]
    fn a_trimmed_text_is_the_same_diff() {
        let dir = tree();
        let gap = "fn a() {\n    run();\n}\n\n\nfn b() {}\n";
        fs::write(dir.path().join("gap"), gap).unwrap();
        let lib = head("src/lib.rs", "") + HUNK;
        let gap = |ranges: &str, blank: &str| {
            head("gap", "") + &format!("@@ {ranges} @@\n-    run();\n+    go();\n }}\n{blank}")
        };
        let blank = gap("-2,4 +2,4", " \n \n");
        for diff in [
            &lib,
            &gap("-2,3 +2,3", " \n"),
            &blank,
            &(lib.clone() + &blank),
        ] {
            // What is kept is what was judged, and git takes no other.
            for text in [diff, diff.trim_end()] {
                let judged = judge(text, dir.path()).unwrap();
                assert_eq!(judged, (Verdict::AppliesCleanly, diff.into()), "{text}");
            }
        }
        let spaced = format!("\n{lib}\n\n");
        assert_eq!(verdict_of(&spaced, dir.path()), Verdict::AppliesCleanly);

        // A trim takes the last newline first: this one lacks its lines.
        let cut = gap("-2,4 +2,4", "");
        assert_eq!(refused(&cut, dir.path()), at(4, Why::Hunk));
        // Lines that were not blank, and a count that is no trim's.
        let other = gap("-2,5 +2,5", "");
        assert_eq!(refused(other.trim_end(), dir.path()), at(2, Why::Conflict));
        for (ranges, line, why) in [
            ("-2,4 +2,3", 4, Why::Hunk),
            ("-2,1 +2,1", 7, Why::NotADiff),
            ("-2,9999999 +2,9999999", 4, Why::Hunk),
        ] {
            let diff = gap(ranges, "");
            let judged = judge(diff.trim_end(), dir.path()).unwrap();
            let refused = Verdict::DoesNotApply(at(line, why));
            assert_eq!(judged, (refused, diff.as_str().into()), "{ranges}");
        }
    }

    /// No hostile form is passed over: each is refused by its own reason, at
    /// its own line, before the tree is asked for the path.
    #[test]
    fn a_diff_of_another_form_is_refused() {
        let dir = tree();
        let lib = head("src/lib.rs", "");
        let git = "diff --git a/src/lib.rs b/src/lib.rs\n";
        let names = "--- a/src/lib.rs\n+++ b/src/lib.rs\n";
        let new = "@@ -0,0 +1 @@\n+x\n";
        let cases: Vec<(String, usize, Why)> = vec![
            (String::new(), 1, Why::NotADiff),
            ("I could not find it.".into(), 1, Why::NotADiff),
            (format!("Here is the fix:\n{lib}{HUNK}"), 1, Why::NotADiff),
            (format!("```diff\n{lib}{HUNK}```\n"), 1, Why::NotADiff),
            // A part of it would be lost.
            (format!("{lib}{HUNK}And also:\n"), 13, Why::NotADiff),
            (format!("{lib}{HUNK}+more\n"), 13, Why::NotADiff),
            (format!("{lib}{HUNK}\n{HUNK}"), 14, Why::NotADiff),
            (lib.clone(), 3, Why::Cut),
            (git.into(), 1, Why::Cut),
            (HUNK.into(), 1, Why::NotADiff),
            // Another thing than a text file's lines.
            (format!("{lib}{HUNK}\0"), 13, Why::Binary),
            (
                format!("{git}Binary files a/src/lib.rs and b/src/lib.rs differ\n"),
                2,
                Why::Binary,
            ),
            (
                format!("{git}GIT binary patch\nliteral 1\nIcmZPo000\n"),
                2,
                Why::Binary,
            ),
            (
                format!("{git}old mode 100644\nnew mode 100755\n"),
                2,
                Why::Mode,
            ),
            (
                format!("{git}new mode 100755\n{names}{HUNK}"),
                2,
                Why::Mode,
            ),
            (
                format!("{git}index 1..2 120000\n{names}{HUNK}"),
                2,
                Why::Mode,
            ),
            (
                format!("diff --git a/l b/l\nnew file mode 120000\n--- /dev/null\n+++ b/l\n{new}"),
                2,
                Why::Mode,
            ),
            (
                format!("diff --git a/l b/l\nnew file mode 160000\n--- /dev/null\n+++ b/l\n{new}"),
                2,
                Why::Mode,
            ),
            (
                "diff --git a/src/lib.rs b/src/l.rs\nsimilarity index 100%\nrename from src/lib.rs\nrename to src/l.rs\n".into(),
                2,
                Why::Rename,
            ),
            (
                format!("--- a/src/lib.rs\n+++ b/src/main.rs\n{HUNK}"),
                1,
                Why::Rename,
            ),
            // Headers that say two things.
            (
                format!("diff --git a/src/main.rs b/src/main.rs\n{names}{HUNK}"),
                2,
                Why::Header,
            ),
            (
                format!("{git}new file mode 100644\n{names}{HUNK}"),
                3,
                Why::Header,
            ),
            (
                format!("diff --git a/n b/n\n--- /dev/null\n+++ b/n\n{new}"),
                2,
                Why::Header,
            ),
            (
                "--- /dev/null\n+++ b/n\n@@ -1 +1,2 @@\n one\n+x\n".into(),
                1,
                Why::Header,
            ),
            (
                format!("--- /dev/null\n+++ b/n\n{new}@@ -0,0 +2 @@\n+y\n"),
                1,
                Why::Header,
            ),
            (
                "--- a/src/deep/old.rs\n+++ /dev/null\n@@ -1,2 +1 @@\n-gone\n soon\n".into(),
                1,
                Why::Header,
            ),
            (
                "diff --git a/src/deep/old.rs b/src/deep/old.rs\nnew file mode 100644\ndeleted file mode 100644\n--- a/src/deep/old.rs\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-gone\n-soon\n".into(),
                3,
                Why::Header,
            ),
            // To git the epoch is no file.
            (
                format!("--- a/src/lib.rs\t1970-01-01 00:00:00 +0000\n+++ b/src/lib.rs\n{HUNK}"),
                1,
                Why::Header,
            ),
            (
                format!("--- a/src/lib.rs\n+++ b/src/lib.rs\t1969-12-31 19:00:00 -0500\n{HUNK}"),
                2,
                Why::Header,
            ),
            // One path, one part.
            (format!("{lib}{HUNK}{lib}{HUNK}"), 14, Why::Twice),
            (
                format!("--- /dev/null\n+++ b/n\n{new}--- /dev/null\n+++ b/n/x\n{new}"),
                5,
                Why::Twice,
            ),
            // What the tree holds.
            (
                format!("--- a/src/none.rs\n+++ b/src/none.rs\n{HUNK}"),
                1,
                Why::Missing,
            ),
            (
                format!("--- /dev/null\n+++ b/src/lib.rs\n{new}"),
                1,
                Why::Exists,
            ),
            (format!("--- /dev/null\n+++ b/src\n{new}"), 1, Why::Exists),
            (
                format!("--- /dev/null\n+++ b/src/lib.rs/x\n{new}"),
                1,
                Why::Exists,
            ),
            (format!("--- a/src\n+++ b/src\n{HUNK}"), 1, Why::NotAFile),
            (format!("--- a/blob\n+++ b/blob\n{HUNK}"), 1, Why::NotAFile),
            (
                "--- a/src/deep/old.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-gone\n".into(),
                1,
                Why::Conflict,
            ),
        ];
        for (diff, line, why) in cases {
            assert_eq!(refused(&diff, dir.path()), Refusal { line, why }, "{diff}");
        }
    }

    #[test]
    fn a_hunk_holds_exactly_the_lines_it_counts() {
        let dir = tree();
        let bad = |hunk: &str, line: usize, why: Why| {
            let diff = head("src/lib.rs", "") + hunk;
            assert_eq!(refused(&diff, dir.path()), Refusal { line, why }, "{hunk}");
        };
        for header in [
            "@@ -1,8 +1,7 @@",
            "@@ -1,7 +1,8 @@",
            "@@ -1,9 +1,9 @@",
            "@@ -1,7 +1,6 @@",
            "@@ -1,99999999 +1,7 @@",
            "@@ -18446744073709551615,7 +1,7 @@",
            "@@ -1,7 +18446744073709551616,7 @@",
            "@@ -+1,7 +1,7 @@",
            "@@ --1,7 +1,7 @@",
            "@@ -1,-7 +1,7 @@",
            "@@ -,7 +1,7 @@",
            "@@ -1,7 1,7 @@",
            "@@ -1,7 +1,7",
            "@@ @@",
            "@@ ",
        ] {
            bad(&HUNK.replace("@@ -1,7 +1,7 @@", header), 4, Why::Hunk);
        }
        bad(
            "@@ -1,2 +1,2 @@\n one\n@@ -2 +2 @@\n-two\n+TWO\n",
            4,
            Why::Hunk,
        );
        bad("@@ -1,2 +1,2 @@\n one\n\ttwo\n", 4, Why::Hunk);
        bad("@@ -1,2 +1,2 @@\n one\n two\n", 4, Why::NoChange);
        bad("@@ -1,0 +1,0 @@\n", 4, Why::NoChange);
        // The marker follows a line, once.
        bad(
            "@@ -1 +1 @@\n\\ No newline at end of file\n-one\n+ONE\n",
            2,
            Why::Hunk,
        );
        bad(
            "@@ -10 +10 @@\n-ten\n+TEN\n\\ No newline at end of file\n\\ No newline at end of file\n",
            8,
            Why::NotADiff,
        );
    }

    /// §8.3: a path is the tree's or it is refused, whatever the tree holds.
    #[test]
    fn a_path_stays_in_the_tree() {
        let dir = tree();
        let outside = dir.path().parent().unwrap().join("111-agent-patch-outside");
        assert!(!outside.exists());
        let long = "x".repeat(MAX_PATH + 1);
        for path in [
            "../111-agent-patch-outside",
            "src/../../x",
            "src/..",
            "./src/lib.rs",
            "src//lib.rs",
            "/etc/passwd",
            "src/",
            "",
            ".git/config",
            "src/.GIT/hooks/pre-commit",
            "src/.git./config",
            "GIT~1/config",
            ".git:x/config",
            "src\\lib.rs",
            "src/a b",
            "src/lib.rs\r",
            "src/l\u{202e}sr.bil",
            "src/\u{1b}[2J",
            "\"src/lib.rs\"",
            &long,
        ] {
            for diff in [
                format!("--- a/{path}\n+++ b/{path}\n{HUNK}"),
                format!("--- a/{path}\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n"),
            ] {
                assert_eq!(refused(&diff, dir.path()), at(1, Why::Path), "{path:?}");
            }
            let diff = format!("--- /dev/null\n+++ b/{path}\n@@ -0,0 +1 @@\n+x\n");
            assert_eq!(refused(&diff, dir.path()), at(2, Why::Path), "{path:?}");
        }
        for name in ["src/lib.rs", "/etc/passwd", "/dev/nul", "b/src/lib.rs"] {
            let diff = format!("--- {name}\n+++ {name}\n{HUNK}");
            assert_eq!(refused(&diff, dir.path()), at(1, Why::Path), "{name}");
        }
        let nothing = "--- /dev/null\n+++ /dev/null\n@@ -0,0 +1 @@\n+x\n";
        assert_eq!(refused(nothing, dir.path()), at(1, Why::Path));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_in_the_tree_is_not_followed() {
        let dir = tree();
        let other = tree();
        let link = |to: &Path, name: &str| {
            std::os::unix::fs::symlink(to, dir.path().join(name)).unwrap();
        };
        link(&other.path().join("src/lib.rs"), "file");
        link(&other.path().join("src"), "folder");
        link(Path::new("nowhere"), "dangling");
        for path in ["file", "folder/lib.rs", "dangling"] {
            let diff = head(path, "") + HUNK;
            assert_eq!(refused(&diff, dir.path()), at(2, Why::NotAFile), "{path}");
        }
        for path in ["folder/new.rs", "dangling", "dangling/new.rs"] {
            let diff = format!("--- /dev/null\n+++ b/{path}\n@@ -0,0 +1 @@\n+x\n");
            assert_eq!(refused(&diff, dir.path()), at(1, Why::Exists), "{path}");
        }
        // The tree itself: no verdict on another one.
        let linked = other.path().join("linked");
        std::os::unix::fs::symlink(dir.path(), &linked).unwrap();
        let diff = head("src/lib.rs", "") + HUNK;
        for gone in [linked.as_path(), Path::new("/nonexistent/111-agent")] {
            assert!(judge(&diff, gone).is_err(), "{}", gone.display());
        }
    }

    /// Where git and `diffy` differ, `git am` decides (§9 item 1): each of
    /// these `diffy` alone would apply.
    #[test]
    fn a_hunk_git_would_refuse_or_move_does_not_apply() {
        let dir = tree();
        for hunk in [
            // Line 1, found further down.
            "@@ -1,3 +1,3 @@\n three\n-four\n+FOUR\n five\n",
            // Nothing after the change, in the middle of the file.
            "@@ -3,2 +3,2 @@\n three\n-four\n+FOUR\n",
            // No line of the file: git moves it to the end.
            "@@ -4,0 +5 @@\n+x\n",
            "@@ -400,0 +401 @@\n+x\n",
            "@@ -0,0 +1 @@\n+x\n",
        ] {
            let diff = head("src/lib.rs", "") + hunk;
            let patch = Patch::from_str(&diff).unwrap();
            assert!(diffy::apply(LIB, &patch).is_ok(), "{hunk}");
            assert_eq!(refused(&diff, dir.path()), at(2, Why::Conflict), "{hunk}");
        }
        for (path, hunk) in [
            ("src/lib.rs", "@@ -9,2 +9,2 @@\n nine\n-ten\n+TEN\n"),
            ("src/lib.rs", "@@ -1,2 +1,2 @@\n-one\n+ONE\n two\n"),
            ("src/deep/old.rs", "@@ -1,2 +1 @@\n-gone\n-soon\n+here\n"),
            ("empty", "@@ -0,0 +1 @@\n+x\n"),
        ] {
            let diff = head(path, "") + hunk;
            let verdict = verdict_of(&diff, dir.path());
            assert_eq!(verdict, Verdict::AppliesCleanly, "{hunk}");
        }
    }

    /// A header that counts its lines wrong is common in a model's diff: the
    /// hunk is taken from the only place that holds it, and from no other.
    #[test]
    fn a_hunk_is_at_its_line_or_at_the_only_place_that_holds_it() {
        let dir = tree();
        let twice = "fn a() {\n    run();\n}\nfn b() {\n    run();\n}\nfn c() {\n    stop();\n}\n";
        fs::write(dir.path().join("twice"), twice).unwrap();
        let run = |ranges: &str| format!("@@ {ranges} @@\n     run();\n+    more();\n }}\n");
        let stop =
            |ranges: &str| format!("@@ {ranges} @@\n fn c() {{\n-    stop();\n+    go();\n }}\n");
        for hunks in [
            run("-2,2 +2,3"),
            run("-5,2 +5,3"),
            run("-2,2 +2,3") + &run("-5,2 +6,3"),
            stop("-4,3 +4,3"),
            stop("-90,3 +9,3"),
            // What a hunk wrote is no place for the next, to git as to `diffy`.
            "@@ -1,2 +1,4 @@\n fn a() {\n+    stop();\n+}\n     run();\n".to_string()
                + "@@ -3,2 +5,3 @@\n     stop();\n+    go();\n }\n",
        ] {
            let verdict = verdict_of(&(head("twice", "") + &hunks), dir.path());
            assert_eq!(verdict, Verdict::AppliesCleanly, "{hunks}");
        }
        for (hunks, why) in [
            (run("-4,2 +4,3"), Why::Ambiguous),
            (run("-90,2 +90,3"), Why::Ambiguous),
            // One line more than the hunk before it adds.
            (run("-2,2 +2,3") + &run("-5,2 +7,3"), Why::Ambiguous),
            // The second is above the first.
            (stop("-2,3 +2,3") + &run("-5,2 +5,3"), Why::Conflict),
        ] {
            let diff = head("twice", "") + &hunks;
            let patch = Patch::from_str(&diff).unwrap();
            assert!(diffy::apply(twice, &patch).is_ok(), "{hunks}");
            assert_eq!(refused(&diff, dir.path()), at(2, why), "{hunks}");
        }

        // git goes by the first number for the top and the end of the file,
        // and `diffy` by the second one.
        let again = "x\ny\nz\nx\ny\nz\n";
        fs::write(dir.path().join("again"), again).unwrap();
        for (hunk, diffys, gits) in [
            ("@@ -1,2 +4,3 @@\n x\n+n\n y\n", 4, 1),
            ("@@ -5,2 +2,2 @@\n y\n-z\n+n\n", 2, 5),
        ] {
            let diff = head("again", "") + hunk;
            let after = diffy::apply(again, &Patch::from_str(&diff).unwrap()).unwrap();
            assert_eq!(after.lines().position(|l| l == "n"), Some(diffys), "{hunk}");
            assert_eq!(refused(&diff, dir.path()), at(2, Why::Ambiguous), "{hunk}");
            let agreed = diff.replace(&format!("+{diffys},"), &format!("+{gits},"));
            assert_eq!(verdict_of(&agreed, dir.path()), Verdict::AppliesCleanly);
        }
    }

    /// Each bound at its last value and one past it.
    #[test]
    fn the_bounds_are_checked_before_the_tree_is_read() {
        let dir = tree();
        let new = |n: usize| format!("--- /dev/null\n+++ b/new/{n}\n@@ -0,0 +1 @@\n+x\n");
        let files = |n: usize| (0..n).map(new).collect::<String>();
        let lines = |n: usize| {
            let head = format!("--- /dev/null\n+++ b/new\n@@ -0,0 +1,{n} @@\n");
            head + &"+\n".repeat(n)
        };
        let bytes = |n: usize| {
            let head = "--- /dev/null\n+++ b/new\n@@ -0,0 +1 @@\n+";
            format!("{head}{}\n", "x".repeat(n - head.len() - 1))
        };
        let far = (0..=MAX_HUNKS).map(|n| format!("line {n}\n\n\n"));
        fs::write(dir.path().join("far"), far.collect::<String>()).unwrap();
        let hunks = |n: usize| {
            let hunk = |i: usize| {
                let at = 3 * i + 1;
                format!("@@ -{at},2 +{at},2 @@\n-line {i}\n+LINE {i}\n\n")
            };
            head("far", "") + &(0..n).map(hunk).collect::<String>()
        };
        for (name, last, past, line) in [
            ("files", files(MAX_FILES), files(MAX_FILES + 1), 257),
            ("lines", lines(MAX_LINES), lines(MAX_LINES + 1), 10_004),
            ("bytes", bytes(MAX_DIFF), bytes(MAX_DIFF + 1), 1),
            ("hunks", hunks(MAX_HUNKS), hunks(MAX_HUNKS + 1), 2052),
        ] {
            let verdict = verdict_of(&last, dir.path());
            assert_eq!(verdict, Verdict::AppliesCleanly, "{name}");
            assert_eq!(
                refused(&past, dir.path()),
                at(line, Why::TooLarge),
                "{name}"
            );
        }

        let diff = head("big", "") + "@@ -1,2 +1,2 @@\n-\n+x\n\n";
        let mut big = "\n".repeat(MAX_FILE_LINES - 1);
        fs::write(dir.path().join("big"), &big).unwrap();
        assert_eq!(verdict_of(&diff, dir.path()), Verdict::AppliesCleanly);
        big.push('\n');
        fs::write(dir.path().join("big"), &big).unwrap();
        assert_eq!(refused(&diff, dir.path()), at(2, Why::TooLarge));
        let mut big = "\n\n".to_string() + &"x".repeat(MAX_FILE - 2);
        fs::write(dir.path().join("big"), &big).unwrap();
        assert_eq!(verdict_of(&diff, dir.path()), Verdict::AppliesCleanly);
        big.push('x');
        fs::write(dir.path().join("big"), &big).unwrap();
        assert_eq!(refused(&diff, dir.path()), at(2, Why::TooLarge));
    }

    /// A refusal says where and why, and nothing of the model's text.
    #[test]
    fn a_refusal_repeats_nothing_of_the_diff() {
        let dir = tree();
        let refusal = refused("--- a/../secret\n+++ b/../secret\n", dir.path());
        assert_eq!(
            refusal.to_string(),
            "line 1 of the diff: not a path of the source tree"
        );
    }

    /// xorshift64: the same diffs at every run.
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n.max(1) as u64) as usize
        }

        fn pick<'a>(&mut self, of: &[&'a str]) -> &'a str {
            of[self.below(of.len())]
        }
    }

    /// One wound to a diff: a number, a line, a character or the tail.
    fn mutate(diff: &str, rng: &mut Rng) -> String {
        const NUMBERS: [&str; 9] = [
            "0",
            "1",
            "2",
            "7",
            "-1",
            "9999999",
            "18446744073709551615",
            "18446744073709551616",
            "",
        ];
        const LINES: [&str; 14] = [
            "\\ No newline at end of file\n",
            "@@ -0,0 +0,0 @@\n",
            "@@ -1 +1 @@\n",
            "@@ -18446744073709551615,0 +18446744073709551615,0 @@\n",
            "--- /dev/null\n",
            "+++ /dev/null\n",
            "--- \"a/\\377\"\n",
            "diff --git a/src/lib.rs b/src/lib.rs\n",
            "GIT binary patch\nliteral 9\nIcmZPo000\n\n",
            "rename from src/lib.rs\nrename to \n",
            "\n",
            " \n",
            "-\n",
            "+\u{fc}\n",
        ];
        let mut lines: Vec<String> = diff.split_inclusive('\n').map(String::from).collect();
        if lines.is_empty() {
            return String::new();
        }
        let n = rng.below(lines.len());
        let char_at = |s: &str, mut i: usize| {
            while !s.is_char_boundary(i) {
                i -= 1;
            }
            i
        };
        match rng.below(9) {
            0 => {
                lines.remove(n);
            }
            1 => lines.insert(n, lines[n].clone()),
            2 => {
                let other = rng.below(lines.len());
                lines.swap(n, other);
            }
            3 | 4 => {
                // A number of a hunk's header.
                let headers: Vec<usize> = (0..lines.len())
                    .filter(|i| lines[*i].starts_with("@@ "))
                    .collect();
                if let Some(&h) = headers.get(rng.below(headers.len())) {
                    let digits: Vec<usize> = lines[h]
                        .char_indices()
                        .filter(|(_, c)| c.is_ascii_digit())
                        .map(|(i, _)| i)
                        .collect();
                    if let Some(&d) = digits.get(rng.below(digits.len())) {
                        lines[h].replace_range(d..=d, rng.pick(&NUMBERS));
                    }
                }
            }
            5 => lines.insert(n, rng.pick(&LINES).to_string()),
            6 => {
                let i = char_at(&lines[n], rng.below(lines[n].len()));
                let first = [" ", "-", "+", "@", "\\", "\r", "\t", "\u{1f512}", "\n", ""];
                lines[n].insert_str(i, rng.pick(&first));
            }
            7 => {
                let i = char_at(&lines[n], rng.below(lines[n].len()));
                let end = i + lines[n][i..].chars().next().map_or(0, char::len_utf8);
                lines[n].replace_range(i..end, "");
            }
            _ => {
                let i = char_at(&lines[n], rng.below(lines[n].len()));
                lines[n].truncate(i);
                lines.truncate(n + 1);
            }
        }
        lines.concat()
    }

    /// A few thousand broken diffs: neither this module nor `diffy`, asked
    /// without the checks above, panics on one, and a diff that is said to
    /// apply does so in `diffy` as a whole.
    #[test]
    fn no_malformed_diff_panics() {
        let dir = tree();
        let before = listing(dir.path());
        let seeds = [clean(), head("src/lib.rs", "") + HUNK];
        let mut rng = Rng(0x0111_0111_0111_0111);
        let (mut applied, mut reasons) = (0, std::collections::BTreeSet::new());
        let (mut parsed, mut placed) = (0, 0);
        for case in 0..6000 {
            let mut diff = seeds[case % seeds.len()].clone();
            for _ in 0..=rng.below(3) {
                diff = mutate(&diff, &mut rng);
            }
            let run = std::panic::catch_unwind(|| {
                let verdict = verdict_of(&diff, dir.path());
                let mut alone = (0, 0);
                // Every place a file's part may start at, right or wrong.
                for (i, _) in diff.match_indices("--- ") {
                    if let Ok(patch) = Patch::from_str(&diff[i..]) {
                        let on = |base: &str| diffy::apply(base, &patch).is_ok();
                        let placed = [LIB, MAIN, ""].into_iter().filter(|b| on(b)).count();
                        alone = (alone.0 + 1, alone.1 + placed);
                    }
                }
                (verdict, alone)
            });
            let Ok((verdict, alone)) = run else {
                panic!("case {case} panicked:\n{diff}");
            };
            parsed += alone.0;
            placed += alone.1;
            match verdict {
                Verdict::AppliesCleanly => applied += 1,
                Verdict::DoesNotApply(refusal) => {
                    assert!(refusal.line >= 1 && refusal.line <= diff.lines().count().max(1));
                    reasons.insert(refusal.why.to_string());
                }
            }
        }
        assert_eq!(listing(dir.path()), before);
        // The wounds reach every depth: some heal, most do not, and `diffy`
        // itself parsed and placed thousands.
        assert!(applied > 100, "{applied} applied");
        assert!(reasons.len() >= 9, "{reasons:?}");
        assert!(
            parsed > 1000 && placed > 500,
            "{parsed} parsed, {placed} placed"
        );
    }
}
