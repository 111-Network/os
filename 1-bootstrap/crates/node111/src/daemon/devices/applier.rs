//! The narrow apply → verify → undo cut (`os/6-transport/README.md` §12
//! "Proposals" and its table; D17 #7, P4; DEV §3 "Apply loop: snapshot →
//! apply → probe within 30 s → keep or revert, result written to the
//! proposal. Unknown action = refused, never best-effort").
//!
//! A `kind: device` proposal carries one JSON object `{"why", "actions":
//! [{"action": name, …args}]}` (`4-interface/api/openapi.yaml`
//! `Proposal.kind`). [`ApplierRequest::from_body`] parses it against the
//! closed vocabulary:
//!
//! | Action | Apply (through `Spine::update`, never a render or restart of our own) | Probe within [`PROBE_WINDOW`] (monotonic) |
//! |---|---|---|
//! | `rns.interface.upsert {device_id, type, params}` | the RNode entry for the device's port is written (a region must be in effect: else refused `region_unset`), the spine renders and `rnstatus --attach`es it | the interface is listed by `rnstatus` **and up** (an RNode that cannot open shows down while rnsd runs: that is a revert) |
//! | `rns.interface.remove {name}` | the entry is dropped, the spine `--detach`es it | absent from `rnstatus` |
//! | `rns.posture.set {share_instance?, enable_transport?}` | the spine renders, stops the helper(s), restarts rnsd, starts the helper(s) | rnsd up, the shared instance listed and up (when sharing), the helpers re-attached |
//! | `radio.region.set {region}` | `[radio] region` written (acceptance is the user's confirmation) | the file re-parses with that region; no radio effect by itself |
//! | `identify {device_id}` | the consented identify ([`OneShots::identify`]) | — (nothing to revert) |
//! | `service.restart {service_id}` | a supervised child restarts ([`OneShots::restart`], `409 not_supervised` otherwise) | — |
//!
//! `meshtastic.set`, `ble.pair`, `ble.forget`, `firmware.flash` and any
//! other name are refused `409 unsupported_action` before anything is
//! written; so is a malformed action (`400`).
//!
//! **The loop.** Every action of a proposal is first checked against a copy
//! of the file as the earlier actions leave it (a region set by an earlier
//! action counts for a later upsert); a refusal there writes nothing and the
//! proposal stays open. Then the decision record is written **pending**
//! (`applied: {pending: true}`, the Layer 5 §15 pattern; in the node-state store,
//! `os/8-storage/README.md` §2.4 rule 5) before the first effect, and per action: **snapshot** (`interfaces.toml` and
//! `rns/config` bytes plus the parsed file) → **apply** → **probe** →
//! **keep**, or **revert** (the snapshot restored through the spine — which
//! `--detach`es / `--attach`es back or restarts rnsd again — and the TOML
//! bytes put back byte-exact). The first action that is not kept stops the
//! proposal (later ones are `skipped`); the result `{applied, reverted,
//! reason, actions}` replaces the pending record. A crash mid-apply leaves
//! the pending record on disk: the proposal reads decided and is **never
//! applied a second time** (a retry is `409 already_decided`).
//!
//! One proposal applies at a time on a node: the lock is Layer 9's node-wide
//! one ([`NodeLock`], `os/9-evolution/README.md` §7.4), held here from before
//! the plan to the finished record. Nothing here runs on a timer: the probe
//! polls only inside an accepted apply.
//!
//! **Behind Layer 9's trait (its §7.1, row D19).** The four applied actions
//! live in `N/heal/actions/device.rs`, with the vocabulary ([`Action`]), the
//! snapshot and the restores, behind the engine's trait (`N/heal/engine.rs`);
//! what stays here is the proposal: its body, its refusals and problems, the
//! two one-shots, the decision record, the order of its actions and the words
//! of its report.
//!
//! **Daemon wiring (task C1).** `N/mod.rs` builds the production applier
//! once the spine, the rnsd child and the components exist and inserts it
//! into `ApiState` ext:
//! `api.insert_ext(Applier::production(&api, transport.spine(),
//! transport.control().map(|c| Arc::new(c) as Arc<dyn RnsdChild>),
//! Some(Arc::new(components.clone()) as Arc<dyn HelperCheck>)))`. The
//! device proposal accept arm in `N/dashboard/api_v1/proposals.rs` then
//! calls, after its own checks (kind, node stamp, the agent bearer refused):
//!
//! ```ignore
//! let applier = api.ext::<Arc<devices::applier::Applier>>()?;
//! let req = devices::applier::ApplierRequest::from_body(&p.id, &p.body)?; // BodyError::problem()
//! let report = devices::applier::apply(&applier, req).await?;             // ApplyError::problem()
//! // 200 with the proposal; `report` is what the decision record holds
//! ```

use super::registry::{DeviceRegistry, TargetError};
use super::MAX_FACT;
use crate::daemon::components::consent::ProblemWith;
use crate::daemon::components::registry::ComponentState;
use crate::daemon::components::Components;
use crate::daemon::dashboard::api_v1::proposals::{self, BeginError};
use crate::daemon::dashboard::api_v1::relay::{state_service, store_unavailable};
use crate::daemon::dashboard::api_v1::Problem;
use crate::daemon::dashboard::ApiState;
pub use crate::daemon::heal::actions::device::Action;
use crate::daemon::heal::actions::device::{DeviceAction, DeviceHost};
use crate::daemon::heal::actions::Hosts;
use crate::daemon::heal::engine::{self, NodeLock, Outcome};
use crate::daemon::ports::PortBusy;
use crate::daemon::services::ServiceId;
use crate::daemon::state::service::{ServiceError, StateService};
use crate::daemon::state::StateError;
use crate::daemon::transport::interfaces;
use crate::daemon::transport::posture::{RnsdChild, Spine};
use crate::daemon::transport::rnstatus::InterfaceFacts;
use axum::http::StatusCode;
use serde::Serialize;
use serde_json::{json, Value};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Weak};
use std::time::Duration;

/// How long a probe may take to see the change (§12: "within 30 s").
pub const PROBE_WINDOW: Duration = Duration::from_secs(30);
/// Pause between probe readings.
pub const PROBE_INTERVAL: Duration = Duration::from_secs(1);
/// Actions in one proposal (the agent's ceiling too).
pub const MAX_ACTIONS: usize = 8;
/// Largest device proposal body parsed (checked before the parse).
pub const MAX_BODY: usize = 16 * 1024;
/// The four applied actions (§12).
pub const APPLIED_ACTIONS: [&str; 4] = [
    "rns.interface.upsert",
    "rns.interface.remove",
    "rns.posture.set",
    "radio.region.set",
];
/// The two one-shot actions (§12).
pub const ONE_SHOT_ACTIONS: [&str; 2] = ["identify", "service.restart"];
/// Vocabulary entries refused `unsupported_action` (§12).
pub const REFUSED_ACTIONS: [&str; 4] =
    ["meshtastic.set", "ble.pair", "ble.forget", "firmware.flash"];
/// The only stanza type a device upsert writes in v1.
pub const UPSERT_TYPE: &str = "RNodeInterface";

/// A boxed `Send` future (object-safe async hooks without a macro crate).
pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

// ---------------------------------------------------------------- refusals

/// Untrusted text in a message: control characters dropped, ≤ 64 chars.
pub(crate) fn shown(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(MAX_FACT)
        .collect()
}

/// Why an action (or a proposal) was refused before anything was applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// Not one of the six actions applied here (`409 unsupported_action`).
    Unsupported(String),
    /// A human's or a `device` proposal's action in a repair or a peer's fix
    /// (`409 unsupported_action`; `os/9-evolution/README.md` §7.2 †).
    NotInRepair(String),
    /// A malformed or unacceptable action (`400 bad_request`).
    Bad(String),
    /// An RNode entry with no region in effect (`400`, `reason_code:
    /// region_unset`; D17 #10: a human sets the region first).
    RegionUnset(String),
    /// The device or the interface does not exist (`404`).
    NotFound(String),
    /// The device's port has another owner (`409 port_busy`).
    Busy(PortBusy),
    /// `interfaces.toml` belongs to a newer release (`409 settings_locked`).
    Locked,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Unsupported(n) => write!(
                f,
                "{n:?} is not applied by 111d (supported: {}, {})",
                APPLIED_ACTIONS.join(", "),
                ONE_SHOT_ACTIONS.join(", ")
            ),
            Refusal::NotInRepair(n) => write!(
                f,
                "{n:?} is a person's or a device proposal's change; a repair or a fix never makes it"
            ),
            Refusal::Bad(e) | Refusal::NotFound(e) => f.write_str(e),
            Refusal::RegionUnset(name) => write!(
                f,
                "interface {name:?}: no radio region is set; a human sets it first"
            ),
            Refusal::Busy(b) => b.fmt(f),
            Refusal::Locked => {
                f.write_str("interfaces.toml belongs to a newer 111 release; nothing is changed")
            }
        }
    }
}

impl Refusal {
    /// The contract problem.
    pub fn problem(&self) -> ProblemWith {
        let detail = self.to_string();
        match self {
            Refusal::Unsupported(_) | Refusal::NotInRepair(_) => ProblemWith::new(
                Problem::new(
                    StatusCode::CONFLICT,
                    "unsupported_action",
                    "This change is not applied by the node.",
                )
                .detail(detail),
            ),
            Refusal::Bad(_) => ProblemWith::new(
                Problem::new(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    "The proposed change was refused.",
                )
                .detail(detail),
            ),
            Refusal::RegionUnset(_) => ProblemWith::new(
                Problem::new(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    "Set the radio region first.",
                )
                .detail(detail),
            )
            .with("reason_code", Value::from("region_unset")),
            Refusal::NotFound(_) => ProblemWith::new(
                Problem::new(StatusCode::NOT_FOUND, "not_found", "Nothing by that name.")
                    .detail(detail),
            ),
            Refusal::Busy(b) => ProblemWith::new(b.problem()),
            Refusal::Locked => ProblemWith::new(
                Problem::new(
                    StatusCode::CONFLICT,
                    "settings_locked",
                    "The transport settings are read-only here.",
                )
                .detail(detail),
            ),
        }
    }
}

/// Why a device proposal body could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BodyError {
    /// Not one JSON object `{"why", "actions": [..]}` (`502 upstream_error`:
    /// the agent wrote something the contract does not allow).
    Shape(String),
    /// An action was refused (its problem).
    Refused(Refusal),
}

impl BodyError {
    pub fn problem(&self) -> ProblemWith {
        match self {
            BodyError::Shape(e) => ProblemWith::new(
                Problem::new(
                    StatusCode::BAD_GATEWAY,
                    "upstream_error",
                    "The proposal is not a device proposal 111d can read.",
                )
                .detail(e.clone()),
            ),
            BodyError::Refused(r) => r.problem(),
        }
    }
}

/// What C1's accept arm hands the applier: the proposal id and its actions.
#[derive(Debug, Clone, PartialEq)]
pub struct ApplierRequest {
    /// `^[A-Za-z0-9_-]{1,128}$` (the decision record's name).
    pub proposal_id: String,
    pub actions: Vec<Action>,
}

/// `^[A-Za-z0-9_-]{1,128}$` (the proposals' id rule).
fn valid_proposal_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl ApplierRequest {
    /// A request over already-parsed actions (1..=[`MAX_ACTIONS`]).
    pub fn new(proposal_id: &str, actions: Vec<Action>) -> Result<Self, Refusal> {
        if !valid_proposal_id(proposal_id) {
            return Err(Refusal::Bad("not a proposal id".into()));
        }
        if actions.is_empty() || actions.len() > MAX_ACTIONS {
            return Err(Refusal::Bad(format!(
                "a device proposal holds 1 to {MAX_ACTIONS} actions"
            )));
        }
        Ok(ApplierRequest {
            proposal_id: proposal_id.to_string(),
            actions,
        })
    }

    /// Parse a `kind: device` body (module doc; size checked first).
    pub fn from_body(proposal_id: &str, body: &str) -> Result<Self, BodyError> {
        if body.len() > MAX_BODY {
            return Err(BodyError::Shape(format!(
                "the body is over {MAX_BODY} bytes"
            )));
        }
        let v: Value = serde_json::from_str(body)
            .map_err(|_| BodyError::Shape("the body is not one JSON object".into()))?;
        let obj = v
            .as_object()
            .ok_or_else(|| BodyError::Shape("the body is not one JSON object".into()))?;
        if obj.keys().any(|k| k != "why" && k != "actions") {
            return Err(BodyError::Shape(
                "the body has keys besides why and actions".into(),
            ));
        }
        if !obj.get("why").is_some_and(Value::is_string) {
            return Err(BodyError::Shape("the body has no why".into()));
        }
        let list = obj
            .get("actions")
            .and_then(Value::as_array)
            .ok_or_else(|| BodyError::Shape("the body has no actions list".into()))?;
        let actions = list
            .iter()
            .map(Action::parse)
            .collect::<Result<Vec<_>, _>>()
            .map_err(BodyError::Refused)?;
        Self::new(proposal_id, actions).map_err(BodyError::Refused)
    }
}

// ---------------------------------------------------------------- results

/// One action's result in the decision record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActionResult {
    pub action: String,
    /// Applied and kept (a one-shot: ran).
    pub applied: bool,
    /// Applied, the probe failed, the snapshot restored.
    pub reverted: bool,
    /// Not reached: an earlier action was not kept.
    pub skipped: bool,
    /// Why it was not kept (stable words first: `probe_failed`, …).
    pub reason: Option<String>,
    /// A one-shot's answer (identify: the family found).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
}

/// The whole result (`applied` in the decision record).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApplyReport {
    /// Every action applied and kept.
    pub applied: bool,
    /// Some action was reverted.
    pub reverted: bool,
    /// The first reason an action was not kept.
    pub reason: Option<String>,
    pub actions: Vec<ActionResult>,
}

/// Why nothing (or not all) was applied, as the accept arm answers it.
#[derive(Debug, Clone)]
pub enum ApplyError {
    /// A decision record exists (a retry, or a crash mid-apply): never a
    /// second apply (`409 already_decided`).
    AlreadyDecided,
    /// Refused before anything was written (the proposal stays open).
    Refused(Refusal),
    /// A one-shot refused before any effect (the proposal stays open).
    OneShot(ProblemWith),
    /// The decision record could not be written (`500`).
    Record(String),
    /// The node-state store that holds the decision records is unavailable, with why: nothing
    /// was applied (`503 store_unavailable`; Layer 8 §2.4 rule 5).
    Unavailable(String),
}

impl ApplyError {
    pub fn problem(&self) -> ProblemWith {
        match self {
            ApplyError::AlreadyDecided => ProblemWith::new(Problem::new(
                StatusCode::CONFLICT,
                "already_decided",
                "This proposal was already decided.",
            )),
            ApplyError::Refused(r) => r.problem(),
            ApplyError::OneShot(p) => p.clone(),
            ApplyError::Record(e) => ProblemWith::new(
                Problem::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "The decision could not be saved.",
                )
                .detail(e.clone()),
            ),
            ApplyError::Unavailable(why) => ProblemWith::new(store_unavailable(why.clone())),
        }
    }
}

// ---------------------------------------------------------------- seams

/// Why a one-shot did not complete.
#[derive(Debug, Clone)]
pub enum OneShotError {
    /// Nothing happened (busy, not offered, not supervised, rate limited):
    /// the proposal reopens with this problem.
    Refused(ProblemWith),
    /// It ran and failed (recorded as not applied).
    Failed(String),
}

/// The two one-shots (§12). Production: [`DaemonOneShots`].
pub trait OneShots: Send + Sync {
    fn identify<'a>(&'a self, device_id: &'a str) -> BoxFut<'a, Result<Value, OneShotError>>;
    fn restart<'a>(&'a self, service_id: &'a str) -> BoxFut<'a, Result<Value, OneShotError>>;
}

/// What the probes read. Production: [`SpineProbe`].
pub trait ApplyProbe: Send + Sync {
    /// One `rnstatus` reading (`Err`: no answer, with why).
    fn interfaces(&self) -> BoxFut<'_, Result<Vec<InterfaceFacts>, String>>;
    /// The rnsd child runs.
    fn rnsd_running(&self) -> bool;
    /// Every helper that depends on rnsd is back (the posture probe).
    fn helpers_attached(&self) -> BoxFut<'_, bool>;
    /// `interfaces.toml` re-read from disk: its `[radio] region` (`Err`:
    /// it does not re-parse).
    fn file_region(&self) -> BoxFut<'_, Result<Option<String>, String>>;
}

/// The helpers that hang off rnsd (S4 components). `Components`
/// implements it: every enabled dependant of `transport` is `running`.
pub trait HelperCheck: Send + Sync {
    fn attached(&self) -> BoxFut<'_, bool>;
}

impl HelperCheck for Components {
    fn attached(&self) -> BoxFut<'_, bool> {
        Box::pin(async move {
            for id in self.dependants(ServiceId::Transport).await {
                match self.status(&id).await {
                    Some(s) if s.state == ComponentState::Running => {}
                    _ => return false,
                }
            }
            true
        })
    }
}

/// The device → port lookup an upsert needs. `DeviceRegistry` implements it.
pub trait DeviceLookup: Send + Sync {
    fn serial_port(&self, device_id: &str) -> Result<String, TargetError>;
}

impl DeviceLookup for DeviceRegistry {
    fn serial_port(&self, device_id: &str) -> Result<String, TargetError> {
        self.serial_port_for(device_id)
    }
}

/// Where the decision is recorded (the Layer 5 `applied: {pending: true}`
/// pattern). Production: [`DecisionFile`].
pub trait DecisionRecord: Send + Sync {
    /// Record the acceptance with `applied: {pending: true}`:
    /// [`ApplyError::AlreadyDecided`] when a decision already exists,
    /// [`ApplyError::Unavailable`] or [`ApplyError::Record`] when it cannot be written.
    fn begin(&self, proposal_id: &str) -> Result<(), ApplyError>;
    /// Replace the pending record with the result.
    fn finish(&self, proposal_id: &str, applied: &Value) -> Result<(), String>;
    /// Remove the pending record (a refusal before any effect).
    fn reopen(&self, proposal_id: &str);
}

/// The decision record in the node-state store (`agent/decisions`; Layer 8 §2.4 rule 5, where this
/// type keeps its name), through the three calls the proposals route writes with
/// (`proposals::{begin, complete, reopen}` over J9's): a present record is a decision, never a
/// second apply.
pub struct DecisionFile {
    /// `None`: no store was started, which reads as unavailable.
    svc: Option<StateService>,
}

impl DecisionFile {
    pub fn new(svc: StateService) -> Self {
        DecisionFile { svc: Some(svc) }
    }

    /// The daemon's node-state store (`state::start` runs before the applier is built, `N/mod.rs`).
    pub fn production(api: &ApiState) -> Self {
        DecisionFile {
            svc: state_service(api),
        }
    }
}

impl DecisionRecord for DecisionFile {
    fn begin(&self, proposal_id: &str) -> Result<(), ApplyError> {
        let Some(svc) = &self.svc else {
            return Err(ApplyError::Unavailable(
                "The node-state store was not started.".into(),
            ));
        };
        match proposals::begin(svc, proposal_id, "accepted") {
            Ok(_) => Ok(()),
            Err(BeginError::Store(ServiceError::AlreadyDecided)) => Err(ApplyError::AlreadyDecided),
            Err(BeginError::Store(ServiceError::State(StateError::Unavailable(r)))) => {
                Err(ApplyError::Unavailable(r.to_string()))
            }
            Err(e) => Err(ApplyError::Record(e.to_string())),
        }
    }

    fn finish(&self, proposal_id: &str, applied: &Value) -> Result<(), String> {
        match &self.svc {
            Some(svc) => proposals::complete(svc, proposal_id, applied).map_err(|e| e.to_string()),
            None => Err("no node-state store".into()),
        }
    }

    fn reopen(&self, proposal_id: &str) {
        if let Some(svc) = &self.svc {
            proposals::reopen(svc, proposal_id, "its first action was refused");
        }
    }
}

/// The production probe: `rnstatus` through the spine, the rnsd child, the
/// components.
pub struct SpineProbe {
    spine: Arc<Spine>,
    rnsd: Option<Arc<dyn RnsdChild>>,
    helpers: Option<Arc<dyn HelperCheck>>,
}

impl SpineProbe {
    pub fn new(
        spine: Arc<Spine>,
        rnsd: Option<Arc<dyn RnsdChild>>,
        helpers: Option<Arc<dyn HelperCheck>>,
    ) -> Self {
        SpineProbe {
            spine,
            rnsd,
            helpers,
        }
    }
}

impl ApplyProbe for SpineProbe {
    /// One reading through the spine's [`Rnstatus`](crate::daemon::transport::rnstatus::Rnstatus),
    /// which (fix wave FA1, §11) starts no rnstatus until the supervised
    /// rnsd holds the shared-instance socket and answers `NotOwned`
    /// instead: the probe loop (`Applier::probe_until`) keeps polling every
    /// [`PROBE_INTERVAL`] for the ownership to appear and reverts only when
    /// the window ends — no rnstatus of ours can become the instance while
    /// a restarted rnsd starts.
    fn interfaces(&self) -> BoxFut<'_, Result<Vec<InterfaceFacts>, String>> {
        Box::pin(async move {
            let rn = self.spine.rnstatus();
            tokio::task::spawn_blocking(move || rn.read())
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())
        })
    }

    fn rnsd_running(&self) -> bool {
        self.rnsd.as_ref().is_some_and(|c| c.running())
    }

    fn helpers_attached(&self) -> BoxFut<'_, bool> {
        Box::pin(async move {
            match &self.helpers {
                Some(h) => h.attached().await,
                None => true,
            }
        })
    }

    fn file_region(&self) -> BoxFut<'_, Result<Option<String>, String>> {
        Box::pin(async move {
            let path = interfaces::path(&self.spine.layout().state_dir());
            tokio::task::spawn_blocking(move || interfaces::read(&path))
                .await
                .map_err(|e| e.to_string())?
                .map(|f| f.radio.region)
                .map_err(|e| format!("interfaces.toml does not re-parse: {e}"))
        })
    }
}

/// The production one-shots: the identify orchestrator in `ApiState` ext
/// (consent = the acceptance) and a restart of the children 111d supervises
/// for the service (`services::Supervised`, as `POST /services/{id}/restart`).
pub struct DaemonOneShots {
    api: Weak<ApiState>,
}

impl DaemonOneShots {
    pub fn new(api: &Arc<ApiState>) -> Self {
        DaemonOneShots {
            api: Arc::downgrade(api),
        }
    }

    fn api(&self) -> Result<Arc<ApiState>, OneShotError> {
        self.api.upgrade().ok_or_else(|| {
            OneShotError::Refused(ProblemWith::new(Problem::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "internal",
                "The node is shutting down.",
            )))
        })
    }
}

impl OneShots for DaemonOneShots {
    fn identify<'a>(&'a self, device_id: &'a str) -> BoxFut<'a, Result<Value, OneShotError>> {
        Box::pin(async move {
            use super::identify::{Consent, Identify, IdentifyError};
            let api = self.api()?;
            let Some(ident) = api.ext::<Arc<Identify>>() else {
                return Err(OneShotError::Refused(ProblemWith::new(Problem::new(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    "Identify is not available on this node.",
                ))));
            };
            // the step runs to completion in its own task (a dropped request
            // must not leave a child running or a port claimed)
            let id = device_id.to_string();
            let a2 = Arc::clone(&api);
            let run = tokio::spawn(async move { ident.run(&a2, &id, Consent::Given).await });
            match run.await {
                Ok(Ok(report)) => Ok(json!({
                    "firmware": report.record.firmware,
                    "steps": report.steps.iter().map(|s| s.line()).collect::<Vec<_>>(),
                })),
                Ok(Err(e @ (IdentifyError::Inconclusive(_) | IdentifyError::Stopped(_)))) => {
                    Err(OneShotError::Failed(e.to_string()))
                }
                Ok(Err(e)) => Err(OneShotError::Refused(ProblemWith::new(e.problem()))),
                Err(e) => Err(OneShotError::Failed(format!(
                    "the identify step failed: {e}"
                ))),
            }
        })
    }

    fn restart<'a>(&'a self, service_id: &'a str) -> BoxFut<'a, Result<Value, OneShotError>> {
        Box::pin(async move {
            let api = self.api()?;
            let Some(sid) = ServiceId::parse(service_id) else {
                return Err(OneShotError::Refused(ProblemWith::new(
                    Problem::new(StatusCode::NOT_FOUND, "not_found", "No such service.")
                        .detail(shown(service_id)),
                )));
            };
            // the route's own path (C4 review minor): supervised children only, the
            // primary child decides (stopped for good, at shutdown, is not
            // supervised), the restart runs in the background and is logged there
            crate::daemon::dashboard::api_v1::services::restart_service(&api, sid)
                .map_err(|p| OneShotError::Refused(ProblemWith::new(p)))
        })
    }
}

// ---------------------------------------------------------------- applier

/// Timing (tests shorten it).
#[derive(Debug, Clone, Copy)]
pub struct ApplierConfig {
    pub probe_window: Duration,
    pub probe_interval: Duration,
}

impl Default for ApplierConfig {
    fn default() -> Self {
        ApplierConfig {
            probe_window: PROBE_WINDOW,
            probe_interval: PROBE_INTERVAL,
        }
    }
}

/// One action of a proposal, planned.
enum Step {
    Identify(String),
    Restart(String),
    /// Applied, probed, kept or taken back ([`engine::attempt`]).
    Typed(Box<dyn engine::Action>),
}

/// The applier (module doc). Shared as `Arc<Applier>` in `ApiState` ext.
pub struct Applier {
    host: Arc<DeviceHost>,
    one_shots: Arc<dyn OneShots>,
    record: Arc<dyn DecisionRecord>,
    one: Arc<NodeLock>,
}

/// C1's call from the device proposal accept arm (module doc).
pub async fn apply(applier: &Applier, req: ApplierRequest) -> Result<ApplyReport, ApplyError> {
    applier.apply(req).await
}

/// [`Applier::apply`] in a task of its own that the caller awaits (V5-1, §12 "snapshot →
/// apply → probe within 30 s → keep or revert"): the loop owns everything it needs, so a
/// caller that goes away mid-apply (an HTTP client that disconnects, which drops the
/// handler's future) never cancels it between the apply and the revert — the probe and
/// the revert run to the end and the decision record is finished either way. The probe
/// window bounds the task. A task that panicked answers [`ApplyError::Record`].
pub async fn apply_detached(
    applier: Arc<Applier>,
    req: ApplierRequest,
) -> Result<ApplyReport, ApplyError> {
    joined(tokio::spawn(async move { applier.apply(req).await }).await)
}

/// [`Applier::apply_unrecorded`] in a task of its own that the caller awaits (V5-1, as
/// [`apply_detached`]).
pub async fn apply_unrecorded_detached(
    applier: Arc<Applier>,
    actions: Vec<Action>,
) -> Result<ApplyReport, ApplyError> {
    joined(tokio::spawn(async move { applier.apply_unrecorded(actions).await }).await)
}

fn joined(
    r: Result<Result<ApplyReport, ApplyError>, tokio::task::JoinError>,
) -> Result<ApplyReport, ApplyError> {
    r.unwrap_or_else(|e| Err(ApplyError::Record(format!("the apply task failed: {e}"))))
}

impl Applier {
    pub fn new(
        spine: Arc<Spine>,
        probe: Arc<dyn ApplyProbe>,
        devices: Arc<dyn DeviceLookup>,
        one_shots: Arc<dyn OneShots>,
        record: Arc<dyn DecisionRecord>,
        cfg: ApplierConfig,
    ) -> Arc<Self> {
        Arc::new(Applier {
            host: Arc::new(DeviceHost {
                spine,
                probe,
                devices,
                cfg,
            }),
            one_shots,
            record,
            one: Arc::default(),
        })
    }

    /// The node-wide lock (`os/9-evolution/README.md` §7.4), for an apply that is not this one's.
    pub fn node_lock(&self) -> Arc<NodeLock> {
        Arc::clone(&self.one)
    }

    /// What the typed actions act through on this node (`N/heal/actions/mod.rs`).
    pub fn hosts(&self) -> Hosts {
        Hosts {
            device: Arc::clone(&self.host),
        }
    }

    /// The production applier (module doc, "Daemon wiring"): the registry
    /// from `api` ext, [`DaemonOneShots`], [`DecisionFile`], [`SpineProbe`].
    /// `None` without a device registry.
    pub fn production(
        api: &Arc<ApiState>,
        spine: Arc<Spine>,
        rnsd: Option<Arc<dyn RnsdChild>>,
        helpers: Option<Arc<dyn HelperCheck>>,
    ) -> Option<Arc<Self>> {
        let reg = api.ext::<Arc<DeviceRegistry>>()?;
        Some(Self::new(
            Arc::clone(&spine),
            Arc::new(SpineProbe::new(spine, rnsd, helpers)),
            reg,
            Arc::new(DaemonOneShots::new(api)),
            Arc::new(DecisionFile::production(api)),
            ApplierConfig::default(),
        ))
    }

    /// Apply a device proposal (module doc).
    pub async fn apply(&self, req: ApplierRequest) -> Result<ApplyReport, ApplyError> {
        self.run(Some(&req.proposal_id), &req.actions).await
    }

    /// Apply `actions` that are no proposal (the human's `PATCH /transport/posture`, §10,
    /// §12; FB1 item 5): the same plan, one-at-a-time lock, snapshot → apply → probe →
    /// keep-or-revert loop and report as [`Self::apply`], but no decision record is
    /// written (there is no proposal to decide, so nothing to read `already_decided`
    /// later). 1..=[`MAX_ACTIONS`] actions, else refused `400` before anything runs.
    pub async fn apply_unrecorded(&self, actions: Vec<Action>) -> Result<ApplyReport, ApplyError> {
        if actions.is_empty() || actions.len() > MAX_ACTIONS {
            return Err(ApplyError::Refused(Refusal::Bad(format!(
                "a change holds 1 to {MAX_ACTIONS} actions"
            ))));
        }
        self.run(None, &actions).await
    }

    /// The loop of [`Self::apply`] (`Some(id)`: the decision record of proposal `id` is
    /// written pending first and finished last) and [`Self::apply_unrecorded`] (`None`).
    async fn run(&self, id: Option<&str>, actions: &[Action]) -> Result<ApplyReport, ApplyError> {
        let _one = self.one.hold().await;
        let plan = self.plan(actions).map_err(ApplyError::Refused)?;
        let label = id.unwrap_or("an unrecorded change");
        if let Some(id) = id {
            self.record.begin(id)?;
        }
        let mut results: Vec<ActionResult> = Vec::new();
        let mut stopped = false;
        for (action, step) in actions.iter().zip(plan) {
            if stopped {
                results.push(ActionResult {
                    action: action.name().into(),
                    applied: false,
                    reverted: false,
                    skipped: true,
                    reason: Some("skipped: an earlier action was not kept".into()),
                    result: None,
                });
                continue;
            }
            let r = match self.run_one(step).await {
                Ok(r) => r,
                Err(problem) => {
                    if results.is_empty() {
                        // the first action refused before any effect: the
                        // proposal reopens, nothing was applied
                        if let Some(id) = id {
                            self.record.reopen(id);
                        }
                        return Err(ApplyError::OneShot(problem));
                    }
                    ActionResult {
                        action: action.name().into(),
                        applied: false,
                        reverted: false,
                        skipped: false,
                        reason: Some(format!(
                            "refused: {}",
                            problem
                                .problem
                                .detail
                                .as_deref()
                                .unwrap_or(problem.problem.code)
                        )),
                        result: None,
                    }
                }
            };
            let r = ActionResult {
                action: action.name().into(),
                ..r
            };
            if !r.applied {
                stopped = true;
                eprintln!(
                    "111 applier: {}: {} not kept: {}",
                    label,
                    action.summary(),
                    r.reason.as_deref().unwrap_or("?")
                );
            }
            results.push(r);
        }
        let report = ApplyReport {
            applied: results.iter().all(|r| r.applied),
            reverted: results.iter().any(|r| r.reverted),
            reason: results.iter().find_map(|r| r.reason.clone()),
            actions: results,
        };
        if let Some(id) = id {
            let applied = serde_json::to_value(&report).unwrap_or(Value::Null);
            if let Err(e) = self.record.finish(id, &applied) {
                // applied once and recorded as accepted: the record keeps saying
                // pending, and a retry is still already_decided
                eprintln!(
                    "111 applier: {id}: applied, but the decision record still reads pending: {e}"
                );
            }
        }
        Ok(report)
    }

    /// Resolve and check every action against a copy of the file as the
    /// earlier actions leave it (nothing written).
    fn plan(&self, actions: &[Action]) -> Result<Vec<Step>, Refusal> {
        let mut facts = self.host.facts();
        let mut out = Vec::new();
        for a in actions {
            out.push(match a {
                Action::Identify { device_id } => Step::Identify(device_id.clone()),
                Action::ServiceRestart { service_id } => Step::Restart(service_id.clone()),
                _ => {
                    let mut action = DeviceAction::new(&self.host, a.clone());
                    let plan = engine::Action::plan(&mut action, &facts);
                    plan.preflight?;
                    facts.follow(plan.diff);
                    Step::Typed(Box::new(action))
                }
            });
        }
        Ok(out)
    }

    /// One planned action (`Err`: a one-shot refused before any effect).
    async fn run_one(&self, step: Step) -> Result<ActionResult, ProblemWith> {
        let (ran, failed) = match step {
            Step::Typed(mut action) => return Ok(attempted(engine::attempt(&mut *action).await)),
            Step::Identify(id) => (self.one_shots.identify(&id).await, "identify_failed"),
            Step::Restart(id) => (self.one_shots.restart(&id).await, "restart_failed"),
        };
        match ran {
            Ok(v) => Ok(ActionResult {
                applied: true,
                result: Some(v),
                ..not_kept(None)
            }),
            Err(OneShotError::Refused(p)) => Err(p),
            Err(OneShotError::Failed(e)) => Ok(not_kept(Some(format!("{failed}: {e}")))),
        }
    }
}

/// An action that was not kept, and why (its name is the caller's to fill in).
fn not_kept(reason: Option<String>) -> ActionResult {
    ActionResult {
        action: String::new(),
        applied: false,
        reverted: false,
        skipped: false,
        reason,
        result: None,
    }
}

/// An attempt's outcome in the words of the report.
fn attempted(outcome: Outcome) -> ActionResult {
    match outcome {
        Outcome::Kept => ActionResult {
            applied: true,
            ..not_kept(None)
        },
        Outcome::NotApplied(why) => not_kept(Some(why)),
        Outcome::Reverted { why, note } => ActionResult {
            reverted: true,
            ..not_kept(Some(match note {
                Some(n) => format!("probe_failed: {why} (reverted; {n})"),
                None => format!("probe_failed: {why} (reverted)"),
            }))
        },
        Outcome::RevertFailed { why, error } => {
            not_kept(Some(format!("probe_failed: {why}; revert_failed: {error}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_vocabulary_is_closed() {
        let parse = |s: &str| Action::parse(&serde_json::from_str(s).unwrap());
        assert_eq!(
            parse(r#"{"action":"rns.interface.remove","name":"Roof"}"#).unwrap(),
            Action::InterfaceRemove {
                name: "Roof".into()
            }
        );
        assert_eq!(
            parse(r#"{"action":"rns.posture.set","share_instance":null,"enable_transport":false}"#)
                .unwrap(),
            Action::PostureSet {
                share_instance: None,
                enable_transport: Some(false)
            }
        );
        for refused in REFUSED_ACTIONS {
            let e = parse(&format!(r#"{{"action":"{refused}"}}"#)).unwrap_err();
            assert!(matches!(e, Refusal::Unsupported(_)), "{refused}: {e:?}");
            let p = e.problem();
            assert_eq!(
                (p.problem.status, p.problem.code),
                (409, "unsupported_action")
            );
        }
        assert!(matches!(
            parse(r#"{"action":"shell.exec","cmd":"rm"}"#).unwrap_err(),
            Refusal::Unsupported(_)
        ));
        for bad in [
            r#"{"action":"rns.posture.set"}"#,
            r#"{"action":"rns.posture.set","share_instance":"yes"}"#,
            r#"{"action":"rns.interface.remove","name":"x","extra":1}"#,
            r#"{"action":"identify","device_id":"../../etc"}"#,
            r#"{"action":"service.restart","service_id":"Agent!"}"#,
            r#"{"action":"rns.interface.upsert","device_id":"abcd1234","type":"RNodeInterface"}"#,
            r#"{"action":"radio.region.set","region":""}"#,
            r#""identify""#,
            r#"{"device_id":"abcd1234"}"#,
        ] {
            assert!(matches!(parse(bad), Err(Refusal::Bad(_))), "{bad}");
        }
    }

    #[test]
    fn bodies_are_one_object_with_why_and_actions() {
        let ok = r#"{"why":"identify this radio once (a consented probe)","actions":[{"action":"identify","device_id":"abcd1234abcd1234"}]}"#;
        let r = ApplierRequest::from_body("prop-1", ok).unwrap();
        assert_eq!(r.actions.len(), 1);
        for (body, shape) in [
            ("not json", true),
            ("[]", true),
            (r#"{"actions":[]}"#, true),
            (r#"{"why":"x","actions":{}}"#, true),
            (r#"{"why":"x","actions":[],"more":1}"#, true),
            (r#"{"why":"x","actions":[]}"#, false),
            (
                r#"{"why":"x","actions":[{"action":"ble.pair","mac":"00"}]}"#,
                false,
            ),
        ] {
            let e = ApplierRequest::from_body("prop-1", body).unwrap_err();
            assert_eq!(matches!(e, BodyError::Shape(_)), shape, "{body}: {e:?}");
        }
        let nine = format!(
            r#"{{"why":"x","actions":[{}]}}"#,
            [r#"{"action":"identify","device_id":"abcd1234"}"#; 9].join(",")
        );
        assert!(ApplierRequest::from_body("prop-1", &nine).is_err());
        assert!(ApplierRequest::from_body("../x", ok).is_err());
        assert_eq!(
            BodyError::Shape("x".into()).problem().problem.code,
            "upstream_error"
        );
    }
}
