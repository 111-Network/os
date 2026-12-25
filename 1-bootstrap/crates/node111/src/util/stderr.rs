//! A log line that cannot be written is dropped.
//!
//! std's `eprintln!` panics when the write fails. Under Termux the daemon's stderr is a file
//! (`termux/sv/111node/run`), so on a full disk the line that reports a failed write would end the
//! request, or with the release build's `panic = "abort"` the daemon. The crate's own `eprintln!`
//! and `eprint!` (`lib.rs`) shadow std's in every module and come here.
//!
//! The binary turns that on first thing ([`never_panic`]). A test process leaves it off: libtest
//! captures only what std's macros print, and a line of ours between a test's name and its `ok`
//! hides the result from whoever reads the log (`verify/t111/adapters.py`).

use std::fmt::Arguments;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};

static NEVER_PANIC: AtomicBool = AtomicBool::new(false);

/// From now on this process drops what its stderr does not take.
pub fn never_panic() {
    NEVER_PANIC.store(true, Ordering::Relaxed);
}

/// `eprintln!`.
#[doc(hidden)]
pub fn line(args: Arguments<'_>) {
    text(format_args!("{args}\n"));
}

/// `eprint!`.
#[doc(hidden)]
pub fn text(args: Arguments<'_>) {
    if NEVER_PANIC.load(Ordering::Relaxed) {
        let _ = std::io::stderr().lock().write_fmt(args);
    } else {
        std::eprint!("{args}");
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    /// Every `.rs` file of `src/`, with its text.
    fn sources(dir: &Path, out: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                out.push((path.display().to_string(), text));
            }
        }
    }

    /// A `macro_rules!` holds for the text after it, the files of the modules declared there
    /// included, before std's prelude is looked at: so what is left to check is that both stand
    /// before the first module, that nobody names std's by its path, and that the binary's root,
    /// which is another crate, prints nothing itself.
    #[test]
    fn no_module_of_the_crate_logs_through_stds_macros() {
        let mut files = Vec::new();
        sources(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        assert!(files.len() > 90, "{}", files.len());
        for (path, text) in &files {
            if path.ends_with("src/util/stderr.rs") {
                continue;
            }
            for std_macro in ["std::eprint", "std::dbg", "dbg!("] {
                assert!(!text.contains(std_macro), "{path}: {std_macro}");
            }
        }
        let root = include_str!("../lib.rs");
        let first_mod = root.find("\npub mod ").unwrap();
        for ours in ["macro_rules! eprintln ", "macro_rules! eprint "] {
            assert!(root.find(ours).is_some_and(|at| at < first_mod), "{ours}");
        }
        let main = include_str!("../main.rs");
        assert!(!main.contains("print"), "{main}");
        let (on, entry) = (main.find("never_panic()"), main.find("main_entry"));
        assert!(on.is_some() && on < entry, "{main}");
    }
}
