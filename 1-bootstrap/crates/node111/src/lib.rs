//! 111 — the 111 Network node binary: installer, daemon, identity, config, uninstall.
//! Module tree frozen at T0 per os/1-bootstrap/TASKS.md; stubs are filled by their
//! owning tasks. Cross-module contracts live in the pinned types (see TASKS.md).

/// Compiled-in minimum installer version (calver). Stale-shim redirects cannot
/// downgrade an install below this floor; release machinery bumps it (T15).
pub const MIN_INSTALLER_VERSION: &str = "2026.10.01";

/// This crate's `eprintln!`, in the place of std's for every module below: a line stderr cannot
/// take is dropped, where std's macro panics ([`util::stderr`]). It has to stand before the `mod`s.
macro_rules! eprintln {
    () => { $crate::util::stderr::line(format_args!("")) };
    ($($arg:tt)*) => { $crate::util::stderr::line(format_args!($($arg)*)) };
}

/// This crate's `eprint!`, as [`eprintln!`].
macro_rules! eprint {
    ($($arg:tt)*) => { $crate::util::stderr::text(format_args!($($arg)*)) };
}

pub mod calver;
pub mod cli;
pub mod config;
pub mod daemon;
pub mod dataset_cmd;
pub mod floor;
pub mod heal_cmd;
pub mod heal_witness;
pub mod identity;
pub mod install;
pub mod manifest;
pub mod minisign;
pub mod probation;
pub mod store_export;
pub mod testkit;
pub mod uninstall;
pub mod update_guard;
pub mod update_helper;
pub mod util;
