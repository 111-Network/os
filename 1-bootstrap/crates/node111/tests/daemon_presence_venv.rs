//! Layer 5 §14 at daemon start (os/5-messaging/README.md §14, §19 L1):
//! `daemon::ensure_presence_venv` — what `111 daemon` runs before it builds
//! the Meshtastic module — rebuilds `venvs/presence` offline when the release
//! in `current/` carries a lock the venv in place was not built from (an
//! update whose lock changed was promoted), runs nothing for an unchanged
//! lock or a release without the reader, and keeps the earlier venv when the
//! rebuild fails. A fake `python3`/pip (`fake_python`) stands in for Python.

mod fake_python;

use node111::daemon::transport::venv::presence::{self, Mode, Outcome, PresenceVenvError};
use node111::daemon::DaemonLayout;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const LOCK_A: &[u8] = b"meshtastic==2.7.11 --hash=sha256:aaaa\n";
const LOCK_B: &[u8] = b"meshtastic==2.7.12 --hash=sha256:bbbb\n";

/// `releases/<ver>/` carrying `lock` (none: a release without the reader).
fn release(layout: &DaemonLayout, ver: &str, lock: Option<&[u8]>) -> PathBuf {
    let dir = layout.root.join("releases").join(ver);
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    if let Some(lock) = lock {
        let path = presence::lockfile(&dir);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, lock).unwrap();
    }
    dir
}

/// Point `current` at `releases/<ver>` (a relative link, as the installer
/// and the root helper make it).
fn promote(layout: &DaemonLayout, ver: &str) {
    let current = layout.current_release();
    let _ = std::fs::remove_file(&current);
    std::os::unix::fs::symlink(Path::new("releases").join(ver), &current).unwrap();
}

fn installed_lock(root: &Path) -> Vec<u8> {
    std::fs::read(presence::venv_dir(root).join("installed-lock.txt")).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_start_rebuilds_the_presence_venv_only_for_a_changed_lock() {
    let dir = tempfile::tempdir().unwrap();
    let layout = DaemonLayout {
        root: dir.path().join("var/lib/111"),
        etc: dir.path().join("etc/111"),
    };
    let root = layout.root.clone();
    let py = Arc::new(fake_python::FakePython::new());

    // `111 install` built the venv from release A's lock
    let a = release(&layout, "2026.10.12", Some(LOCK_A));
    promote(&layout, "2026.10.12");
    let cache = presence::cache_dir(&root);
    assert_eq!(
        presence::ensure(&root, &*py, &presence::lockfile(&a), &cache, Mode::Install),
        Outcome::Built
    );
    let built_a = std::fs::read_link(presence::venv_dir(&root)).unwrap();

    // a daemon start on the same release: nothing runs at all
    let before = py.calls().len();
    let out = node111::daemon::ensure_presence_venv(&layout, py.clone()).await;
    assert_eq!(out, Outcome::Unchanged);
    assert_eq!(py.calls().len(), before, "{:?}", &py.calls()[before..]);
    assert_eq!(
        std::fs::read_link(presence::venv_dir(&root)).unwrap(),
        built_a
    );

    // an update with a changed lock is promoted: the next start rebuilds,
    // offline from the cache (nothing downloads at runtime)
    let b = release(&layout, "2026.10.19", Some(LOCK_B));
    promote(&layout, "2026.10.19");
    let before = py.calls().len();
    let out = node111::daemon::ensure_presence_venv(&layout, py.clone()).await;
    assert_eq!(out, Outcome::Built);
    let calls = py.calls()[before..].to_vec();
    let lock_b = presence::lockfile(&b);
    // the lock is read through `current/` (whatever release it names)
    assert!(
        calls.iter().any(|c| c.ends_with(&format!(
            "/bin/pip install --require-hashes -r {} --no-index --find-links {}",
            presence::lockfile(&layout.current_release()).display(),
            cache.display()
        ))),
        "{calls:?}"
    );
    assert!(
        !calls.iter().any(|c| c.contains(" download ")),
        "the daemon downloaded: {calls:?}"
    );
    assert_eq!(installed_lock(&root), LOCK_B);
    assert!(presence::integrity_ok(&root, &lock_b));
    assert_ne!(
        std::fs::read_link(presence::venv_dir(&root)).unwrap(),
        built_a
    );
    let status = presence::status(&root).unwrap();
    assert!(status.ok, "{status:?}");
    assert_eq!(
        status.lock_sha256,
        node111::util::hash::sha256_bytes(LOCK_B)
    );

    // … and the start after that runs nothing again
    let before = py.calls().len();
    let out = node111::daemon::ensure_presence_venv(&layout, py.clone()).await;
    assert_eq!(out, Outcome::Unchanged);
    assert_eq!(py.calls().len(), before, "{:?}", &py.calls()[before..]);

    // a release without the reader: nothing runs, nothing changes
    release(&layout, "2026.10.20", None);
    promote(&layout, "2026.10.20");
    let out = node111::daemon::ensure_presence_venv(&layout, py.clone()).await;
    assert_eq!(out, Outcome::NotShipped);
    assert_eq!(py.calls().len(), before);
    assert_eq!(installed_lock(&root), LOCK_B);

    // a changed lock whose rebuild fails (a wheel the offline cache lacks):
    // the earlier venv stays, and the status says so for the service row
    py.fail_install(true);
    release(&layout, "2026.10.21", Some(LOCK_A));
    promote(&layout, "2026.10.21");
    let out = node111::daemon::ensure_presence_venv(&layout, py.clone()).await;
    let Outcome::Unavailable {
        error: PresenceVenvError::Pip { offline: true, .. },
        previous_kept: true,
    } = out
    else {
        panic!("{out:?}");
    };
    assert_eq!(installed_lock(&root), LOCK_B, "the venv in place stays");
    let reason = presence::unavailable_reason(&root).unwrap();
    assert!(reason.contains("runs on the one built earlier"), "{reason}");
    assert!(reason.contains("offline cache"), "{reason}");
}

/// The build lock is the node user's, and `111 install` waits for it as root in the middle of its work
/// (security.md S7): a process that holds it for good costs the reader's environment, not the install.
#[test]
fn a_build_lock_held_for_good_is_not_waited_for_for_good() {
    let dir = tempfile::tempdir().unwrap();
    let layout = DaemonLayout {
        root: dir.path().join("var/lib/111"),
        etc: dir.path().join("etc/111"),
    };
    let root = layout.root.clone();
    let py = fake_python::FakePython::new();
    let lock = presence::lockfile(&release(&layout, "2026.10.12", Some(LOCK_A)));
    let cache = presence::cache_dir(&root);
    std::fs::create_dir_all(root.join("venvs")).unwrap();
    let held = std::fs::File::create(root.join("venvs/.presence.lock")).unwrap();
    held.set_permissions(std::fs::Permissions::from_mode(0o644))
        .unwrap();
    // SAFETY: `held` owns a valid open descriptor for the whole call.
    assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX) }, 0);
    let ensure = |wait| presence::ensure_within(&root, &py, &lock, &cache, Mode::Install, wait);

    let began = Instant::now();
    match ensure(Duration::from_millis(200)) {
        Outcome::Unavailable { error, .. } => {
            assert!(error.to_string().ends_with("it is in use"), "{error}")
        }
        other => panic!("{other:?}"),
    }
    assert!(began.elapsed() < Duration::from_secs(20));
    assert!(!presence::status(&root).unwrap().ok, "the service says so");

    // The lock is opened as root too: one with a second name can be anybody's file, linked here by the
    // node's user, and its mode stays.
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let path = root.join("venvs/.presence.lock");
    assert_eq!(mode(&path), 0o600, "it was 0644");
    let other = root.join("somebody's");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::hard_link(&path, &other).unwrap();
    assert!(matches!(
        ensure(Duration::ZERO),
        Outcome::Unavailable { .. }
    ));
    assert_eq!(mode(&other), 0o644);
    std::fs::remove_file(&other).unwrap();

    // One that lets go while this one waits is waited for.
    let other = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        drop(held);
    });
    assert_eq!(ensure(Duration::from_secs(20)), Outcome::Built);
    other.join().unwrap();
    assert!(presence::status(&root).unwrap().ok);
}
