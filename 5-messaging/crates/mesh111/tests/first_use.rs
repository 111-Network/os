//! The first use of SQLCipher in a process, by several threads at once (`store::engine_ready`).

use mesh111::keys::StoreKey;
use mesh111::store::open_encrypted;
use std::process::Command;
use std::sync::{Arc, Barrier};

/// Set in the processes that open the stores: where.
const CHILD: &str = "MESH111_TEST_FIRST_USE";

/// Only a process that is new has a first use, so each try is one of its own. Without the guard about
/// one in a hundred fails: a red run is a defect, one green run is no proof.
#[test]
fn stores_opened_at_once_by_a_fresh_process_all_open() {
    if let Some(dir) = std::env::var_os(CHILD) {
        return open_eight(dir.as_ref());
    }
    for n in 0..100 {
        let dir = tempfile::tempdir().unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .env(CHILD, dir.path())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "process {n}: {said}");
    }
}

fn open_eight(dir: &std::path::Path) {
    let all = Arc::new(Barrier::new(8));
    let threads: Vec<_> = (0..8)
        .map(|n| {
            let (all, db) = (all.clone(), dir.join(format!("{n}.db")));
            std::thread::spawn(move || {
                all.wait();
                open_encrypted(&db, &StoreKey::from_bytes([7; 32])).map(drop)
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap().unwrap();
    }
}
