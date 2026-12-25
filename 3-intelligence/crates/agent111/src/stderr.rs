//! A log line that cannot be written is dropped.
//!
//! std's `eprintln!` panics when the write fails, `111d` gives this process a file for its stderr,
//! and a disk fills up. The crate's own `eprintln!` (`lib.rs`) shadows std's in every module and
//! comes here. The binary turns that on first thing ([`never_panic`], in `run`); a test process
//! leaves it off, because libtest captures only what std's macros print.

use std::fmt::Arguments;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};

static NEVER_PANIC: AtomicBool = AtomicBool::new(false);

/// From now on this process drops what its stderr does not take.
pub(crate) fn never_panic() {
    NEVER_PANIC.store(true, Ordering::Relaxed);
}

/// `eprintln!`.
pub(crate) fn line(args: Arguments<'_>) {
    if NEVER_PANIC.load(Ordering::Relaxed) {
        let _ = writeln!(std::io::stderr().lock(), "{args}");
    } else {
        std::eprintln!("{args}");
    }
}

#[cfg(test)]
mod tests {
    /// `log_line` in a child whose stderr is full: this test binary again.
    #[test]
    fn a_log_line_that_cannot_be_written_is_dropped() {
        const CHILD: &str = "AGENT111_TEST_FULL_STDERR";
        if std::env::var_os(CHILD).is_some() {
            super::never_panic(); // as `run`
            crate::log_line("nobody reads this");
            return;
        }
        let full = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .unwrap();
        let name = "stderr::tests::a_log_line_that_cannot_be_written_is_dropped";
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([name, "--exact", "--nocapture"])
            .env(CHILD, "1")
            .stderr(full)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{:?}\n{said}", out.status);
        assert!(said.contains("1 passed"), "{said}");
    }

    /// The macro shadows std's in every module after it, so it stands before the first of them,
    /// no other module names std's by its path, and `run` turns it on before it logs.
    #[test]
    fn no_module_logs_through_stds_macro() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for entry in std::fs::read_dir(src).unwrap() {
            let path = entry.unwrap().path();
            if path.ends_with("stderr.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            for other in ["std::eprint", "eprint!(", "dbg!("] {
                assert!(!text.contains(other), "{}: {other}", path.display());
            }
        }
        let root = include_str!("lib.rs");
        let at = |what: &str| root.find(what).unwrap_or_else(|| panic!("{what}"));
        assert!(at("macro_rules! eprintln") < at("\npub mod "));
        assert!(at("pub async fn run()") < at("stderr::never_panic()"));
        assert!(at("stderr::never_panic()") < at("log_line("));
    }
}
