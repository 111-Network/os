//! Shared test helpers: a minimal loopback HTTP/1.1 file server (no deps —
//! TASKS.md bars tiny_http et al).
//!
//! Compiled separately into every integration binary — helpers unused by one
//! binary are dead code there; the allow keeps `-D warnings` honest.
#![allow(dead_code)]

use node111::daemon::state::{service::StateService, NodeState};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The node-state store of the node at `root` (Layer 8 §2.2), its key a fixed one in place of the
/// identity's: a second call on the same root reopens what the first wrote.
pub fn state_service(root: &Path) -> StateService {
    let key = mesh111::keys::ModeS::new(zeroize::Zeroizing::new([7; 32]), [9; 32]);
    StateService::of(Arc::new(NodeState::new(root, &key)))
}

/// Proposal `id`'s decision record as the store holds it (`agent/decisions`, Layer 8 §2.4 rule 5).
pub fn decision(svc: &StateService, id: &str) -> Option<serde_json::Value> {
    let held = svc.get("agent/decisions", id).unwrap()?;
    Some(serde_json::from_slice(&held.body).unwrap())
}

/// Serve `dir` over HTTP on 127.0.0.1 (ephemeral port). Returns the port; the
/// server runs on a daemon thread until the process exits. `date_header` is
/// sent verbatim when Some (clock-skew tests).
pub fn serve_dir(dir: PathBuf, date_header: Option<String>) -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { break };
            let dir = dir.clone();
            let date_header = date_header.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let Ok(n) = conn.read(&mut buf) else { return };
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .trim_start_matches('/');
                let (status, body) = if path.trim_end_matches('/') == "204" {
                    ("204 No Content", Vec::new())
                } else {
                    let file = dir.join(path);
                    match std::fs::read(&file) {
                        Ok(bytes) => ("200 OK", bytes),
                        Err(_) => ("404 Not Found", b"not found".to_vec()),
                    }
                };
                let date = date_header
                    .map(|d| format!("Date: {d}\r\n"))
                    .unwrap_or_default();
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{date}\r\n",
                    body.len()
                );
                let _ = conn.write_all(head.as_bytes());
                let _ = conn.write_all(&body);
            });
        }
    });
    port
}

/// The minisign CLI the tests sign with: `$MINISIGN`, else the lead's
/// `~/.local/bin/minisign` when it exists, else `minisign` on `PATH` (a CI
/// runner's apt package).
pub fn minisign_bin() -> PathBuf {
    if let Ok(p) = std::env::var("MINISIGN") {
        return PathBuf::from(p);
    }
    if let Ok(home) = std::env::var("HOME") {
        let local = PathBuf::from(home).join(".local/bin/minisign");
        if local.is_file() {
            return local;
        }
    }
    PathBuf::from("minisign")
}

/// Sign a file with the throwaway test key (minisign CLI).
pub fn minisign_fixture_key() -> PathBuf {
    PathBuf::from(format!(
        "{}/tests/fixtures/minisign/test.key",
        env!("CARGO_MANIFEST_DIR")
    ))
}

pub fn minisign_other_key() -> PathBuf {
    PathBuf::from(format!(
        "{}/tests/fixtures/minisign/other.key",
        env!("CARGO_MANIFEST_DIR")
    ))
}

pub fn sign_file(key: &std::path::Path, file: &std::path::Path) {
    let out = std::process::Command::new(minisign_bin())
        .args([
            "-S",
            "-W",
            "-s",
            &key.to_string_lossy(),
            "-m",
            &file.to_string_lossy(),
            "-x",
            &format!("{}.minisig", file.to_string_lossy()),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "minisign failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Build a payload tarball (gz) with bin/111 + share/kb/* + share/payload.manifest.
pub fn build_payload() -> Vec<u8> {
    build_payload_with(&[])
}

/// [`build_payload`] plus `extra` files (relpath, bytes; 0o644, 0o755 under
/// `bin/`), each listed in `share/payload.manifest` like every payload file — the
/// Layer 5 assets (`bin/meshmud`, `panels/<bundle>/…`, `share/meshtastic-presence/…`).
pub fn build_payload_with(extra: &[(&str, &[u8])]) -> Vec<u8> {
    build_payload_listing(extra, &[], &[], true)
}

/// [`build_payload_with`] with a `share/payload.manifest` that can disagree with the
/// files (the generator's release-time listing guard, `manifest/gen-manifest.py`):
/// the `unlisted` relpaths are packed but left out of the listing, each `phantom`
/// (relpath, bytes) is listed with the hash of its bytes but not packed, and
/// `listing: false` packs no `share/payload.manifest` at all. A path that is both
/// `unlisted` and a `phantom` is packed with its own bytes and listed once with the
/// phantom's hash (a wrong-hash entry).
pub fn build_payload_listing(
    extra: &[(&str, &[u8])],
    unlisted: &[&str],
    phantom: &[(&str, &[u8])],
    listing: bool,
) -> Vec<u8> {
    let mut files: Vec<(String, Vec<u8>, u32)> = vec![
        (
            "bin/111".into(),
            b"#!/bin/sh\necho fake 111 daemon\n".to_vec(),
            0o755,
        ),
        ("share/kb/llms.txt".into(), b"index\n".to_vec(), 0o644),
        ("share/kb/reticulum.md".into(), b"entry\n".to_vec(), 0o644),
    ];
    for (path, bytes) in extra {
        let mode = if path.starts_with("bin/") {
            0o755
        } else {
            0o644
        };
        files.push((path.to_string(), bytes.to_vec(), mode));
    }
    let mut manifest = String::new();
    for (path, bytes, _) in &files {
        if unlisted.contains(&path.as_str()) {
            continue;
        }
        manifest.push_str(&format!(
            "{}  {}\n",
            node111::util::hash::sha256_bytes(bytes),
            path
        ));
    }
    for (path, bytes) in phantom {
        manifest.push_str(&format!(
            "{}  {}\n",
            node111::util::hash::sha256_bytes(bytes),
            path
        ));
    }
    if listing {
        files.push((
            "share/payload.manifest".into(),
            manifest.into_bytes(),
            0o644,
        ));
    }

    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    {
        let mut builder = tar::Builder::new(&mut gz);
        for (path, bytes, mode) in &files {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(*mode);
            header.set_entry_type(tar::EntryType::Regular);
            header.set_cksum();
            builder
                .append_data(&mut header, path, bytes.as_slice())
                .unwrap();
        }
        builder.finish().unwrap();
    }
    gz.finish().unwrap()
}

/// The holders (not the waiters) of a `flock` on `lock`, from `/proc/locks`;
/// `None` when it cannot be read.
pub fn flock_holders(lock: &Path) -> Option<usize> {
    use std::os::unix::fs::MetadataExt;
    let ino = std::fs::metadata(lock).ok()?.ino();
    let locks = std::fs::read_to_string("/proc/locks").ok()?;
    Some(
        locks
            .lines()
            .filter(|l| !l.contains("->") && l.contains("FLOCK"))
            .filter(|l| {
                l.split_whitespace()
                    .any(|w| w.rsplit(':').next() == Some(&ino.to_string()) && w.contains(':'))
            })
            .count(),
    )
}

/// Wait, at most 5 s, until nothing holds `lock`, reading `/proc/locks` only (a
/// probe that opened the file could itself be the next straggler). A run's
/// `O_CLOEXEC` descriptor can outlive the run by a moment: a parallel test's
/// fork copies it, and the copy holds the lock until that child execs.
pub fn wait_lock_free(lock: &Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match flock_holders(lock) {
            Some(0) | None => return,
            Some(n) if std::time::Instant::now() >= deadline => {
                panic!("{n} holder(s) still on the lock after 5 s")
            }
            Some(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
        }
    }
}
