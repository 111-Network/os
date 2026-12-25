//! Layer 9 (§7.1; §7.2 the device rows; §7.4 steps 3 to 5; §7.5). Row D19: the four device actions of
//! the Layer 6 applier behind the engine's trait. To come: D30 (the `device` vocabulary's three
//! bridge actions) and D52 (the records of an attempt with no incident).
//!
//! `rns.interface.upsert`, `rns.interface.remove`, `rns.posture.set` and `radio.region.set` as Layer 6
//! built them (`os/6-transport/README.md` §12; the table in `N/devices/applier.rs`): the same checks
//! and refusals, the same change through [`Spine::update`], the same probe, the same words. The tape
//! of its files, decision records and reports is `9-evolution/verify/tapes/applier-l6/`
//! (`tests/heal_engine.rs`). `identify` and a `device` proposal's `service.restart` are in the
//! vocabulary ([`Action`]) and stay the applier's one-shots: there is nothing to put back.
//!
//! **The snapshot** ([`Snapshot`]) holds `interfaces.toml`'s bytes, the file as the daemon held it
//! where those bytes do not say it, and the SHA-256 of `rns/config`. Not that file's bytes: it is
//! rendered from `interfaces.toml` and never written back, and it carries the `rpc_key` and the IFAC
//! passphrases, which a snapshot that is stored (§7.4) must not.
//!
//! **The two restores.** Through the running daemon the spine takes the old file back (it detaches,
//! attaches or restarts rnsd again) and the TOML bytes are put back byte-exact. Cold, at daemon start,
//! nothing runs: `interfaces.toml` is written back and `rns/config` rendered from it, and the
//! transport starts on both as on any other start.

use crate::daemon::devices::applier::{
    shown, ApplierConfig, ApplyProbe, BoxFut, DeviceLookup, Refusal, UPSERT_TYPE,
};
use crate::daemon::devices::registry::TargetError;
use crate::daemon::devices::valid_id;
use crate::daemon::heal::action::Action as Typed;
use crate::daemon::heal::engine::{
    self, probe_until, Bytes, Diff, Facts, NotApplied, Plan, Reach, Restored,
};
use crate::daemon::ports::{port_key, Owner, PortBusy};
use crate::daemon::transport::config;
use crate::daemon::transport::interfaces::{
    self, IfKind, IfOwner, Interface, InterfacesFile, Invalid, LoadError,
};
use crate::daemon::transport::posture::{Applied, ApplyError as SpineError, Spine};
use crate::daemon::transport::rnstatus::InterfaceFacts;
use crate::daemon::DaemonLayout;
use crate::util::fs::{atomic_write, read_regular};
use crate::util::hash::sha256_bytes;
use serde_json::{Map, Value};
use std::sync::Arc;

// ---------------------------------------------------------------- vocabulary

/// One action of a `kind: device` proposal: Layer 6's closed vocabulary (DEV §3, L6 §12).
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    InterfaceUpsert {
        device_id: String,
        kind: String,
        params: Map<String, Value>,
    },
    InterfaceRemove {
        name: String,
    },
    PostureSet {
        share_instance: Option<bool>,
        enable_transport: Option<bool>,
    },
    RegionSet {
        region: String,
    },
    Identify {
        device_id: String,
    },
    ServiceRestart {
        service_id: String,
    },
}

impl Action {
    /// The vocabulary name.
    pub fn name(&self) -> &'static str {
        match self {
            Action::InterfaceUpsert { .. } => "rns.interface.upsert",
            Action::InterfaceRemove { .. } => "rns.interface.remove",
            Action::PostureSet { .. } => "rns.posture.set",
            Action::RegionSet { .. } => "radio.region.set",
            Action::Identify { .. } => "identify",
            Action::ServiceRestart { .. } => "service.restart",
        }
    }

    /// Parse one `{"action": name, …args}` (unknown fields refused; `null`
    /// counts as absent, as the agent writes it).
    pub fn parse(v: &Value) -> Result<Action, Refusal> {
        let obj = v
            .as_object()
            .ok_or_else(|| Refusal::Bad("an action must be an object".into()))?;
        let name = obj
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| Refusal::Bad("an action needs a string \"action\"".into()))?;
        let allowed: &[&str] = match name {
            "rns.interface.upsert" => &["device_id", "type", "params"],
            "rns.interface.remove" => &["name"],
            "rns.posture.set" => &["share_instance", "enable_transport"],
            "radio.region.set" => &["region"],
            "identify" => &["device_id"],
            "service.restart" => &["service_id"],
            other => return Err(Refusal::Unsupported(shown(other))),
        };
        for (k, val) in obj {
            if k != "action" && !val.is_null() && !allowed.contains(&k.as_str()) {
                return Err(Refusal::Bad(format!("{name} has no field {:?}", shown(k))));
            }
        }
        let get = |k: &str| obj.get(k).filter(|v| !v.is_null());
        let text = |k: &str, max: usize| -> Result<String, Refusal> {
            let s = get(k)
                .and_then(Value::as_str)
                .ok_or_else(|| Refusal::Bad(format!("{name} needs a string {k:?}")))?;
            if s.is_empty() || s.len() > max || s.chars().any(char::is_control) {
                return Err(Refusal::Bad(format!("{name}: {k} is not acceptable")));
            }
            Ok(s.to_string())
        };
        let device = |k: &str| -> Result<String, Refusal> {
            let id = text(k, 64)?;
            if !valid_id(&id) {
                return Err(Refusal::Bad(format!("{name}: {k} is not a device id")));
            }
            Ok(id)
        };
        Ok(match name {
            "rns.interface.upsert" => {
                let params = get("params")
                    .and_then(Value::as_object)
                    .cloned()
                    .ok_or_else(|| Refusal::Bad("rns.interface.upsert needs \"params\"".into()))?;
                Action::InterfaceUpsert {
                    device_id: device("device_id")?,
                    kind: text("type", 64)?,
                    params,
                }
            }
            "rns.interface.remove" => Action::InterfaceRemove {
                name: text("name", interfaces::MAX_NAME_BYTES)?,
            },
            "rns.posture.set" => {
                let flag = |k: &str| -> Result<Option<bool>, Refusal> {
                    match get(k) {
                        None => Ok(None),
                        Some(Value::Bool(b)) => Ok(Some(*b)),
                        Some(_) => Err(Refusal::Bad(format!("rns.posture.set: {k} is a boolean"))),
                    }
                };
                let (s, e) = (flag("share_instance")?, flag("enable_transport")?);
                if s.is_none() && e.is_none() {
                    return Err(Refusal::Bad(
                        "rns.posture.set needs share_instance and/or enable_transport".into(),
                    ));
                }
                Action::PostureSet {
                    share_instance: s,
                    enable_transport: e,
                }
            }
            "radio.region.set" => Action::RegionSet {
                region: text("region", 32)?,
            },
            "identify" => Action::Identify {
                device_id: device("device_id")?,
            },
            _ => {
                let id = text("service_id", 32)?;
                if !id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                {
                    return Err(Refusal::Bad(
                        "service.restart: service_id is not an id".into(),
                    ));
                }
                Action::ServiceRestart { service_id: id }
            }
        })
    }

    /// The device action of a typed one (§7.2), whose fields are bounded no wider than
    /// [`Action::parse`]'s; `None`: it is not one of the four.
    pub fn of(typed: &Typed) -> Option<Action> {
        Some(match typed {
            Typed::InterfaceUpsert {
                device_id,
                kind,
                params,
            } => Action::InterfaceUpsert {
                device_id: device_id.as_str().into(),
                kind: kind.as_str().into(),
                params: params.as_map().clone(),
            },
            Typed::InterfaceRemove { name } => Action::InterfaceRemove {
                name: name.as_str().into(),
            },
            Typed::PostureSet(p) => Action::PostureSet {
                share_instance: p.share_instance,
                enable_transport: p.enable_transport,
            },
            Typed::RegionSet { region } => Action::RegionSet {
                region: region.as_str().into(),
            },
            _ => return None,
        })
    }

    /// The action and its target, for a log line.
    pub fn summary(&self) -> String {
        match self {
            Action::InterfaceUpsert { device_id, .. } => format!("{} {device_id}", self.name()),
            Action::InterfaceRemove { name } => format!("{} {}", self.name(), shown(name)),
            Action::RegionSet { region } => format!("{} {}", self.name(), shown(region)),
            Action::Identify { device_id } => format!("{} {device_id}", self.name()),
            Action::ServiceRestart { service_id } => format!("{} {service_id}", self.name()),
            Action::PostureSet { .. } => self.name().to_string(),
        }
    }
}

// ---------------------------------------------------------------- the action

/// What the device actions act through: one per node, the applier's.
pub struct DeviceHost {
    pub spine: Arc<Spine>,
    pub probe: Arc<dyn ApplyProbe>,
    pub devices: Arc<dyn DeviceLookup>,
    pub cfg: ApplierConfig,
}

impl DeviceHost {
    /// The facts a proposal's first action is planned against.
    pub fn facts(&self) -> Facts<'_> {
        Facts {
            interfaces: self.spine.file(),
            interfaces_locked: self.spine.read_only(),
            category: self.spine.category(),
            devices: &*self.devices,
        }
    }
}

/// An action resolved against the facts.
#[derive(Debug, Clone)]
enum Step {
    Upsert(Interface),
    Remove(String),
    Posture {
        share_instance: Option<bool>,
        enable_transport: Option<bool>,
    },
    Region(String),
}

/// One of the four device actions, for one attempt (module doc).
pub struct DeviceAction {
    host: Arc<DeviceHost>,
    action: Action,
    /// What `plan()` resolved.
    step: Option<Step>,
    /// What the spine did, which the probe reads first.
    applied: Option<Applied>,
}

impl DeviceAction {
    /// `action` over `host`. A one-shot is refused by its plan.
    pub fn new(host: &Arc<DeviceHost>, action: Action) -> Self {
        DeviceAction {
            host: Arc::clone(host),
            action,
            step: None,
            applied: None,
        }
    }

    /// Check the action against `facts` and resolve it: the step, and the file as it would leave it.
    fn resolve(&self, facts: &Facts) -> Result<(Step, InterfacesFile), Refusal> {
        let mut sim = facts.interfaces.clone();
        let step = match &self.action {
            Action::Identify { .. } | Action::ServiceRestart { .. } => {
                return Err(Refusal::Unsupported(self.action.name().into()))
            }
            _ if facts.interfaces_locked => return Err(Refusal::Locked),
            Action::InterfaceUpsert {
                device_id,
                kind,
                params,
            } => {
                if kind != UPSERT_TYPE {
                    return Err(Refusal::Bad(format!(
                        "a device interface is an {UPSERT_TYPE} (not {:?})",
                        shown(kind)
                    )));
                }
                let port = facts.devices.serial_port(device_id).map_err(|e| match e {
                    TargetError::NotFound => Refusal::NotFound(format!("no device {device_id}")),
                    TargetError::NotOffered(why) => {
                        Refusal::Bad(format!("device {device_id}: {why}"))
                    }
                    TargetError::Busy { port, owner } => Refusal::Busy(PortBusy {
                        port: port_key(&port),
                        owner: Owner {
                            task: owner,
                            since_tick: 0,
                        },
                    }),
                })?;
                let key = port_key(&port);
                let name = sim
                    .interfaces
                    .iter()
                    .find(|i| {
                        i.kind == IfKind::RNode
                            && (i.device.as_deref() == Some(device_id.as_str())
                                || i.port.as_deref().map(port_key).as_deref() == Some(key.as_str()))
                    })
                    .map(|i| i.name.clone())
                    .unwrap_or_else(|| format!("RNode {}", &device_id[..8.min(device_id.len())]));
                let entry = Interface {
                    name: name.clone(),
                    owner: IfOwner::Rnsd,
                    kind: IfKind::RNode,
                    device: Some(device_id.clone()),
                    port: Some(port),
                    region: None,
                    uplink: None,
                    params: toml_params(params)?,
                };
                sim.upsert(entry.clone());
                sim.check_proposal(&name).map_err(invalid)?;
                Step::Upsert(entry)
            }
            Action::InterfaceRemove { name } => {
                let i = sim.interface(name).ok_or_else(|| {
                    Refusal::NotFound(format!("no interface named {:?}", shown(name)))
                })?;
                if i.owner != IfOwner::Rnsd {
                    return Err(Refusal::Bad(
                        "the Meshtastic binding is removed by forgetting its board".into(),
                    ));
                }
                let stored = i.name.clone();
                sim.remove(&stored);
                sim.validate().map_err(invalid)?;
                Step::Remove(stored)
            }
            Action::PostureSet {
                share_instance,
                enable_transport,
            } => {
                if let Some(s) = share_instance {
                    sim.posture.share_instance = *s;
                }
                if let Some(e) = enable_transport {
                    sim.posture.enable_transport = Some(*e);
                }
                sim.validate().map_err(invalid)?;
                Step::Posture {
                    share_instance: *share_instance,
                    enable_transport: *enable_transport,
                }
            }
            Action::RegionSet { region } => {
                if interfaces::region(region).is_none() {
                    return Err(Refusal::Bad(format!(
                        "region {:?} is not in the region table",
                        shown(region)
                    )));
                }
                sim.radio.region = Some(region.clone());
                sim.validate().map_err(invalid)?;
                Step::Region(region.clone())
            }
        };
        Ok((step, sim))
    }

    /// Poll `rnstatus` until `verdict` takes a reading or the window closes.
    async fn listed(
        &self,
        verdict: impl Fn(&[InterfaceFacts]) -> Result<(), String>,
    ) -> Result<(), String> {
        let verdict = &verdict;
        self.until(|| async move { verdict(&self.reading().await?) })
            .await
    }

    async fn reading(&self) -> Result<Vec<InterfaceFacts>, String> {
        let facts = self.host.probe.interfaces().await;
        facts.map_err(|e| format!("rnstatus: {e}"))
    }

    async fn until<F, Fut>(&self, check: F) -> Result<(), String>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<(), String>>,
    {
        let cfg = self.host.cfg;
        probe_until(cfg.probe_window, cfg.probe_interval, check).await
    }

    async fn probed(&self, step: &Step, applied: &Applied) -> Result<(), String> {
        let failed = applied.failures.first().cloned();
        match step {
            Step::Upsert(entry) => {
                let n = &entry.name;
                let early = applied
                    .left_out
                    .iter()
                    .find(|l| l.name.eq_ignore_ascii_case(n))
                    .map(|l| format!("not rendered: {}", l.reason))
                    .or(failed);
                if let Some(e) = early {
                    return Err(e);
                }
                self.listed(
                    |facts| match facts.iter().find(|f| f.name.eq_ignore_ascii_case(n)) {
                        Some(f) if f.up => Ok(()),
                        Some(_) => Err(format!("interface {n:?} is down")),
                        None => Err(format!("rnsd does not list interface {n:?}")),
                    },
                )
                .await
            }
            Step::Remove(n) => {
                if let Some(e) = failed {
                    return Err(e);
                }
                self.listed(|facts| {
                    if facts.iter().any(|f| f.name.eq_ignore_ascii_case(n)) {
                        Err(format!("rnsd still lists interface {n:?}"))
                    } else {
                        Ok(())
                    }
                })
                .await
            }
            Step::Posture { .. } => {
                if let Some(e) = failed {
                    return Err(e);
                }
                if applied.diff.is_empty() {
                    return Ok(());
                }
                let sharing = self.host.spine.file().posture.share_instance;
                let probe = &self.host.probe;
                self.until(|| async move {
                    if !probe.rnsd_running() {
                        return Err("rnsd is not running".to_string());
                    }
                    if sharing {
                        let facts = self.reading().await?;
                        if !facts.iter().any(|f| f.kind == "Shared Instance" && f.up) {
                            return Err("the shared instance is not up".to_string());
                        }
                    }
                    if !probe.helpers_attached().await {
                        return Err("a helper did not re-attach".to_string());
                    }
                    Ok(())
                })
                .await
            }
            Step::Region(region) => {
                let probe = &self.host.probe;
                self.until(|| async move {
                    match probe.file_region().await? {
                        Some(r) if r == *region => Ok(()),
                        _ => Err("interfaces.toml does not hold the region".to_string()),
                    }
                })
                .await
            }
        }
    }
}

impl engine::Action for DeviceAction {
    fn name(&self) -> &'static str {
        self.action.name()
    }

    fn plan(&mut self, facts: &Facts) -> Plan {
        let (step, after) = match self.resolve(facts) {
            Ok(r) => r,
            Err(why) => return Plan::refused(why),
        };
        let before = &facts.interfaces;
        let routes = |f: &InterfacesFile| f.posture.enable_transport_for(facts.category);
        let removes_capability = match &step {
            Step::Remove(_) => true,
            Step::Posture { .. } => {
                (before.posture.share_instance && !after.posture.share_instance)
                    || (routes(before) && !routes(&after))
            }
            Step::Upsert(_) | Step::Region(_) => false,
        };
        self.step = Some(step);
        Plan {
            diff: Diff::Interfaces {
                before: Box::new(before.clone()),
                after: Box::new(after),
            },
            preflight: Ok(()),
            reach: Reach::None,
            removes_capability,
            evicts: 0,
        }
    }

    fn snapshot(&self) -> BoxFut<'_, Bytes> {
        let spine = &self.host.spine;
        Box::pin(async move { spine.settled(|| Snapshot::take(spine).encode()).await })
    }

    fn apply(&mut self) -> BoxFut<'_, Result<(), NotApplied>> {
        Box::pin(async move {
            let Some(step) = self.step.clone() else {
                return Err(NotApplied {
                    why: "not_applied: the action was not planned".into(),
                    wrote: false,
                });
            };
            let done = self.host.spine.update(move |f| match step {
                Step::Upsert(entry) => f.upsert(entry),
                Step::Remove(name) => {
                    f.remove(&name);
                }
                Step::Posture {
                    share_instance,
                    enable_transport,
                } => {
                    if let Some(s) = share_instance {
                        f.posture.share_instance = s;
                    }
                    if let Some(e) = enable_transport {
                        f.posture.enable_transport = Some(e);
                    }
                }
                Step::Region(region) => f.radio.region = Some(region),
            });
            self.applied = Some(done.await.map_err(|e| NotApplied {
                why: format!("not_applied: {e}"),
                wrote: saved_anyway(&e),
            })?);
            Ok(())
        })
    }

    fn probe(&self) -> BoxFut<'_, Result<(), String>> {
        Box::pin(async move {
            match (&self.step, &self.applied) {
                (Some(step), Some(applied)) => self.probed(step, applied).await,
                _ => Err("nothing was applied".into()),
            }
        })
    }

    /// Through the spine (which detaches, attaches back or restarts again), then the TOML bytes put
    /// back byte-exact. A note when `rns/config` does not match its snapshot afterwards.
    fn restore(&self, snapshot: Bytes) -> BoxFut<'_, Restored> {
        Box::pin(async move {
            let Snapshot { file, toml, config } = Snapshot::decode(&snapshot)?;
            let spine = &self.host.spine;
            let res = spine.update(move |f| *f = file).await;
            if let Err(e) = &res {
                if !saved_anyway(e) {
                    // nothing was saved: the file on disk and in memory still
                    // agree, so the bytes are not touched either
                    return Err(e.to_string());
                }
            }
            let layout = spine.layout();
            let path = interfaces::path(&layout.state_dir());
            if let Some(bytes) = &toml {
                if whole(&path, interfaces::MAX_FILE_BYTES).as_ref() != Some(bytes) {
                    atomic_write(&path, bytes, 0o600)
                        .map_err(|e| format!("interfaces.toml not restored: {e:#}"))?;
                }
            }
            if let Err(e) = res {
                return Err(format!("interfaces.toml restored, but {e}"));
            }
            Ok(config_note(layout, &config))
        })
    }

    /// `interfaces.toml` as it was (the file the daemon held where its bytes could not be loaded),
    /// then `rns/config` rendered from it as the start itself renders it. A newer release's files are
    /// left alone.
    fn restore_cold(layout: &DaemonLayout, snapshot: &[u8]) -> Restored {
        let Snapshot { file, toml, config } = Snapshot::decode(snapshot)?;
        let state = layout.state_dir();
        let path = interfaces::path(&state);
        if matches!(interfaces::read(&path), Err(LoadError::Newer(_))) {
            return Err(Refusal::Locked.to_string());
        }
        let bytes = match toml.filter(|b| parsed(b).is_some()) {
            Some(b) => b,
            None => interfaces::to_text(&file)
                .map_err(|e| e.to_string())?
                .into_bytes(),
        };
        interfaces::ensure_dir(&state, false)
            .and_then(|()| atomic_write(&path, &bytes, 0o600))
            .map_err(|e| format!("interfaces.toml not restored: {e:#}"))?;
        if config::should_regenerate(layout) {
            config::write_if_changed(layout)
                .map_err(|e| format!("interfaces.toml restored, but rns/config is not: {e:#}"))?;
        }
        Ok(config_note(layout, &config))
    }
}

// ---------------------------------------------------------------- the snapshot

/// The form of a snapshot's bytes: this byte, then three fields (`file`, `toml`, `config`), each 0
/// when absent, else 1, its length (u32, big-endian) and its bytes.
const SNAPSHOT_V1: u8 = 1;

/// What the device actions put back (module doc).
struct Snapshot {
    /// `interfaces.toml` as the daemon held it.
    file: InterfacesFile,
    /// Its bytes on disk; `None`: no file of at most [`interfaces::MAX_FILE_BYTES`].
    toml: Option<Vec<u8>>,
    /// The SHA-256 of `rns/config`; `None`: no such file.
    config: Option<String>,
}

impl Snapshot {
    fn take(spine: &Spine) -> Snapshot {
        let layout = spine.layout();
        Snapshot {
            file: spine.file(),
            toml: whole(
                &interfaces::path(&layout.state_dir()),
                interfaces::MAX_FILE_BYTES,
            ),
            config: config_hash(layout),
        }
    }

    fn encode(&self) -> Bytes {
        // the file is spelled out only where the bytes on disk do not say it; one that has no text
        // leaves an empty field, which no restore takes
        let on_disk = self.toml.as_deref().and_then(parsed);
        let file = (on_disk.as_ref() != Some(&self.file))
            .then(|| interfaces::to_text(&self.file).unwrap_or_default());
        let mut out = vec![SNAPSHOT_V1];
        for field in [
            file.as_deref().map(str::as_bytes),
            self.toml.as_deref(),
            self.config.as_deref().map(str::as_bytes),
        ] {
            match field {
                None => out.push(0),
                Some(b) => {
                    out.push(1);
                    out.extend_from_slice(&(b.len() as u32).to_be_bytes());
                    out.extend_from_slice(b);
                }
            }
        }
        out
    }

    /// Strict: every length checked before it is read, no byte left over, and a file that loads.
    fn decode(bytes: &[u8]) -> Result<Snapshot, String> {
        let broken = || "the snapshot does not read".to_string();
        let rest = bytes.strip_prefix(&[SNAPSHOT_V1]).ok_or_else(broken)?;
        let (file, rest) = field(rest, interfaces::MAX_FILE_BYTES).ok_or_else(broken)?;
        let (toml, rest) = field(rest, interfaces::MAX_FILE_BYTES).ok_or_else(broken)?;
        let (config, rest) = field(rest, 64).ok_or_else(broken)?;
        if !rest.is_empty() {
            return Err(broken());
        }
        Ok(Snapshot {
            file: file.or(toml).and_then(parsed).ok_or_else(broken)?,
            toml: toml.map(<[u8]>::to_vec),
            config: config.map(|c| String::from_utf8_lossy(c).into_owned()),
        })
    }
}

/// One field of a snapshot, of at most `max` bytes, and what follows it.
fn field(b: &[u8], max: u64) -> Option<(Option<&[u8]>, &[u8])> {
    match b.split_first()? {
        (0, rest) => Some((None, rest)),
        (1, rest) => {
            let (len, rest) = rest.split_first_chunk::<4>()?;
            let len = u32::from_be_bytes(*len);
            if u64::from(len) > max {
                return None;
            }
            let (body, rest) = rest.split_at_checked(len as usize)?;
            Some((Some(body), rest))
        }
        _ => None,
    }
}

/// `interfaces.toml`'s bytes as the daemon would load them.
fn parsed(bytes: &[u8]) -> Option<InterfacesFile> {
    interfaces::parse(std::str::from_utf8(bytes).ok()?).ok()
}

/// A regular file of at most `max` bytes, whole.
fn whole(path: &std::path::Path, max: u64) -> Option<Vec<u8>> {
    read_regular(path, max).ok().map(|(bytes, _)| bytes)
}

fn config_hash(layout: &DaemonLayout) -> Option<String> {
    whole(&config::config_path(layout), config::MAX_CONFIG_BYTES).map(|b| sha256_bytes(&b))
}

fn config_note(layout: &DaemonLayout, before: &Option<String>) -> Option<String> {
    (config_hash(layout) != *before)
        .then(|| "rns/config was re-rendered and differs from its snapshot".to_string())
}

// ---------------------------------------------------------------- helpers

/// `Spine::update` saved `interfaces.toml` before it failed (the render or
/// the `rns/config` write failed): the change is on disk and must be undone.
fn saved_anyway(e: &SpineError) -> bool {
    matches!(
        e,
        SpineError::Write(_) | SpineError::Kept(_) | SpineError::NewerConfig
    )
}

/// JSON params (flat strings, numbers, booleans) → the entry's TOML table.
fn toml_params(params: &Map<String, Value>) -> Result<toml::Table, Refusal> {
    let mut out = toml::Table::new();
    for (k, v) in params {
        let tv = match v {
            Value::Bool(b) => toml::Value::Boolean(*b),
            Value::Number(n) => match (n.as_i64(), n.as_f64()) {
                (Some(i), _) => toml::Value::Integer(i),
                (None, Some(f)) if f.is_finite() => toml::Value::Float(f),
                _ => return Err(Refusal::Bad(format!("params.{} is not a number", shown(k)))),
            },
            Value::String(s) => toml::Value::String(s.clone()),
            _ => {
                return Err(Refusal::Bad(format!(
                    "params.{} must be a string, number or boolean",
                    shown(k)
                )))
            }
        };
        out.insert(k.clone(), tv);
    }
    Ok(out)
}

fn invalid(e: Invalid) -> Refusal {
    match e {
        Invalid::NoRegion(name) => Refusal::RegionUnset(name),
        other => Refusal::Bad(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_convert_flat_only() {
        let m: Map<String, Value> = serde_json::from_str(
            r#"{"frequency":869525000,"airtime_limit_long":1.5,"flow_control":false,"id_callsign":"N0CALL"}"#,
        )
        .unwrap();
        let t = toml_params(&m).unwrap();
        assert_eq!(t["frequency"], toml::Value::Integer(869_525_000));
        assert_eq!(t["airtime_limit_long"], toml::Value::Float(1.5));
        let nested: Map<String, Value> = serde_json::from_str(r#"{"x":{"y":1}}"#).unwrap();
        assert!(toml_params(&nested).is_err());
        assert_eq!(
            Refusal::RegionUnset("R".into()).problem().body()["reason_code"],
            "region_unset"
        );
    }
}
