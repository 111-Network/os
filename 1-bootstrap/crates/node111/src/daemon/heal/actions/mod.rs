//! Layer 9 (§7.1, §7.2). Row D19: the dispatch of the action type to its implementation; rows D27 to
//! D30 add one arm each.
//!
//! The typed actions of §7.2's closed vocabulary behind the engine's trait: the four device actions
//! ported from the Layer 6 applier byte for byte (`device`), `service.restart` (`service`),
//! `settings.set` on the fabric keys (`settings_set`), `component.enable` and `component.disable`
//! (`component`) and the three bridge actions, human or `device.propose` only (`bridge`).
//!
//! [`implementation`] gives the live action of a change, once its [`Source`] may carry it;
//! [`restore_cold`] the one step of an action that runs without a daemon around it (§7.5). An action
//! with no arm is refused, never guessed.

pub mod bridge;
pub mod component;
pub mod device;
pub mod service;
pub mod settings_set;

use super::action::Action as Typed;
use super::engine::{self, Restored};
use crate::daemon::devices::applier::{shown, Refusal, APPLIED_ACTIONS};
use crate::daemon::DaemonLayout;
use device::{DeviceAction, DeviceHost};
use std::sync::Arc;

/// What the implementations act through, each its own part of the daemon.
#[derive(Clone)]
pub struct Hosts {
    pub device: Arc<DeviceHost>,
}

/// Whose change an action is, which bounds what it may be (§7.2's † note).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// A human's own act, or a `device` proposal a human accepted.
    Device,
    /// A `repair` proposal (a playbook's cause) or a peer's `fix`.
    Repair,
}

/// The implementation of `action` for a change of `source`. A † action and `identify` are refused in
/// a repair or a fix, whatever checked its body before; an action that is not applied here is
/// refused from either. Both are `unsupported_action`.
pub fn implementation(
    action: &Typed,
    source: Source,
    hosts: &Hosts,
) -> Result<Box<dyn engine::Action>, Refusal> {
    if source == Source::Repair && !action.playbook_may_carry() {
        return Err(Refusal::NotInRepair(action.name().into()));
    }
    match action {
        Typed::InterfaceUpsert { .. }
        | Typed::InterfaceRemove { .. }
        | Typed::PostureSet(_)
        | Typed::RegionSet { .. } => device::Action::of(action)
            .map(|a| Box::new(DeviceAction::new(&hosts.device, a)) as Box<dyn engine::Action>),
        // `identify` and a `device` proposal's `service.restart` are the applier's one-shots; the
        // last three are no change `111d` makes
        Typed::ServiceRestart { .. }
        | Typed::Identify { .. }
        | Typed::SettingsSet(_)
        | Typed::ComponentEnable { .. }
        | Typed::ComponentDisable { .. }
        | Typed::EdgePause { .. }
        | Typed::EdgeSet(_)
        | Typed::OrderSet { .. }
        | Typed::Advise { .. }
        | Typed::HumanStep { .. }
        | Typed::Escalate { .. } => None,
    }
    .ok_or_else(|| Refusal::Unsupported(action.name().into()))
}

/// The cold restore of the action named `action` ([`engine::Action::restore_cold`]): called at daemon
/// start, before any child starts and before the node-state store opens.
pub fn restore_cold(layout: &DaemonLayout, action: &str, snapshot: &[u8]) -> Restored {
    if APPLIED_ACTIONS.contains(&action) {
        return <DeviceAction as engine::Action>::restore_cold(layout, snapshot);
    }
    Err(format!("{:?} has no cold restore", shown(action)))
}
