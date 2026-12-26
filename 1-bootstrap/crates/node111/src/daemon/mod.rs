//! `111 daemon` — the node kernel: tokio supervision tree (systemd/runit are thin
//! Restart=always wrappers, never the supervisor of record), watchdog heartbeat,
//! dashboard, updater, KB server, conditional rnsd child.
//!
//! Layer 6 (`os/6-transport/README.md` §2, §4, §5, §11; task C1) is wired by
//! [`start_layer6`]: the bridge core with the compiled-in Meshtastic adapter
//! registered (enabled in the core only while its client runs, i.e. while
//! service `meshtastic` is LIVE — B3's rule), the optional components and
//! their runner, the transport spine's routes, all in `ApiState` ext. Nothing
//! of it spawns a task, timer or listener: the bridge has no recv task until
//! an adapter is enabled, and the daemon's existing 2 s tick drives
//! [`Layer6::tick_once`] (`Bridge::tick_once` returns at once with nothing
//! enabled; AGENTS.md: the Raspberry Pi is the floor).
//!
//! W1 (the open wiring of C1): the LXMF helper's seam is registered
//! ([`register_lxmf`]: before its child starts, the helper's Reticulum client
//! config is written with rnsd's `rpc_key` and its run arguments computed;
//! once it runs, `LxmfAdapter` attaches to its piped stdio and is enabled in
//! the core), and the core's Nearby sink feeds `GET /nearby` (the
//! `reticulum` sources, `dashboard::api_v1::nearby::BridgeNearby`).
//! Registration spawns nothing either: with the component disabled no task,
//! child, listener or file of the helper exists.
//!
//! W3 (§7, §14): the Delta Chat network's two components are registered the
//! same way ([`register_deltachat`]: Madmail's prepare hook writes the relay's
//! loopback-only first config; the core's settles and renders the relay for
//! its bind and requires its IMAP listener; the factory attaches
//! `DeltaChatAdapter` to the running core), and [`Layer6::resume`] runs
//! `Components::resume_enabled_with`'s one dependency-ordered loop. Nothing of
//! either component exists while both are off.

pub mod bridge;
pub mod carrier;
pub mod components;
pub mod dashboard;
pub mod datasets;
pub mod devices;
pub mod fabric;
pub mod heal;
pub mod health;
pub mod housekeeping;
pub mod intelligence;
pub mod kb;
pub mod meshtastic;
pub mod origin;
mod pace;
pub mod panels;
pub mod ports;
pub mod registry;
pub mod relay;
pub mod services;
pub mod state;
pub mod storage;
pub mod supervise;
pub mod transport;
pub mod updater;
pub mod watchdog;

use crate::install::categorize::{categorize, Classification, Refusal};
use crate::install::probe::{self, Env, Facts};
use crate::probation::{Journal, Watch};
use dashboard::{ApiState, DashboardState, ErrorState, OfferState, SharedState};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

/// Runtime layout resolved once at daemon start.
#[derive(Debug, Clone)]
pub struct DaemonLayout {
    /// Node root: $NODE111_ROOT or /var/lib/111.
    pub root: PathBuf,
    /// Config dir: /etc/111 (host) — under Termux a sibling of root.
    pub etc: PathBuf,
}

impl DaemonLayout {
    /// The layout the daemon runs with (`$NODE111_ROOT` or `/var/lib/111`; the config dir
    /// `/etc/111` on a host, a sibling of the root under Termux or `$NODE111_ROOT`); also
    /// `111 update --from`'s (Layer 7 §9.2).
    pub fn production() -> DaemonLayout {
        DaemonLayout {
            root: crate::util::paths::root(),
            etc: if cfg!(target_os = "android") || std::env::var("NODE111_ROOT").is_ok() {
                crate::util::paths::root().join("etc")
            } else {
                PathBuf::from("/etc/111")
            },
        }
    }

    pub fn state_dir(&self) -> PathBuf {
        self.root.join("state")
    }
    pub fn identity_dir(&self) -> PathBuf {
        self.root.join("identity")
    }
    pub fn current_release(&self) -> PathBuf {
        self.root.join("current")
    }
}

/// Parse `/etc/111/env`-style KEY=VALUE files (comments + blanks skipped).
pub fn parse_env_file(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let (k, v) = l.split_once('=')?;
            Some((k.trim().to_string(), v.trim().to_string()))
        })
        .collect()
}

/// Load node config from `<etc>/env` (missing file = empty config, not an error).
pub fn load_env(etc: &Path) -> anyhow::Result<Vec<(String, String)>> {
    match std::fs::read_to_string(etc.join("env")) {
        Ok(text) => Ok(parse_env_file(&text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

/// Category re-probe (daemon start + udev trigger, spec §Detection): collect
/// facts, reclassify, persist facts.json (best-effort write — probing must not
/// kill the daemon).
pub fn reprobe(env: &dyn Env, layout: &DaemonLayout) -> (Facts, Result<Classification, Refusal>) {
    let facts = probe::collect(env);
    let class = categorize(&facts);
    if let Ok(class) = &class {
        let _ = probe::write_facts_json(&layout.state_dir().join("facts.json"), &facts, class);
    }
    (facts, class)
}

/// SIGTERM → SIGKILL grace for each supervised child on daemon shutdown (and
/// for a dashboard per-service restart).
pub const CHILD_STOP_GRACE: Duration = Duration::from_secs(5);

/// Release version currently linked (basename of `current`).
fn current_version(layout: &DaemonLayout) -> String {
    crate::update_helper::current_version(layout).unwrap_or_else(|| "unknown".into())
}

/// Read the offer stub (state/offer.json) into dashboard shape.
fn read_offer(layout: &DaemonLayout) -> Option<OfferState> {
    let text = std::fs::read_to_string(layout.state_dir().join("offer.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    Some(OfferState {
        tier: v["tier"].as_str()?.to_string(),
        state: v["state"].as_str()?.to_string(),
    })
}

/// Probation monitor (daemon side, spec §Updates): while a journal of `release`, the one that runs, is
/// pending, sustained-green (60s) ⇒ drop `health-confirmed.json`; sustained-red ⇒
/// drop `revert-request.json` (READY-but-503). The root helper acts on both. Only once the daemon is
/// READY: its components are green long before its stores are open, and a release that hangs or dies in
/// between would call itself healthy.
async fn probation_monitor(
    _ready: watchdog::Ready,
    layout: DaemonLayout,
    state: SharedState,
    release: String,
) {
    let path = layout.state_dir().join("update.json");
    let mut watch = Watch::default();
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    loop {
        tick.tick().await;
        let journal = Journal::read(&path).ok().flatten();
        let green = health::evaluate(&state.read().unwrap().components) == health::HealthStatus::Ok;
        let now = std::time::Instant::now();
        let Some(signal) = watch.look(journal.as_ref(), &release, green, now) else {
            continue;
        };
        if let Err(e) = signal.send(&layout.state_dir(), &release, &rfc3339_now()) {
            eprintln!("111 daemon: {}: {e:#}", signal.file());
        }
    }
}

fn rfc3339_now() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "unknown".into())
}

// ---------------------------------------------------------------- Layer 6 wiring

/// §3 domain tag of the 32-byte key the bridge derives conversation ids under (the
/// Meshtastic channel ids: a keyed BLAKE2b over the name and a keyed PSK digest).
pub const BRIDGE_CONV_TAG: &[u8] = b"111/bridge-conv/v1";

/// The bridge's conversation-id key from the identity's private keyset bytes (`sign seed
/// ‖ X25519 scalar`), derived the way the Mode S store secret is
/// (`fabric::sealer::store_secret_from`): keyed BLAKE2b-256 with the X25519 half as the
/// key over [`BRIDGE_CONV_TAG`]. Nothing new is persisted; the identity is the only
/// secret. `None` only if the MAC refuses its key (it never does for 32 bytes).
pub fn bridge_conv_key(private_keyset: &[u8; 64]) -> Option<zeroize::Zeroizing<[u8; 32]>> {
    use blake2::digest::consts::U32;
    use blake2::digest::{FixedOutput, KeyInit, Update};
    use zeroize::Zeroize;
    let mut mac =
        <blake2::Blake2bMac<U32> as KeyInit>::new_from_slice(&private_keyset[32..64]).ok()?;
    Update::update(&mut mac, BRIDGE_CONV_TAG);
    let mut out = mac.finalize_fixed();
    let mut key = zeroize::Zeroizing::new([0u8; 32]);
    key.copy_from_slice(&out);
    out.zeroize();
    Some(key)
}

/// What [`start_layer6`] wires.
pub struct Layer6Parts {
    pub api: Arc<ApiState>,
    pub fabric: Arc<fabric::FabricHandle>,
    pub ports: Arc<ports::PortTable>,
    /// The daemon tick stamped on port claims (never wall clock).
    pub tick: Arc<dyn Fn() -> u64 + Send + Sync>,
    /// The transport spine and its `rnstatus` facts cache (`None`: tests without one).
    pub transport: Option<(
        Arc<transport::posture::Spine>,
        Arc<transport::rnstatus::FactsCache>,
    )>,
    /// The Meshtastic bridge client (`None` without an identity: no conversation key).
    pub mesh_client: Option<Arc<meshtastic::client::MeshtasticAdapter>>,
    /// `python3` and a venv's pip for the components (blocking).
    pub cmd: Arc<dyn crate::util::run::Runner>,
}

/// The Layer 6 parts of a running daemon (module doc).
pub struct Layer6 {
    pub bridge: Arc<bridge::Bridge>,
    pub components: components::Components,
    pub mesh_client: Option<Arc<meshtastic::client::MeshtasticAdapter>>,
    /// Set first by [`Layer6::shutdown`] (C1-bounce F2): the daemon tick is detached and
    /// keeps running until the process exits, and the Meshtastic client still reads
    /// `running()` until `meshtastic.stop_and_wait`, which comes after the fabric is
    /// closed — a pass in that window must not re-enable the adapter.
    stopping: AtomicBool,
    /// Held by a whole [`Layer6::tick_once`] pass and by [`Layer6::shutdown`], so a pass
    /// already past the `stopping` check finishes before the adapters are disabled.
    pass: tokio::sync::Mutex<()>,
}

/// How long [`Layer6::resume`] lets an adapter's health check run before attaching it
/// anyway (FB1). A resumed Delta Chat account is already configured, so its first
/// handshake is a few loopback JSON-RPC calls (`get_system_info`, the account's state):
/// well under a second on a Pi; 2 s caps what one resumed network adds to the daemon's
/// start (the route's enable waits the whole `Setup::handshake_timeout`, 240 s, which
/// covers a first configuration against the relay).
pub const RESUME_ATTACH_BOUND: Duration = Duration::from_secs(2);

/// Build the bridge core, the optional components and the transport routes' state, and
/// insert them into `api` ext (`Arc<Bridge>`, `Components`, `Arc<TransportApi>`,
/// `Arc<ComponentAdapters>`). Spawns nothing (module doc); the supervised children the
/// components depend on are read from `api`'s `Supervised` ext when they are asked for.
pub fn start_layer6(p: Layer6Parts) -> Layer6 {
    use dashboard::api_v1::{bridge::ComponentAdapters, transport::TransportApi};
    let root = p.api.layout.root.clone();
    let deps = {
        let api = Arc::downgrade(&p.api);
        let child_of = move |sid: services::ServiceId| {
            api.upgrade()?
                .ext::<Arc<services::Supervised>>()?
                .get(sid)
                .cloned()
        };
        components::ServiceDeps {
            root: root.clone(),
            child_of: Arc::new(child_of),
        }
    };
    let components = components::Components::new(
        components::ComponentsConfig::new(&root),
        components::manifest::load_embedded(),
        components::Wiring {
            cmd: p.cmd,
            ports: Arc::clone(&p.ports),
            deps: Arc::new(deps),
            tick: p.tick,
        },
    );
    let bridge = bridge::Bridge::new(bridge::BridgeConfig::new(&root), p.fabric, &p.api);
    bridge.set_components(Arc::new(components.clone()));
    if let Some((spine, facts)) = p.transport {
        // an rnsd restart stops and resumes the components that depend on it (§6)
        spine.set_restart_hooks(Arc::new(components.clone()));
        p.api.insert_ext(Arc::new(TransportApi { spine, facts }));
    }
    wire_bridge_nearby(&p.api, &bridge);
    p.api.insert_ext(Arc::clone(&bridge));
    p.api.insert_ext(components.clone());
    let adapters = Arc::new(ComponentAdapters::default());
    register_lxmf(&adapters, &p.api, &bridge);
    register_deltachat(&adapters, &p.api, &bridge);
    p.api.insert_ext(adapters);
    Layer6::new(bridge, components, p.mesh_client)
}

impl Layer6 {
    /// The parts [`start_layer6`] built (tests assemble one from their own bridge and
    /// components); not stopping.
    pub fn new(
        bridge: Arc<bridge::Bridge>,
        components: components::Components,
        mesh_client: Option<Arc<meshtastic::client::MeshtasticAdapter>>,
    ) -> Self {
        Layer6 {
            bridge,
            components,
            mesh_client,
            stopping: AtomicBool::new(false),
            pass: tokio::sync::Mutex::new(()),
        }
    }

    /// [`Layer6::shutdown`] has begun: no tick pass or resume acts any more.
    pub fn stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    /// One pass, from the daemon's existing tick (no timer of its own): the Meshtastic
    /// adapter is enabled in the bridge core while its client runs (service `meshtastic`
    /// LIVE) and the user has not switched it off, disabled otherwise; then
    /// `Bridge::tick_once`, which returns at once while nothing is enabled. A component's
    /// switch that a full disk kept from being cleared is written here. Once
    /// [`Layer6::shutdown`] has begun it does nothing (F2).
    pub async fn tick_once(&self) {
        if self.stopping() {
            return;
        }
        let _pass = self.pass.lock().await;
        if self.stopping() {
            return;
        }
        self.components.write_owed();
        if let Some(c) = &self.mesh_client {
            let net = bridge::NETWORK_MESHTASTIC;
            let want = c.running() && self.bridge.adapter_switch(net) != Some(false);
            let have = self.bridge.adapter(net).is_some();
            if want && !have {
                let adapter: Arc<dyn bridge::Adapter> = Arc::clone(c) as Arc<dyn bridge::Adapter>;
                if let Err(e) = self.bridge.enable(adapter).await {
                    eprintln!("111 bridge: meshtastic: {e}");
                }
            } else if !want && have {
                self.bridge.disable(net).await;
            }
        }
        self.bridge.tick_once().await;
    }

    /// Daemon start, after the supervised children exist: resume the components whose
    /// switch is on, and attach the adapters registered for them. The loop is
    /// `Components::resume_enabled_with`'s (W3: one place for the order — a dependency
    /// before its dependants — and the rule that the recorded acknowledgement must still
    /// match), with each enable going through `api_v1::bridge::enable_component` (the
    /// route's path) so a component's prepare hook runs before its child starts; a
    /// failure is logged and leaves that component off (its switch stays as it was).
    /// The adapters attach with their health wait bounded by [`RESUME_ATTACH_BOUND`]
    /// (FB1): a health check still pending then is no failure — the adapter is in the
    /// core and reads its own state (`adapter_down`) until Live — so a dead core never
    /// holds the daemon's start for its whole handshake timeout; a factory that fails
    /// outright is logged and its child keeps running (the route's later enable
    /// attaches it with the whole check, or refuses it).
    /// Once [`Layer6::shutdown`] has begun it does nothing (F2).
    pub async fn resume(&self, api: &ApiState) {
        if self.stopping() {
            return;
        }
        let comps = &self.components;
        let order = comps
            .resume_enabled_with(|id| async move {
                dashboard::api_v1::bridge::enable_component(api, comps, &id, None).await
            })
            .await;
        for id in order {
            if self.stopping() {
                return;
            }
            if comps.stdio(&id).await.is_some() {
                let bound = Some(RESUME_ATTACH_BOUND);
                if let Err(e) =
                    dashboard::api_v1::bridge::attach_adapter_within(api, comps, &id, bound).await
                {
                    eprintln!("111 bridge: {id}: not attached at resume: {e}");
                }
            }
        }
    }

    /// Daemon stop: `stopping` first (no later tick pass or resume re-enables anything,
    /// F2; a pass in flight is waited for), then the adapters, then the components'
    /// children.
    pub async fn shutdown(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        let _pass = self.pass.lock().await;
        for net in self.bridge.enabled() {
            self.bridge.disable(&net).await;
        }
        self.components.shutdown().await;
    }
}

/// The bridge core's Nearby sink (W1): the adapters' Nearby items (LXMF heards, the
/// `reticulum` sources) are merged into a `BridgeNearby` in `api` ext, which `GET
/// /nearby` lists after the Meshtastic module's sources; a change publishes the SSE
/// `nearby` frame. No timer, no task.
pub fn wire_bridge_nearby(api: &Arc<ApiState>, bridge: &bridge::Bridge) {
    use dashboard::api_v1::nearby;
    let heard = Arc::new(nearby::BridgeNearby::default());
    bridge.set_nearby_sink(nearby::sink(api, Arc::clone(&heard)));
    api.insert_ext(heard);
}

/// Register the LXMF helper's seam (§6, C3rs; W1) in `adapters`: a prepare hook that,
/// once the licence notice passes and before the helper starts, writes its Reticulum client
/// config ([`lxmf_client_config`]) and answers `bridge::lxmf::run_args` of the bridge's
/// announce settings (fail closed: no spine, no shared instance or no `rpc_key` refuses
/// the enable and nothing starts); its undo ([`remove_lxmf_client_config`]) for an enable
/// refused after the hook passed (C1-bounce F4); and the adapter factory that attaches `LxmfAdapter` to
/// the running component's stdio (`attach_adapter` then enables it in the core; the route
/// disables it before the child stops). Captures the API state and the bridge weakly;
/// spawns nothing.
pub fn register_lxmf(
    adapters: &dashboard::api_v1::bridge::ComponentAdapters,
    api: &Arc<ApiState>,
    bridge: &Arc<bridge::Bridge>,
) {
    use bridge::lxmf::{self, LxmfAdapter, LxmfConfig};
    use components::EnableError;
    let (api_w, bridge_w) = (Arc::downgrade(api), Arc::downgrade(bridge));
    let prepare: dashboard::api_v1::bridge::PrepareHook = Arc::new(move || {
        let (api, bridge) = (api_w.upgrade(), bridge_w.upgrade());
        Box::pin(async move {
            let stopping = || EnableError::StartFailed("the daemon is stopping".into());
            let api = api.ok_or_else(stopping)?;
            let bridge = bridge.ok_or_else(stopping)?;
            let spine = api
                .ext::<Arc<dashboard::api_v1::transport::TransportApi>>()
                .map(|t| Arc::clone(&t.spine))
                .ok_or_else(|| {
                    EnableError::RequiresUnmet(
                        "this node runs no transport spine, so rnsd's shared instance is not \
                         available to attach to"
                            .into(),
                    )
                })?;
            let root = api.layout.root.clone();
            tokio::task::spawn_blocking(move || lxmf_client_config(&spine, &root))
                .await
                .map_err(|e| {
                    EnableError::InstallFailed(format!("the config task failed: {e}"))
                })??;
            Ok(lxmf::run_args(&bridge.announce()))
        })
    });
    adapters.register_prepare(lxmf::COMPONENT_ID, prepare);
    // F4: a refused enable after a passing hook takes the client config back
    let api_w = Arc::downgrade(api);
    let unprepare: dashboard::api_v1::bridge::UnprepareHook = Arc::new(move || {
        let api = api_w.upgrade();
        Box::pin(async move {
            if let Some(api) = api {
                let root = api.layout.root.clone();
                let _ = tokio::task::spawn_blocking(move || remove_lxmf_client_config(&root)).await;
            }
        })
    });
    adapters.register_unprepare(lxmf::COMPONENT_ID, unprepare);
    let bridge_w = Arc::downgrade(bridge);
    let factory: dashboard::api_v1::bridge::AdapterFactory =
        Arc::new(move |components: components::Components| {
            let bridge = bridge_w.upgrade();
            Box::pin(async move {
                let bridge = bridge.ok_or("the bridge is stopping")?;
                let stdio = components
                    .stdio(lxmf::COMPONENT_ID)
                    .await
                    .ok_or("the lxmf component is not running")?;
                let adapter =
                    LxmfAdapter::start(stdio, LxmfConfig::from_manifests(bridge.manifests()));
                Ok(adapter as Arc<dyn bridge::Adapter>)
            })
        });
    adapters.register(lxmf::COMPONENT_ID, factory);
}

/// The LXMF helper's client config (§6 (1), §11): `share_instance = Yes`, the spine's
/// `instance_name` and rnsd's `rpc_key` under `<root>/bridge/lxmf/rns/config` (0700 / 0600,
/// `transport::config::write_client_config`; unchanged bytes are not rewritten). The key
/// is the one the spine rendered rnsd's config with, read through the non-minting
/// `Secrets::load_existing` (C1-bounce F1): nothing under rnsd's `secrets/` is minted,
/// rewritten or re-moded here — not a malformed key, not the hub IFAC passphrase (a
/// rotated key would not be rnsd's, and a component's enable never changes the spine's
/// secrets). Fails closed with the enable's problem: `requires_unmet` when rnsd does not
/// share its instance or has no key yet, `install_failed` when the key is unreadable,
/// not a regular file or malformed, or the file cannot be written. Blocking.
pub fn lxmf_client_config(
    spine: &transport::posture::Spine,
    root: &Path,
) -> Result<bool, components::EnableError> {
    use components::EnableError;
    use transport::config;
    let f = spine.file();
    if !f.posture.share_instance {
        return Err(EnableError::RequiresUnmet(
            "rnsd does not share its instance (share_instance is off), so the helper has \
             nothing to attach to"
                .into(),
        ));
    }
    let secrets = config::Secrets::load_existing(&spine.layout().root)
        .map_err(|e| {
            EnableError::InstallFailed(format!("rnsd's rpc_key could not be read: {e:#}"))
        })?
        .ok_or_else(|| {
            EnableError::RequiresUnmet(
                "rnsd has no rpc_key yet (its config was never rendered); start the \
                 transport service first"
                    .into(),
            )
        })?;
    config::write_client_config(root, &secrets, &f.posture.instance_name).map_err(|e| {
        EnableError::InstallFailed(format!(
            "the helper's client config could not be written: {e:#}"
        ))
    })
}

/// Undo [`lxmf_client_config`] after a failed enable (C1-bounce F4): the hook runs before
/// `Components::enable_with`'s `[requires]`, cache and pin checks, so an enable refused
/// there would otherwise leave a 0600 copy of rnsd's `rpc_key` on disk for a component
/// that is not installed. Removes `bridge/lxmf/rns/config`, then `bridge/lxmf/rns` and
/// `bridge/lxmf` when they are left empty (anything else there stays). Blocking; errors
/// are logged (best effort: the next enable rewrites the file).
pub fn remove_lxmf_client_config(root: &Path) {
    use transport::config;
    let path = config::client_config_path(root);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => eprintln!(
            "111 bridge: lxmf: the helper's client config {} stays: {e}",
            path.display()
        ),
    }
    let dir = config::client_dir(root);
    for d in [Some(dir.as_path()), dir.parent()].into_iter().flatten() {
        // only an empty directory goes (ENOTEMPTY / ENOENT are fine)
        let _ = std::fs::remove_dir(d);
    }
}

/// How [`register_deltachat_with`] runs the Madmail relay's one-shot CLI and how long it
/// waits (§7; `bridge::deltachat::Setup`'s knobs). [`DeltaChatWiring::production`] is
/// `Setup::new`'s defaults (the 11240–11243 block the components claim, a 20 s IMAP
/// wait, `SystemRunner`); tests move the ports and shorten the waits.
#[derive(Clone)]
pub struct DeltaChatWiring {
    /// Runs `madmail --config … --state-dir … <switch>` (blocking).
    pub cli: Arc<dyn crate::util::run::Runner>,
    pub ports: bridge::deltachat::RelayPorts,
    pub cfg: bridge::deltachat::DcConfig,
    pub listen_timeout: Duration,
}

impl DeltaChatWiring {
    /// The daemon's wiring (`Setup::new`'s defaults; nothing runs until an enable).
    pub fn production() -> Self {
        let cli: Arc<dyn crate::util::run::Runner> = Arc::new(crate::util::run::SystemRunner);
        let s = bridge::deltachat::Setup::new(
            Path::new("/"),
            bridge::deltachat::RelayBind::Loopback,
            Arc::clone(&cli),
            Arc::new(|_: &str, _: &str| false),
        );
        DeltaChatWiring {
            cli,
            ports: s.ports,
            cfg: s.cfg,
            listen_timeout: s.listen_timeout,
        }
    }

    fn setup(
        &self,
        root: &Path,
        bind: bridge::deltachat::RelayBind,
        optin: bridge::deltachat::OptIn,
    ) -> bridge::deltachat::Setup {
        let mut s = bridge::deltachat::Setup::new(root, bind, Arc::clone(&self.cli), optin);
        s.ports = self.ports;
        s.cfg = self.cfg.clone();
        s.listen_timeout = self.listen_timeout;
        s
    }
}

/// Where the Madmail relay listens (§7: "LAN-bound only while LAN sharing is on"): this
/// hub's first LAN IPv4 (`dashboard::bind::lan_ipv4s`, the order the dashboard prints)
/// while LAN sharing is effective this lifetime (`ApiState::lan_enabled`, the contract's
/// single source of truth, `settings.lan_enabled`), loopback otherwise — and loopback
/// when LAN sharing is on but no LAN address exists (fail closed).
pub fn deltachat_relay_bind(api: &ApiState) -> bridge::deltachat::RelayBind {
    use bridge::deltachat::RelayBind;
    if !api.lan_enabled {
        return RelayBind::Loopback;
    }
    dashboard::bind::lan_ipv4s()
        .first()
        .map_or(RelayBind::Loopback, |ip| RelayBind::Lan(*ip))
}

/// [`register_deltachat_with`] the daemon's wiring.
pub fn register_deltachat(
    adapters: &dashboard::api_v1::bridge::ComponentAdapters,
    api: &Arc<ApiState>,
    bridge: &Arc<bridge::Bridge>,
) {
    register_deltachat_with(adapters, api, bridge, DeltaChatWiring::production());
}

/// Register the Delta Chat network's two components (§7, §2.1; C5, W3) in `adapters`, each
/// enabled through the component route (`enable_component`, its own licence round trip):
///
/// - `madmail`'s prepare hook writes the relay's **first configuration, loopback-only**
///   whatever the LAN setting (`RelayPaths::prepare` + `write_madmail_config`, 0700 / 0600)
///   before its child starts; a relay already running keeps the configuration it runs with
///   (the idempotent enable rewrites nothing).
/// - `deltachat`'s prepare hook needs the relay running (else `requires_unmet`, the
///   components' own copy), then settles and renders it for its bind (`deltachat::relan`:
///   stopped, `push off`, federation rejected, registration open only on the LAN,
///   re-rendered, started) and requires its IMAP listener (`relay_listening`, the bounded
///   wait of `listen_timeout`) — else `start_failed` (`health_failed`) and the core does
///   not start. A core already attached in the bridge changes nothing.
/// - `deltachat`'s factory attaches `DeltaChatAdapter` to the running core's stdio
///   (`deltachat::resume`, on the bind the hook rendered), with the per-contact switch read
///   live from the bridge settings (`opt_in_from`), then waits for the core's first
///   handshake (`DeltaChatAdapter::handshake_outcome`, §2.1 rule 4; FB1): from the route
///   the whole `Setup::handshake_timeout`, and a timeout, `adapter_down`,
///   `relay_unreachable` or `relay_moved` fails the factory — the route then disables the
///   core (the relay stays) and answers `409 component_unavailable` / `health_failed`;
///   from `Layer6::resume` at most [`RESUME_ATTACH_BOUND`], after which the adapter
///   attaches whatever the outcome and reads its own state. `attach_adapter` enables it
///   in the core and the route's disable of either component detaches it first.
///
/// The bind is [`deltachat_relay_bind`]. Captures the API state and the bridge weakly;
/// spawns nothing, writes nothing (with both components off: no task, child, listener or
/// file of either).
pub fn register_deltachat_with(
    adapters: &dashboard::api_v1::bridge::ComponentAdapters,
    api: &Arc<ApiState>,
    bridge: &Arc<bridge::Bridge>,
    wiring: DeltaChatWiring,
) {
    use bridge::deltachat::{self as dc, RelayBind, RelayPaths};
    use components::EnableError;
    use dashboard::api_v1::bridge::{BoundedFactory, PrepareHook};
    fn stopping() -> EnableError {
        EnableError::StartFailed("the daemon is stopping".into())
    }
    /// An adapter state code as shown in a log line or a problem (stable words only).
    fn dc_code(code: &str) -> String {
        code.chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .take(32)
            .collect()
    }
    // the bind the core's hook last rendered the relay for (the factory's relay host)
    let bound: Arc<std::sync::Mutex<Option<RelayBind>>> = Arc::default();

    let (api_w, w) = (Arc::downgrade(api), wiring.clone());
    let relay: PrepareHook = Arc::new(move || {
        let (api, ports) = (api_w.upgrade(), w.ports);
        Box::pin(async move {
            let api = api.ok_or_else(stopping)?;
            let comps = api.ext::<components::Components>().ok_or_else(stopping)?;
            if comps.stdio(dc::RELAY_COMPONENT).await.is_some() {
                return Ok(Vec::new());
            }
            let paths = RelayPaths::of(&api.layout.root);
            tokio::task::spawn_blocking(move || {
                dc::write_madmail_config(&paths, RelayBind::Loopback, ports)
            })
            .await
            .map_err(|e| EnableError::InstallFailed(format!("the config task failed: {e}")))?
            .map_err(|e| {
                EnableError::InstallFailed(format!(
                    "the relay's configuration could not be written: {e:#}"
                ))
            })?;
            Ok(Vec::new())
        })
    });
    adapters.register_prepare(dc::RELAY_COMPONENT, relay);

    let (api_w, bridge_w, w, b) = (
        Arc::downgrade(api),
        Arc::downgrade(bridge),
        wiring.clone(),
        Arc::clone(&bound),
    );
    let core: PrepareHook = Arc::new(move || {
        let (api, bridge, w, bound) = (api_w.upgrade(), bridge_w.upgrade(), w.clone(), b.clone());
        Box::pin(async move {
            let api = api.ok_or_else(stopping)?;
            let bridge = bridge.ok_or_else(stopping)?;
            let comps = api.ext::<components::Components>().ok_or_else(stopping)?;
            if comps.stdio(dc::RPC_COMPONENT).await.is_some()
                && bridge.enabled().iter().any(|n| n == dc::NETWORK)
            {
                return Ok(Vec::new());
            }
            if comps.stdio(dc::RELAY_COMPONENT).await.is_none() {
                let title = comps
                    .get(dc::RELAY_COMPONENT)
                    .map_or("Madmail", |c| c.title.as_str());
                return Err(EnableError::RequiresUnmet(format!(
                    "it needs {title} enabled first"
                )));
            }
            let bind = deltachat_relay_bind(&api);
            let setup = w.setup(&api.layout.root, bind, dc::opt_in_from(&bridge));
            dc::relan(&comps, &setup, bind).await?;
            if !dc::relay_listening(bind, setup.ports, setup.listen_timeout).await {
                return Err(EnableError::StartFailed(format!(
                    "Madmail runs, but its IMAP listener {}:{} did not open; the Delta Chat \
                     core was not started",
                    bind.host(),
                    setup.ports.imap
                )));
            }
            *bound.lock().unwrap_or_else(|e| e.into_inner()) = Some(bind);
            Ok(Vec::new())
        })
    });
    adapters.register_prepare(dc::RPC_COMPONENT, core);

    let (api_w, bridge_w) = (Arc::downgrade(api), Arc::downgrade(bridge));
    let factory: BoundedFactory = Arc::new(
        move |comps: components::Components, wait: Option<Duration>| {
            let (api, bridge, w, bound) = (
                api_w.upgrade(),
                bridge_w.upgrade(),
                wiring.clone(),
                Arc::clone(&bound),
            );
            Box::pin(async move {
                let api = api.ok_or("the daemon is stopping")?;
                let bridge = bridge.ok_or("the bridge is stopping")?;
                let last = *bound.lock().unwrap_or_else(|e| e.into_inner());
                let bind = last.unwrap_or_else(|| deltachat_relay_bind(&api));
                let setup = w.setup(&api.layout.root, bind, dc::opt_in_from(&bridge));
                let adapter = dc::resume(&comps, &setup)
                    .await
                    .ok_or("the Delta Chat core is not running")?;
                // §2.1 rule 4 (start → health): the core's first handshake (FB1)
                let limit =
                    wait.map_or(setup.handshake_timeout, |b| b.min(setup.handshake_timeout));
                match adapter.handshake_outcome(limit).await {
                    Ok(()) => {}
                    Err(code) if wait.is_some() => eprintln!(
                        "111 bridge: deltachat: attached before its first handshake was                          Live ({}); it reads its state until then",
                        dc_code(&code)
                    ),
                    Err(code) => {
                        // the adapter goes (its tasks end with it); the route disables
                        // the core and keeps the relay
                        drop(adapter);
                        return Err(match code.as_str() {
                            "timeout" => format!(
                                "the Delta Chat core did not complete its handshake within {} s",
                                setup.handshake_timeout.as_secs()
                            ),
                            "relay_moved" => "the Delta Chat bridge account lives on another                                               relay address (LAN sharing changed); remove its                                               files and enable it again"
                                .to_string(),
                            other => format!(
                                "the Delta Chat core's handshake failed ({})",
                                dc_code(other)
                            ),
                        });
                    }
                }
                Ok(adapter as Arc<dyn bridge::Adapter>)
            })
        },
    );
    adapters.register_bounded(dc::RPC_COMPONENT, factory);
}

async fn daemon_main() -> anyhow::Result<()> {
    let layout = DaemonLayout::production();
    let env_pairs = load_env(&layout.etc)?;
    for (k, v) in &env_pairs {
        if std::env::var(k).is_err() {
            unsafe { std::env::set_var(k, v) };
        }
    }
    // Layer 8 (`os/8-storage/README.md` §13.2): `node/lock`, held for the daemon's lifetime and
    // taken before any store opens; a store verb holding it ⇒ exit 75, and the unit starts the
    // daemon again after `RestartSec=5`; a second `111d` on this root ⇒ exit 1
    let _node_lock = match storage::lock::acquire(&layout.root) {
        Ok(lock) => lock,
        Err(storage::lock::LockError::Held) => {
            eprintln!("111 daemon: a store verb is running");
            std::process::exit(75)
        }
        Err(e) => return Err(e.into()),
    };
    // Layer 9 (`os/9-evolution/README.md` §3.3 rule 5, row D12): how the last run ended, read
    // before this run's marker replaces its own; the closure is the place of the undo record's
    // reconciliation (§7.5, row D21), between the two
    let (run, start_facts) =
        heal::witness::start(&heal::witness::Places::production(&layout), |_| {});

    let version = current_version(&layout);
    let state: SharedState = Arc::new(RwLock::new(DashboardState::new(&version)));

    // identity (corruption ⇒ distinct error state, never silent re-key).
    // Layer 5 F2: the loaded identity is kept (not dropped) and handed to
    // the fabric below — the identity handle `mesh111` seals through (§1,
    // L2 §13 signer pattern); nothing else holds the keyset.
    let identity = match crate::identity::load(&layout.identity_dir()) {
        Ok(id) => {
            state.write().unwrap().node_id = Some(id.node_id_hex());
            state.write().unwrap().components.identity = true;
            Some(id)
        }
        Err(e) => {
            eprintln!("111 daemon: identity error: {e:#}");
            state.write().unwrap().error_state = Some(ErrorState {
                kind: "identity".into(),
                detail: "identity failed integrity check — `111 identity restore` required".into(),
            });
            None
        }
    };

    // Layer 6 §3: the bridge's conversation-id key (nothing new persisted)
    let conv_key = identity
        .as_ref()
        .and_then(|id| bridge_conv_key(&id.keyset().to_bytes()));

    // KB snapshot (integrity-verify at start)
    match kb::verify_current(&layout.root) {
        Ok(status) => {
            state.write().unwrap().kb = Some(status);
            state.write().unwrap().components.kb = true;
        }
        Err(e) => eprintln!("111 daemon: KB integrity: {e:#}"),
    }

    // category re-probe + floor + offer stub
    let sysenv = probe::SystemEnv;
    let (_facts, class) = reprobe(&sysenv, &layout);
    if let Ok(class) = &class {
        state.write().unwrap().category = Some(format!("{:?}", class.category));
    }
    if let Ok(Some(floor)) = crate::floor::Floor::read(&layout.state_dir().join("floor.json")) {
        state.write().unwrap().floor_release = Some(floor.highest_release);
    }
    state.write().unwrap().offer = read_offer(&layout);

    // unconditional watchdog heartbeat FIRST (health gates the API, never this)
    let _heartbeat = watchdog::start_heartbeat();

    // transport (conditional child; stub when no python3)
    let runner = crate::util::run::SystemRunner;
    let transport = transport::start(transport::TransportArgs {
        layout: layout.clone(),
        runner: &runner,
        lockfile: layout.root.join("cache/packages/python/rns-lock.txt"),
        cache_py: layout.root.join("cache/packages/python"),
        allow_index: false,
    })
    .await;

    let transport = Arc::new(transport);
    // mirror transport → dashboard components/display state
    {
        let state = Arc::clone(&state);
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        let transport = Arc::clone(&transport);
        tokio::spawn(async move {
            loop {
                tick.tick().await;
                let mut s = state.write().unwrap();
                s.components.transport = transport.health();
                s.transport_state = transport.display_state();
            }
        });
    }

    // Layer 3 children (llama-server + 111-agent; each `absent` unless installed)
    let intelligence = {
        let (category, node_id) = {
            let s = state.read().unwrap();
            (s.category.clone(), s.node_id.clone())
        };
        Arc::new(intelligence::start(
            &layout,
            category.as_deref(),
            node_id.as_deref(),
        ))
    };
    // the daemon tick (2 s): the intelligence mirror, and — once Layer 6 is wired
    // below — the bridge core's pass (no timer of its own, §4)
    let daemon_tick = Arc::new(AtomicU64::new(0));
    let layer6_slot: Arc<OnceLock<Arc<Layer6>>> = Arc::new(OnceLock::new());
    {
        let state = Arc::clone(&state);
        let intelligence = Arc::clone(&intelligence);
        let daemon_tick = Arc::clone(&daemon_tick);
        let layer6_slot = Arc::clone(&layer6_slot);
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        tokio::spawn(async move {
            loop {
                tick.tick().await;
                daemon_tick.fetch_add(1, Ordering::SeqCst);
                state.write().unwrap().intelligence = intelligence.state();
                if let Some(l6) = layer6_slot.get() {
                    l6.tick_once().await;
                }
            }
        });
    }
    let tick_fn: Arc<dyn Fn() -> u64 + Send + Sync> = {
        let t = Arc::clone(&daemon_tick);
        Arc::new(move || t.load(Ordering::SeqCst))
    };

    // dashboard (Layer 4, D15): loopback unless LAN sharing is on (settings.json
    // lan_enabled, unless DASHBOARD_LAN in the env file overrides it —
    // bind::lan_config); :11180 + :80
    // best-effort; pairing auth for non-loopback peers; mDNS when LAN.
    let lan = dashboard::bind::lan_configured(&env_pairs, &layout.state_dir());
    let dashboard = dashboard::start(Arc::clone(&state), layout.clone(), lan).await;
    // Layer 9 (§3.3 rule 5): the start facts' incidents, closed below once this run has served
    let unclean = start_facts.marker.as_ref().map(|m| !m.clean);
    dashboard.api.insert_ext(heal::facts::LastRun(unclean));
    let start_facts = start_facts.record(&dashboard.api, &tick_fn);
    // Layer 5 §17: the agent's per-spawn bearer token, checked by require_session
    if let Some(token) = intelligence.daemon_token() {
        dashboard.api.insert_ext(token);
    }

    // updater loop (fetch/verify/stage; never flips — root helper owns that).
    // Started after the dashboard so `POST /api/v1/update/check` can wake it
    // (`ApiState::update_check`) and `/api/v1/status.update` can read it.
    // Layer 7 row L4 (§9.1, §9.3): each round reads `updates.check_internet` from
    // the relay settings cell (`state/relay.json`), and a serving hub admits what
    // it stages into `state/origin/`.
    let updater_cfg = updater::fetch::UpdaterConfig::production(
        version
            .parse()
            .unwrap_or_else(|_| "2026.01.01".parse().unwrap()),
    );
    // `GET /api/v1/update/origins` lists the bases this loop uses
    dashboard.api.insert_ext(Arc::new(updater_cfg.clone()));
    let after_stage = updater::daemon_after_stage(Arc::clone(&dashboard.api));
    {
        let cfg = updater_cfg.clone();
        let relay_cell = dashboard::api_v1::relay7::cell(&dashboard.api);
        let hooks = updater::Hooks {
            wake: Arc::clone(&dashboard.api.update_check),
            status: Arc::new(updater::UpdaterStatus::default()),
        };
        let relay_hooks = updater::RelayHooks {
            check_internet: Some(Arc::new(move || relay_cell.settings().check_internet())),
            after_stage: Some(Arc::clone(&after_stage)),
        };
        dashboard.api.insert_ext(Arc::clone(&hooks.status));
        tokio::spawn(updater::run_with_relay(
            layout.clone(),
            Arc::clone(&state),
            cfg,
            hooks,
            relay_hooks,
        ));
    }

    // Layer 4 R2: services registry (§7 probes, `services` frames), the
    // `status` heartbeat, and the dashboard's restart path (POST
    // /api/v1/node/restart → graceful exit 0 below; the supervisor restarts).
    // Layer 5 §13: hosted panels — embedded declarations, slots, listeners of
    // enabled panels, tickets/sessions; `PanelInfo` facts feed the registry.
    // Built-in shims register here (`meshtastic-http`: the Meshtastic module).
    let mut panel_shims = panels::ShimRegistry::new();
    // Layer 5 §14: the Meshtastic module (meshmud + presence reader children,
    // consented identify, Nearby, the `meshtastic-http` shim) and the
    // daemon-wide port-owner table it claims board ports in.
    let port_table = Arc::new(ports::PortTable::new());
    dashboard.api.insert_ext(Arc::clone(&port_table));
    // Layer 6 §12: the spine claims 111d's and rnsd's radio ports in the one table
    if let Err(e) = transport
        .spine()
        .adopt_ports(Arc::clone(&port_table), Arc::clone(&tick_fn))
        .await
    {
        eprintln!("111 transport: {e}");
    }
    // §14: the presence reader's venv for the lock `current/` carries, before
    // the module exists (its reader start checks `reader_installed()`)
    ensure_presence_venv(&layout, Arc::new(crate::util::run::SystemRunner)).await;
    let meshtastic = meshtastic::Meshtastic::new(
        meshtastic::MeshtasticConfig::production(
            &layout,
            cfg!(target_os = "android")
                || state.read().unwrap().category.as_deref() == Some("Node2A"),
        ),
        Arc::clone(&port_table),
    );
    dashboard.api.insert_ext(Arc::clone(&meshtastic));
    if let Err(e) = panel_shims.register(Arc::new(meshtastic.shim())) {
        eprintln!("111 daemon: {e}");
    }
    let panel_host = Arc::new(panels::PanelHost::load(
        panels::PanelsConfig::new(&layout),
        &panel_shims,
        dashboard.api.lan_enabled,
    ));
    dashboard.api.insert_ext(Arc::clone(&panel_host));
    // Layer 8 (`os/8-storage/README.md` §2.2, row D2): the node-state store, keyed through the
    // identity handle here, outside the fabric's boot, so it derives with the fabric down (no
    // identity, no key); an older file is copied and migrated here and at no later use (§13.6);
    // then the J2 fold, the legacy import and the spool sweep. Otherwise nothing is opened until a
    // use; held to the end, where its drop closes the store cleanly
    let node_state = state::start(&layout, identity.as_ref());
    // Layer 5 F2: the messaging fabric (store, identity handle, tcp-lan,
    // routes' state, SSE `message`/`contact`/`fabric`, `fabric` service facts).
    let fabric = {
        let category = state.read().unwrap().category.clone();
        fabric::start(
            fabric::FabricConfig::production(&layout, category.as_deref()),
            identity,
            &dashboard.api,
        )
        .await
    };
    dashboard.api.insert_ext(Arc::clone(&fabric));
    // Layer 8 (`os/8-storage/README.md` §4.2, row D10): the node's one budget, which the pass
    // below runs; the node's first start with it writes `keep_default`
    let category = state.read().unwrap().category.clone();
    let budget = storage::budget::start(&layout, node_state.store(), category.as_deref(), &fabric);
    // §16 (row D14): the storage state behind `GET /api/v1/storage` and the pass's last step
    storage::start(
        &dashboard.api,
        &layout.root,
        budget,
        node_state.store(),
        &fabric,
    )
    .await;
    // Layer 8 (`os/8-storage/README.md` §4.3, row D1): the one housekeeping interval (5 s; a
    // capacity pass every 12th tick, the first at once), the daemon's with or without a live
    // fabric; the fabric spawns none
    let house = housekeeping::spawn(&dashboard.api, &fabric);
    // Layer 6: the bridge core (inert until an adapter is enabled), the Meshtastic client
    // registered (started by the module while service `meshtastic` is LIVE), the optional
    // components, the transport routes
    let mesh_client = conv_key.map(|k| {
        let c = meshtastic::client::MeshtasticAdapter::new(
            meshtastic::client::ClientConfig::production(meshtastic::meshmud::DOWNLINK),
            *k,
        );
        meshtastic.attach_client(Arc::clone(&c));
        c
    });
    let layer6 = Arc::new(start_layer6(Layer6Parts {
        api: Arc::clone(&dashboard.api),
        fabric: Arc::clone(&fabric),
        ports: Arc::clone(&port_table),
        tick: Arc::clone(&tick_fn),
        transport: Some((transport.spine(), transport.facts_cache())),
        mesh_client,
        cmd: Arc::new(crate::util::run::SystemRunner),
    }));
    let mut sources =
        services::probe::Sources::new(Arc::clone(&intelligence), Arc::clone(&transport));
    sources.panels = Some(panels::provider(&panel_host));
    sources.fabric = Some(fabric.provider());
    meshtastic.install_providers(&mut sources);
    services::probe::spawn(Arc::clone(&dashboard.api), sources);
    let _panels = panels::spawn(Arc::clone(&dashboard.api), Arc::clone(&panel_host));
    // revoked Meshtastic panel sessions close their shim downlink; drop count
    let _mesh_panels = meshtastic.attach_panels(&panel_host);
    // POST /api/v1/services/{id}/restart: the children this daemon supervises
    // (the Meshtastic module re-inserts it with meshmud + the reader added). Published with
    // its generation (Layer 9 §3.1 rule 4, row D2), which every clone shares, the base
    // handed to the Meshtastic module below included
    let supervised = services::Supervised::default()
        .with(services::ServiceId::Agent, intelligence.agent_control())
        .with(services::ServiceId::Model, intelligence.model_control())
        .with(services::ServiceId::Transport, transport.control());
    supervised.publish(&dashboard.api);
    dashboard::api_v1::status::spawn_heartbeat(Arc::clone(&dashboard.api));
    let restart = Arc::new(tokio::sync::Notify::new());
    let restart_signal = dashboard::api_v1::actions::RestartSignal(Arc::clone(&restart));
    dashboard.api.insert_ext(restart_signal);
    // device registry (Layer 4 R4): detection + paired sessions → /api/v1/devices
    let devices = devices::start(Arc::clone(&dashboard.api), {
        let transport = Arc::clone(&transport);
        move || transport.child_state() == Some(supervise::ChildState::Running)
    });
    // Layer 6 §11: `interfaces.toml` is the only home of the Meshtastic binding — the
    // registry reads and writes it through the spine, and the spine's write-only
    // `devices.json` mirror goes through the registry's in-memory store (C4)
    devices.attach_spine(transport.spine());
    // Layer 6 §12: the device core's apply → probe → keep-or-revert loop for accepted
    // `kind: device` proposals (the registry is in ext now)
    match devices::applier::Applier::production(
        &dashboard.api,
        transport.spine(),
        transport
            .control()
            .map(|c| Arc::new(c) as Arc<dyn transport::posture::RnsdChild>),
        Some(Arc::new(layer6.components.clone()) as Arc<dyn devices::applier::HelperCheck>),
    ) {
        Some(applier) => dashboard.api.insert_ext(applier),
        None => eprintln!("111 daemon: devices: no applier (the registry is not running)"),
    }
    // meshmud + the presence reader from the binding (Layer 5 §14; Layer 6 §11)
    meshtastic
        .start(Arc::clone(&dashboard.api), devices, supervised)
        .await;
    // Layer 6: the components whose switch is on, now that their dependencies exist;
    // then the bridge pass joins the daemon tick
    layer6.resume(&dashboard.api).await;
    // Layer 7 (`os/7-relay/README.md` §6.3): relay & presence; returns at once while every
    // switch is off (nothing read, spawned, bound or scheduled)
    relay::start(&dashboard.api, &fabric);
    // Layer 7 §9.3 (row L4): the home hub's origin, checked when the link to it attributes, no
    // oftener than `WAITS` allow, while its announce carries `ROLE_ORIGIN` (one task on the fabric's
    // event channel; a timer only while an attribution that came too soon waits)
    let _hub_origin = updater::hub::spawn(
        &fabric,
        updater::hub_check(
            updater_cfg,
            layout.clone(),
            Arc::clone(&state),
            Some(after_stage),
        ),
        updater::hub::WAITS,
    );
    // G1 (Layer 6 §16): debug builds only — the StubAdapters `$NODE111_BRIDGE_STUBS`
    // declares; returns at once when the variable is unset (bridge::stub::scenario)
    #[cfg(debug_assertions)]
    bridge::stub::scenario::start(Arc::clone(&layer6.bridge));
    let _ = layer6_slot.set(Arc::clone(&layer6));
    // agent activity (Layer 4 R3): 111-agent /v1/agent/events → `agent` + `proposal` frames
    let _agent_events = dashboard::api_v1::relay::start_events(&dashboard.api);

    // READY once serving (components may still be warming — /health reflects)
    let ready = watchdog::ready();
    // probation monitor (health-confirmed / revert-request signals)
    tokio::spawn(probation_monitor(
        ready,
        layout.clone(),
        Arc::clone(&state),
        version.clone(),
    ));

    // signals: SIGTERM/SIGINT → graceful; voluntary exit(0) = Layer 9 primitive
    let stop = stop_signal()?;
    // Layer 9 (`os/9-evolution/README.md` §3.1, row D10): the observer, now that the supervised
    // children exist (`Supervised` and the components are in ext). It has the stop signal as its
    // own, registered after the daemon's so none is lost: a child the same `systemctl stop`
    // signalled opens no incident (§3.4 rule 2)
    let observer = heal::observer::spawn(&dashboard.api, Arc::clone(&tick_fn), stop_signal()?);
    let served = start_facts.serving(&dashboard.api, Arc::clone(&tick_fn));
    tokio::select! {
        () = stop => {},
        _ = restart.notified() => {
            eprintln!("111 daemon: restart requested from the dashboard — exiting 0 for the supervisor");
        },
    }
    // Layer 9 (§3.4 rule 2): before any child is stopped
    observer.stop().await;
    served.stop();
    dashboard.stop();
    // Layer 6: adapters off, component children joined (before rnsd stops below)
    layer6.shutdown().await;
    // Layer 8 (§4.3): the housekeeping interval ends before the fabric closes, as the fabric's
    // own did, so no pass races the close
    house.stop().await;
    // Layer 5: close the fabric cleanly (store clean record + L2 counters)
    fabric.shutdown().await;
    // join every child (SIGTERM, grace, SIGKILL) before exiting: an orphaned
    // llama-server would keep the port and the RAM the next daemon needs
    tokio::join!(
        transport.stop_and_wait(CHILD_STOP_GRACE),
        intelligence.stop_and_wait(CHILD_STOP_GRACE),
        meshtastic.stop_and_wait(CHILD_STOP_GRACE),
    );
    // Layer 9 (§3.3 rule 1): this run ended by itself
    run.stopped();
    eprintln!("111 daemon: shutting down");
    Ok(())
}

/// Resolves at the first SIGTERM or SIGINT the daemon gets after this call, whenever it is first
/// awaited. Each call has its own: a second waiter takes no signal from the first.
fn stop_signal() -> std::io::Result<impl std::future::Future<Output = ()> + Send + 'static> {
    use tokio::signal::unix::{signal, SignalKind};
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = term.recv() => {},
            _ = int.recv() => {},
        }
    })
}

/// Daemon start, before the Meshtastic module is built (os/5-messaging/
/// README.md §14, §19 L1; every promotion restarts the daemon): ensure
/// `venvs/presence` was built from the lock the release in `current/` carries
/// — rebuilt offline from `cache/packages/presence/` when an update changed
/// the lock, nothing at all when it did not, nothing when the release ships no
/// reader (`transport::venv::presence::ensure_current`). Runs on a blocking
/// thread and completes before the reader can start, so the reader starts on
/// the venv this release needs. The node is not ready yet: an honest build that
/// takes longer than the unit's start timeout extends it ([`watchdog::start_window`]),
/// and a build lock somebody holds is waited for a few seconds only (`Mode::wait`). Never fatal: an unavailable venv is logged
/// here and recorded in `venvs/presence.status.json`, whose reason the
/// `meshtastic` service row shows.
pub async fn ensure_presence_venv(
    layout: &DaemonLayout,
    runner: Arc<dyn crate::util::run::Runner>,
) -> transport::venv::presence::Outcome {
    use transport::venv::presence::{self, Outcome, PresenceVenvError};
    let at = layout.clone();
    let _window = watchdog::start_window();
    let outcome = tokio::task::spawn_blocking(move || presence::ensure_current(&at, &*runner))
        .await
        .unwrap_or_else(|e| Outcome::Unavailable {
            error: PresenceVenvError::Io(format!("the build task failed: {e}")),
            previous_kept: presence::python(&layout.root).is_file(),
        });
    match &outcome {
        Outcome::Built => eprintln!("111 daemon: presence venv rebuilt for this release's lock"),
        Outcome::Unavailable { error, .. } => eprintln!("111 daemon: presence venv: {error}"),
        Outcome::NotShipped | Outcome::Unchanged => {}
    }
    outcome
}

/// Root never runs an installed node's daemon: it starts programs the node user can write (`venvs/`), and what it
/// creates would lock that user out. A tree whose one owner is root (a container, a scratch root) is its own.
fn refuse_root(state_dir: &std::path::Path, euid: u32) -> anyhow::Result<()> {
    if euid != 0 {
        return Ok(());
    }
    match updater::runs_as_node_user(state_dir, 0) {
        Err(e) if e.is::<updater::NotNodeUser>() => anyhow::bail!(
            "this node runs as its own user, never as root: systemctl start 111node.service"
        ),
        _ => Ok(()), // no tree yet, or root's own
    }
}

/// `111 daemon` entry (called by systemd/runit).
pub fn run() -> anyhow::Result<()> {
    // SAFETY: geteuid(2) cannot fail and touches no memory.
    refuse_root(&crate::util::paths::root().join("state"), unsafe {
        libc::geteuid()
    })?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("111d")
        .build()?;
    rt.block_on(daemon_main())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everybody could read the build lock of the presence environment, and so hold it for good. The
    /// daemon needs it before it is ready, and systemd ends a start that is not ready within 90 s
    /// (security.md S7): the start goes on without the reader, long before.
    #[test]
    fn a_build_lock_held_for_good_does_not_hold_up_the_start() {
        use crate::util::run::{Output, Runner};
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::PermissionsExt;
        use transport::venv::presence::{self, Outcome};
        struct Python;
        impl Runner for Python {
            fn run(&self, _program: &str, _args: &[&str]) -> anyhow::Result<Output> {
                Ok(Output {
                    status: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }
            fn run_as(&self, _: &str, program: &str, args: &[&str]) -> anyhow::Result<Output> {
                self.run(program, args)
            }
        }
        let name = "a_build_lock_held_for_good_does_not_hold_up_the_start";
        let began = std::time::Instant::now();
        let Some(sent) = watchdog::testing::notified(module_path!(), name) else {
            let t = tempfile::tempdir().unwrap();
            let layout = DaemonLayout {
                root: t.path().to_path_buf(),
                etc: t.path().join("etc"),
            };
            let lock = presence::lockfile(&layout.current_release());
            std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
            std::fs::write(&lock, "meshtastic==2.7.11 --hash=sha256:aaaa\n").unwrap();
            let held = layout.root.join("venvs/.presence.lock");
            std::fs::create_dir_all(held.parent().unwrap()).unwrap();
            std::fs::write(&held, "").unwrap();
            std::fs::set_permissions(&held, std::fs::Permissions::from_mode(0o644)).unwrap();
            let holder = std::fs::File::open(&held).unwrap();
            // SAFETY: `holder` owns a valid open descriptor for the whole call.
            assert_eq!(unsafe { libc::flock(holder.as_raw_fd(), libc::LOCK_EX) }, 0);
            let rt = tokio::runtime::Runtime::new().unwrap();
            let out = rt.block_on(ensure_presence_venv(&layout, Arc::new(Python)));
            assert!(matches!(out, Outcome::Unavailable { .. }), "{out:?}");
            let mode = holder.metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "nobody else opens it from now on");
            watchdog::ready();
            return;
        };
        assert!(began.elapsed() < watchdog::START_EXTENSION / 3);
        let extends = |m: &&String| m.starts_with("EXTEND_TIMEOUT_USEC=");
        assert_eq!(sent.iter().filter(extends).count(), 2, "{sent:?}");
    }

    #[test]
    fn the_bridge_conv_key_is_keyed_by_the_x25519_half_and_its_own_tag() {
        let mut ks = [0u8; 64];
        for (i, b) in ks.iter_mut().enumerate() {
            *b = i as u8;
        }
        let k = bridge_conv_key(&ks).unwrap();
        assert_eq!(*k, *bridge_conv_key(&ks).unwrap(), "deterministic");
        let store = fabric::sealer::store_secret_from(&ks).unwrap();
        assert_ne!(*k, *store, "a different tag, a different key");
        let mut other = ks;
        other[0] ^= 0xff; // the signing half does not key it
        assert_eq!(*bridge_conv_key(&other).unwrap(), *k);
        other[40] ^= 0xff;
        assert_ne!(*bridge_conv_key(&other).unwrap(), *k);
    }

    #[test]
    fn root_never_runs_an_installed_nodes_daemon() {
        use std::os::unix::fs::{chown, MetadataExt, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        refuse_root(&state, 0).unwrap(); // nothing installed
        std::fs::create_dir_all(state.join("staging")).unwrap();
        if std::fs::metadata(&state).unwrap().uid() != 0 {
            assert!(refuse_root(&state, 0).is_err(), "another user's tree");
            return;
        }
        refuse_root(&state, 0).unwrap(); // root's own scratch tree
        chown(state.join("staging"), Some(4242), Some(4242)).unwrap();
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o1775)).unwrap();
        let e = refuse_root(&state, 0).unwrap_err();
        assert!(e.to_string().contains("systemctl start"), "{e}");
        refuse_root(&state, 4242).unwrap();
    }

    #[test]
    fn env_file_parsing() {
        let parsed = parse_env_file("# comment\n\nDASHBOARD_LAN=true\nNODE111_X= y \n");
        assert_eq!(
            parsed,
            vec![
                ("DASHBOARD_LAN".to_string(), "true".to_string()),
                ("NODE111_X".to_string(), "y".to_string())
            ]
        );
    }
}
