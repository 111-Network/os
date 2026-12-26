//! Step 7 — supervise: node111 system user (getent-detected dialout/uucp), unit
//! + degraded drop-in + udev rule + journald namespace, daemon-reload, udevadm
//!   reload+trigger, enable, start (a running daemon is restarted when what it
//!   started from changed). No sudoers, no polkit (spec §Supervision).

use super::context::InstallContext;
use anyhow::Context;
use std::os::unix::fs::{MetadataExt, PermissionsExt};

/// The daemon's unit. Every `111` binary carries it.
pub const UNIT: &str = include_str!("../../../../systemd/111node.service");
const UPDATE_PATH: &str = include_str!("../../../../systemd/111node-update.path");
const UPDATE_SERVICE: &str = include_str!("../../../../systemd/111node-update.service");
const JOURNALD_NS: &str = include_str!("../../../../systemd/journald.111node.conf");
const DEGRADED_DROPIN: &str = include_str!("../../../../systemd/degraded.d/10-container.conf");
const UDEV_RULE: &str = include_str!("../../../../systemd/99-111-lora.rules");

/// Present supplementary groups, getent-detected (dialout/uucp per spec).
fn present_groups(ctx: &InstallContext) -> Vec<String> {
    ["dialout", "uucp"]
        .iter()
        .filter(|g| {
            ctx.runner
                .run("getent", &["group", g])
                .map(|o| o.ok())
                .unwrap_or(false)
        })
        .map(|g| g.to_string())
        .collect()
}

/// The configuration of the `111node` journal namespace (journald.conf(5)).
pub const JOURNALD_CONF: &str = "/etc/systemd/journald@111node.conf";
/// Where it was installed first; systemd reads nothing there.
pub const JOURNALD_CONF_OLD: &str = "/etc/systemd/journald.111node.conf";
/// The namespace's journald.
pub const JOURNALD_UNIT: &str = "systemd-journald@111node.service";

/// Write one file of ours; whether it was not there with this content yet.
fn write(ctx: &InstallContext, absolute: &str, content: &str, mode: u32) -> anyhow::Result<bool> {
    let path = ctx.sys(absolute);
    let changed = std::fs::read(&path).map_or(true, |old| old != content.as_bytes());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    crate::util::fs::atomic_write(&path, content.as_bytes(), mode)?;
    Ok(changed)
}

/// Does an installed unit still carry `StateDirectory=`, as both did at first? systemd then gives the
/// node root to the unit's user at every start. True until step 7 has replaced both.
pub fn units_re_own_the_tree(ctx: &InstallContext) -> bool {
    ["111node.service", "111node-update.service"]
        .iter()
        .any(|unit| {
            let path = ctx.sys("/etc/systemd/system").join(unit);
            let text = std::fs::read_to_string(path).unwrap_or_default();
            text.lines().any(|l| l.starts_with("StateDirectory="))
        })
}

/// Remove the namespace configuration a former installer left at [`JOURNALD_CONF_OLD`], when it is ours.
fn remove_old_journald_conf(ctx: &InstallContext) -> anyhow::Result<()> {
    let path = ctx.sys(JOURNALD_CONF_OLD);
    let ours = std::fs::read_to_string(&path)
        .is_ok_and(|text| text.lines().next() == JOURNALD_NS.lines().next());
    if ours {
        std::fs::remove_file(&path)?;
    }
    Ok(())
}

/// `replaced`: step 6 put another binary at `current`, or another environment at `venvs/presence`.
pub fn run(ctx: &InstallContext, degraded: bool, replaced: bool) -> anyhow::Result<()> {
    // what the daemon reads at its start is not what a running one started from
    let mut changed = replaced;
    // --- node111 system user ---
    let exists = ctx
        .runner
        .run("id", &["node111"])
        .map(|o| o.ok())
        .unwrap_or(false);
    if !exists {
        let out = ctx.runner.run(
            "useradd",
            &[
                "--system",
                "--home-dir",
                "/var/lib/111",
                "--shell",
                "/usr/sbin/nologin",
                "node111",
            ],
        )?;
        anyhow::ensure!(out.ok(), "useradd node111 failed: {}", out.stderr.trim());
    }
    let groups = present_groups(ctx);
    for g in &groups {
        let _ = ctx.runner.run("usermod", &["-aG", g, "node111"]);
    }

    // --- unit render: SupplementaryGroups from present groups only ---
    let unit = UNIT.replace(
        "SupplementaryGroups=dialout uucp",
        &format!("SupplementaryGroups={}", groups.join(" ")),
    );
    changed |= write(ctx, "/etc/systemd/system/111node.service", &unit, 0o644)?;
    changed |= write(
        ctx,
        "/etc/systemd/system/111node-update.path",
        UPDATE_PATH,
        0o644,
    )?;
    write(
        ctx,
        "/etc/systemd/system/111node-update.service",
        UPDATE_SERVICE,
        0o644,
    )?;
    let journald_changed = write(ctx, JOURNALD_CONF, JOURNALD_NS, 0o644)?;
    remove_old_journald_conf(ctx)?;
    write(ctx, "/etc/udev/rules.d/99-111-lora.rules", UDEV_RULE, 0o644)?;
    if degraded {
        changed |= write(
            ctx,
            "/etc/systemd/system/111node.service.d/10-container.conf",
            DEGRADED_DROPIN,
            0o644,
        )?;
    }

    // before the owners are set: until here a start of either old unit re-owns the tree
    must(ctx, "systemctl", &["daemon-reload"])?;

    // --- minimal config env (/etc/111/env, 0640 root:node111) ---
    // Written only when absent: a re-run/upgrade must not wipe `111 config`
    // choices (e.g. DASHBOARD_LAN). Ownership is (re)asserted every run —
    // atomic_write leaves root:root and the daemon runs as node111 (D15 fix);
    // agent.env (Layer 3, operator-created) gets the same treatment.
    let env_path = ctx.sys("/etc/111/env");
    if !env_path.exists() {
        let env_content = "# 111 node config (minimal; `111 config` manages)\n";
        changed |= write(ctx, "/etc/111/env", env_content, 0o640)?;
    }
    // A directory closed to the daemon (made by hand, or under a tight umask) opens to its group; one
    // already open to it is no change.
    let etc = ctx.sys("/etc/111");
    let access = || std::fs::metadata(&etc).map(|m| (m.gid(), m.mode() & 0o777));
    let before = access()?;
    if before.1 & 0o005 != 0o005 {
        crate::config::chown_root_node111(&etc);
        std::fs::set_permissions(&etc, PermissionsExt::from_mode(before.1 | 0o050))?;
        changed |= access()? != before;
    }
    for f in ["/etc/111/env", "/etc/111/agent.env"] {
        let p = ctx.sys(f);
        if p.exists() {
            crate::config::chown_root_node111(&p);
        }
    }

    // --- ownership: node111 trees vs root trees (the security boundary; `layout`) ---
    match (ctx.node_ids)() {
        Some(node) => super::layout::hand_over(&ctx.layout, node)?,
        None => {
            eprintln!(
                "111 install: user or group node111 not found; ownership left as it is \
                 (dev/rootless environments lack node111)"
            );
            super::layout::make_node_dirs(&ctx.layout)?;
        }
    }
    // An old unit started since step 6 gave the release away: root's guard must not run it.
    if let Some(release) = crate::update_helper::current_version(&ctx.layout) {
        crate::update_helper::flip_target(&ctx.layout, &release).context(
            "the release changed hands while this ran (the old 111node.service started): \
             run `111 install` again",
        )?;
    }

    // --- /usr/local/bin/111-uninstall wrapper (spec layout) ---
    write(
        ctx,
        "/usr/local/bin/111-uninstall",
        "#!/bin/sh\n# 111 node uninstall wrapper — see 111 uninstall\nexec /usr/local/bin/111 uninstall \"$@\"\n",
        0o755,
    )?;

    // --- enable, start ---
    if journald_changed {
        // it reads its configuration when it starts; the first start of the node starts it
        let _ = ctx.runner.run("systemctl", &["try-restart", JOURNALD_UNIT]);
    }
    let _ = ctx.runner.run("udevadm", &["control", "--reload"]);
    let _ = ctx.runner.run("udevadm", &["trigger"]);
    // An earlier run may have ended between the flip and here: ask the daemon what it runs.
    let installed = crate::update_helper::current_version(&ctx.layout);
    if changed || super::verify::running_release(ctx).is_some_and(|r| Some(r) != installed) {
        must(
            ctx,
            "systemctl",
            &["enable", "111node.service", "111node-update.path"],
        )?;
        must(
            ctx,
            "systemctl",
            &["restart", "111node-update.path", "111node.service"],
        )
    } else {
        must(
            ctx,
            "systemctl",
            &["enable", "--now", "111node.service", "111node-update.path"],
        )
    }
}

fn must(ctx: &InstallContext, program: &str, args: &[&str]) -> anyhow::Result<()> {
    let out = ctx.runner.run(program, args)?;
    anyhow::ensure!(
        out.ok(),
        "{program} {} failed: {}",
        args.join(" "),
        out.stderr.trim()
    );
    Ok(())
}
