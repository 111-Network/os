//! Step 7 — supervise: node111 system user (getent-detected dialout/uucp), unit
//! + degraded drop-in + udev rule + journald namespace, daemon-reload, udevadm
//!   reload+trigger, enable --now. No sudoers, no polkit (spec §Supervision).

use super::context::InstallContext;
use std::os::unix::fs::PermissionsExt;

const UNIT: &str = include_str!("../../../../systemd/111node.service");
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

fn write(ctx: &InstallContext, absolute: &str, content: &str, mode: u32) -> anyhow::Result<()> {
    let path = ctx.sys(absolute);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    crate::util::fs::atomic_write(&path, content.as_bytes(), mode)?;
    Ok(())
}

pub fn run(ctx: &InstallContext, degraded: bool) -> anyhow::Result<()> {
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
    write(ctx, "/etc/systemd/system/111node.service", &unit, 0o644)?;
    write(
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
    write(
        ctx,
        "/etc/systemd/journald.111node.conf",
        JOURNALD_NS,
        0o644,
    )?;
    write(ctx, "/etc/udev/rules.d/99-111-lora.rules", UDEV_RULE, 0o644)?;
    if degraded {
        write(
            ctx,
            "/etc/systemd/system/111node.service.d/10-container.conf",
            DEGRADED_DROPIN,
            0o644,
        )?;
    }

    // --- minimal config env (/etc/111/env, 0640 root:node111) ---
    // Written only when absent: a re-run/upgrade must not wipe `111 config`
    // choices (e.g. DASHBOARD_LAN). Ownership is (re)asserted every run —
    // atomic_write leaves root:root and the daemon runs as node111 (D15 fix);
    // agent.env (Layer 3, operator-created) gets the same treatment.
    let env_path = ctx.sys("/etc/111/env");
    if !env_path.exists() {
        let env_content = "# 111 node config (minimal; `111 config` manages)\n";
        write(ctx, "/etc/111/env", env_content, 0o640)?;
    }
    // A directory closed to the daemon (made by hand, or under a tight umask) opens to its group.
    let etc = ctx.sys("/etc/111");
    let mode = std::fs::metadata(&etc)?.permissions().mode() & 0o777;
    if mode & 0o005 != 0o005 {
        crate::config::chown_root_node111(&etc);
        std::fs::set_permissions(&etc, PermissionsExt::from_mode(mode | 0o050))?;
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

    // --- /usr/local/bin/111-uninstall wrapper (spec layout) ---
    write(
        ctx,
        "/usr/local/bin/111-uninstall",
        "#!/bin/sh\n# 111 node uninstall wrapper — see 111 uninstall\nexec /usr/local/bin/111 uninstall \"$@\"\n",
        0o755,
    )?;

    // --- reload + enable ---
    must(ctx, "systemctl", &["daemon-reload"])?;
    let _ = ctx.runner.run("udevadm", &["control", "--reload"]);
    let _ = ctx.runner.run("udevadm", &["trigger"]);
    must(
        ctx,
        "systemctl",
        &["enable", "--now", "111node.service", "111node-update.path"],
    )?;
    Ok(())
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
