//! `111 uninstall` (host): full teardown — units, udev rule, journald namespace
//! and its log, node111 user, node trees, symlinks, the shim's bootstrap copy.
//! Receipt-driven where possible, root required. Phone teardown lives in
//! `install::phone::teardown`.

use crate::daemon::updater::fetch::PAYLOAD_MAX_BYTES;
use crate::install::{layout, supervise};
use crate::util::run::Runner;
use std::path::Path;

const UNIT_FILES: &[&str] = &[
    "/etc/systemd/system/111node.service",
    "/etc/systemd/system/111node-update.path",
    "/etc/systemd/system/111node-update.service",
    supervise::JOURNALD_CONF,
    supervise::JOURNALD_CONF_OLD,
    "/etc/udev/rules.d/99-111-lora.rules",
    "/etc/systemd/system/111node.service.d/10-container.conf",
];

/// Remove the log of the `111node` journal namespace: exactly `<machine-id>.111node`, kept on disk or,
/// without a persistent journal, in memory (systemd-journald.service(8)). Every other name there is the
/// host's. Its folder of sockets in `/run` outlives its journald (`RuntimeDirectoryPreserve=`), which
/// is stopped by now.
fn remove_journal(fs_root: &Path) -> anyhow::Result<()> {
    layout::discard(&fs_root.join("run/systemd/journal.111node"))?;
    let id = std::fs::read_to_string(fs_root.join("etc/machine-id")).unwrap_or_default();
    let id = id.trim();
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(()); // no name to go by
    }
    for dir in ["var/log/journal", "run/log/journal"] {
        layout::discard(&fs_root.join(dir).join(format!("{id}.111node")))?;
    }
    Ok(())
}

/// The shim's copy of this program (`install.sh`: `install -m 0755 <111> /usr/local/bin/111-bootstrap`),
/// of any release: a regular file that carries the title of the unit every `111` installs.
fn remove_bootstrap(fs_root: &Path) -> anyhow::Result<()> {
    let path = fs_root.join("usr/local/bin/111-bootstrap");
    let mark = supervise::UNIT.lines().next().unwrap_or_default();
    let ours = crate::util::fs::read_regular(&path, PAYLOAD_MAX_BYTES)
        .is_ok_and(|(bytes, _)| bytes.windows(mark.len()).any(|w| w == mark.as_bytes()));
    if ours {
        std::fs::remove_file(&path)?;
    }
    Ok(())
}

/// The full pass. `runner` executes system actions (MockRunner in tests);
/// `fs_root` confines file removal ("/" in production).
pub fn run_with(runner: &dyn Runner, fs_root: &Path) -> anyhow::Result<()> {
    // stop + disable first (best-effort: units may not exist)
    let _ = runner.run(
        "systemctl",
        &["stop", "111node.service", "111node-update.path"],
    );
    let _ = runner.run(
        "systemctl",
        &[
            "disable",
            "111node.service",
            "111node-update.path",
            "111node-update.service",
        ],
    );
    // the namespace's journald outlives the unit that asked for it, and its sockets start it again
    let _ = runner.run(
        "systemctl",
        &[
            "stop",
            supervise::JOURNALD_UNIT,
            "systemd-journald@111node.socket",
            "systemd-journald-varlink@111node.socket",
        ],
    );

    for f in UNIT_FILES {
        let path = fs_root.join(f.trim_start_matches('/'));
        if path.exists() {
            std::fs::remove_file(&path)?;
        }
    }
    let dropin_dir = fs_root.join("etc/systemd/system/111node.service.d");
    if dropin_dir.exists() {
        let _ = std::fs::remove_dir(&dropin_dir); // only when empty
    }

    let _ = runner.run("systemctl", &["daemon-reload"]);
    let _ = runner.run("udevadm", &["control", "--reload"]);
    let _ = runner.run("udevadm", &["trigger"]);

    remove_journal(fs_root)?;
    remove_bootstrap(fs_root)?;

    // trees
    for dir in ["var/lib/111", "etc/111"] {
        let path = fs_root.join(dir);
        if path.exists() {
            std::fs::remove_dir_all(&path)?;
        }
    }
    for link in ["usr/local/bin/111", "usr/local/bin/111-uninstall"] {
        let path = fs_root.join(link);
        if path.symlink_metadata().is_ok() {
            std::fs::remove_file(&path)?;
        }
    }

    // user (best-effort)
    let _ = runner.run("userdel", &["node111"]);

    Ok(())
}

/// Production entry (`111 uninstall`, root).
pub fn run_host() -> anyhow::Result<()> {
    anyhow::ensure!(
        unsafe { libc::geteuid() } == 0,
        "uninstall needs root — run: sudo 111 uninstall"
    );
    run_with(&crate::util::run::SystemRunner, std::path::Path::new("/"))?;
    println!("111 node removed (units, udev rule, journald namespace and its log, node111 user, /var/lib/111, /etc/111, symlinks, 111-bootstrap).");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn teardown_on_temp_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // plant the world
        for f in UNIT_FILES {
            let p = root.join(f.trim_start_matches('/'));
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "x").unwrap();
        }
        std::fs::create_dir_all(root.join("var/lib/111/state")).unwrap();
        std::fs::create_dir_all(root.join("etc/111")).unwrap();
        let link_dir = root.join("usr/local/bin");
        std::fs::create_dir_all(&link_dir).unwrap();
        std::os::unix::fs::symlink("/var/lib/111/current/bin/111", link_dir.join("111")).unwrap();
        // lab finding 7: the namespace's log beside the host's, and the shim's copy of this program
        let id = "6fabae0c24fd49ecb40d3cebcdb7802c";
        std::fs::write(root.join("etc/machine-id"), format!("{id}\n")).unwrap();
        let journal = |dir: &str, name: &str| root.join(dir).join(name);
        let kept = [
            journal("var/log/journal", id),
            journal("var/log/journal", &format!("{id}.other")),
            journal(
                "var/log/journal",
                "00000000000000000000000000000000.111node",
            ),
        ];
        let gone =
            ["var/log/journal", "run/log/journal"].map(|d| journal(d, &format!("{id}.111node")));
        for dir in kept.iter().chain(&gone) {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("system.journal"), "x").unwrap();
        }
        // and the namespace's sockets, beside the host's own
        for dir in ["journal", "journal.111node"] {
            let dir = root.join("run/systemd").join(dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("socket"), "x").unwrap();
        }
        let bootstrap = link_dir.join("111-bootstrap");
        std::fs::write(&bootstrap, format!("\x7fELF…{}…", supervise::UNIT)).unwrap();
        let script = || {
            [
                "systemctl stop 111node.service 111node-update.path",
                "systemctl disable 111node.service 111node-update.path 111node-update.service",
                "systemctl stop systemd-journald@111node.service systemd-journald@111node.socket \
                 systemd-journald-varlink@111node.socket",
                "systemctl daemon-reload",
                "udevadm control --reload",
                "udevadm trigger",
                "userdel node111",
            ]
            .map(|call| {
                let ok = crate::util::run::Output {
                    status: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                };
                (call, ok)
            })
            .to_vec()
        };
        let runner = crate::testkit::MockRunner::new(script());
        run_with(&runner, root).unwrap();
        for f in UNIT_FILES {
            assert!(!root.join(f.trim_start_matches('/')).exists(), "{f} left");
        }
        assert!(!root.join("var/lib/111").exists());
        assert!(!root.join("etc/111").exists());
        assert!(!root.join("usr/local/bin/111").exists());
        assert!(kept.iter().all(|dir| dir.join("system.journal").exists()));
        assert!(gone.iter().all(|dir| !dir.exists()), "{gone:?}");
        assert!(!bootstrap.exists());
        runner.assert_exhausted();
        assert!(!root.join("run/systemd/journal.111node").exists());
        assert!(root.join("run/systemd/journal/socket").exists());

        // somebody else's program of that name stays, and a machine-id that is no name removes nothing
        std::fs::write(&bootstrap, "#!/bin/sh\n").unwrap();
        for id in ["", "..", "../../../var"] {
            std::fs::write(root.join("etc/machine-id"), id).unwrap();
            run_with(&crate::testkit::MockRunner::new(script()), root).unwrap();
        }
        assert!(bootstrap.exists() && kept.iter().all(|dir| dir.exists()));
    }
}
