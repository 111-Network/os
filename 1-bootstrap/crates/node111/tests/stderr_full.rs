//! A log line on a full disk (`util/stderr.rs`): under Termux the daemon's stderr is a file, and the
//! line that reports a failed write fails too. `/dev/full` answers every write with `ENOSPC`.
//!
//! What answers for a failed write is run in a child, this binary again, whose stderr is
//! `/dev/full`; `RLIMIT_FSIZE` holds for a whole process, so the child is the one place it is set.

use node111::daemon::dashboard::api_v1::auth::AuthStore;
use sha2::{Digest, Sha256};
use std::fs::OpenOptions;
use std::process::{Command, Stdio};

/// Set on the child: the state directory it uses.
const STATE: &str = "NODE111_TEST_STDERR_STATE";

fn full() -> Stdio {
    Stdio::from(OpenOptions::new().write(true).open("/dev/full").unwrap())
}

/// Files cannot grow past `bytes` from here on, for root too.
fn file_limit(bytes: libc::rlim_t) {
    // SAFETY: getrlimit, signal and setrlimit read and write only `limit`.
    unsafe {
        let mut limit: libc::rlimit = std::mem::zeroed();
        assert_eq!(libc::getrlimit(libc::RLIMIT_FSIZE, &mut limit), 0);
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        limit.rlim_cur = bytes.min(limit.rlim_max);
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &limit), 0);
    }
}

/// Not a test by itself: the child of [`a_failed_sign_out_that_cannot_be_logged_leaves_sign_in_working`].
#[test]
fn child() {
    let Some(state) = std::env::var_os(STATE) else {
        return;
    };
    node111::util::stderr::never_panic(); // as the binary's `main`
    let peer = "192.168.1.7".parse().unwrap();
    let auth = AuthStore::open(Some(state.into()));
    let session = auth.pair(peer, &auth.pair_code()).unwrap();
    let hash: String = Sha256::digest(session.token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();

    file_limit(0);
    // Logged under the store's lock, to a stderr as full as the disk.
    assert!(auth.revoke_hash(&hash).is_err());
    file_limit(libc::RLIM_INFINITY);

    assert_eq!(auth.session_for(&session.token), None);
    let again = auth.pair(peer, &auth.pair_code()).unwrap();
    assert!(auth.session_for(&again.token).is_some());
}

#[test]
fn a_failed_sign_out_that_cannot_be_logged_leaves_sign_in_working() {
    let state = tempfile::tempdir().unwrap();
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["child", "--exact", "--nocapture", "--test-threads=1"])
        .env(STATE, state.path())
        .stdin(Stdio::null())
        .stderr(full())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{:?}\n{said}", out.status);
    assert!(said.contains("1 passed"), "{said}");
}

/// The binary itself, on the shortest path that ends in a line on stderr.
#[test]
fn the_binary_answers_with_a_full_stderr() {
    let code = |stderr: Stdio| {
        Command::new(env!("CARGO_BIN_EXE_111"))
            .arg("no-such-verb")
            .stdin(Stdio::null())
            .stderr(stderr)
            .status()
            .unwrap()
            .code()
    };
    assert_eq!(code(Stdio::null()), Some(2));
    assert_eq!(code(full()), Some(2), "a panic exits with 101");
}
