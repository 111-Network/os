// Tiny external store for the live node state. Pure TypeScript (no React); `hooks.ts` wraps it in
// useSyncExternalStore. The store is the only consumer of the adapter's read side and of the
// events stream: components read through hooks and never fetch snapshots themselves.
import type {
  Adapter,
  ConnectionInfo,
  ConnectionState,
  EventsFrameWithId,
} from "./adapter";
import type { RepairsAdapter } from "./repairs"; // type only, like the storage one: the module stays out of the eager chunk (see getRepairs in ./index)
import type { StorageAdapter } from "./storage"; // type only, like the relay one: the module stays out of the eager chunk (see getStorage in ./index)
import type { RelayAdapter } from "./relay"; // type only: the module itself stays out of the eager chunk (see getRelay in ./index)
import { openRequests, removeContact, upsertContact } from "./contacts";
import {
  applyForeignTail,
  FOREIGN_PAGE_LIMIT,
  mergeForeignPage,
  sameConversations,
  topSeq,
  trimForeign,
  type ForeignPage,
} from "./networks";
import {
  applyMessageToPage,
  mergeThreadPage,
  THREAD_PAGE_LIMIT,
  trimPage,
  type ThreadPage,
} from "./messages";
import { sameSources } from "./nearby";
import { isApiError, type ApiError } from "./problem";
import {
  browserStorage,
  ignoreRequest,
  isIgnored,
  loadIgnored,
  NO_IGNORED,
  pruneIgnored,
  requestSeq,
  restoreRequest,
  saveIgnored,
  type IgnoredRequests,
  type KeyValueStorage,
} from "./requests";
import type {
  AgentEvent,
  BridgeComponent,
  BridgeEdge,
  BridgeSettings,
  Card,
  Contact,
  ContactChangeEvent,
  DeviceRecord,
  FabricStatus,
  ForeignConversation,
  HostedPanel,
  MessageChangeEvent,
  NearbySource,
  Network,
  NetworkId,
  NetworkMessageEvent,
  NodeId,
  Proposal,
  RegistryRow,
  RelayStatus,
  RepairsStatus,
  Incident,
  StorageStatus,
  DatasetsListing,
  Job,
  ServiceRecord,
  Status,
  Thread,
  TransportStatus,
} from "./types";

export const ACTIVITY_RING = 200;

export interface ConnectionSnapshot {
  state: ConnectionState;
  /** Epoch ms of the last frame, or null before the first sign of life. */
  lastEventAt: number | null;
  everOpened: boolean;
  /** True when the UI should show the "Disconnected" banner and hollow dots. */
  disconnected: boolean;
}

export interface Attention {
  /** open proposals + services in `error` + devices in `error` + open message requests; drives the header badge. */
  count: number;
  openProposals: number;
  erroredServices: number;
  erroredDevices: number;
  /** Pending message requests (INTROs, Layer 5 §7.2): contacts with `request: true`, less the ones ignored on this device. */
  openRequests: number;
}

export interface StoreMeta {
  /** The first refreshAll() has finished (successfully or not). */
  ready: boolean;
  /** A snapshot call came back 401: the shell should route to /pair. */
  needsPair: boolean;
  /** Last snapshot failure, cleared by the next success. */
  error: ApiError | null;
}

/** One conversation as the store holds it: loading, ready (`page`), or why it could not be loaded. */
export interface ThreadSlot {
  state: "loading" | "ready" | "missing" | "error";
  page: ThreadPage | null;
  error: ApiError | null;
}

/** One foreign conversation as the store holds it, keyed by its `fc-…` id: loading, ready (`page`), or why it could not be loaded. */
export interface ForeignSlot {
  state: "loading" | "ready" | "missing" | "error";
  /** The network the conversation belongs to (the route to read it needs it). */
  network: NetworkId;
  page: ForeignPage | null;
  error: ApiError | null;
}

export interface StoreState {
  status: Status | null;
  services: ServiceRecord[] | null;
  /** The device registry; null until loaded. */
  devices: DeviceRecord[] | null;
  /** All proposals (open and decided), newest first. */
  proposals: Proposal[] | null;
  /** Layer 5: conversations, most recent activity first (message requests included); null until loaded. */
  threads: Thread[] | null;
  /** Layer 5: conversations opened this page load, by peer NodeId. */
  threadPages: Record<NodeId, ThreadSlot>;
  /** Layer 5: contacts, pending message requests included (`request: true`); null until loaded. */
  contacts: Contact[] | null;
  /**
   * Layer 5: requests the user ignored on this device, `peer -> newest received_seq` at the time. The request stays
   * pending on the node (§7.2: kept, never auto-pruned, no ACK); this is only a fold, cleared by newer activity.
   */
  ignored: IgnoredRequests;
  /** Layer 5: this node's own card, loaded on first use. */
  ownCard: Card | null;
  /** Layer 5: links, home hub, custody, store, settings; null until loaded. */
  fabric: FabricStatus | null;
  /** Layer 5: presence per source; null until loaded. Names are untrusted RF-origin strings. */
  nearby: NearbySource[] | null;
  /** Layer 5: declared hosted panels and their listener slots; null until loaded. */
  panels: HostedPanel[] | null;
  /** Layer 6: the foreign networks in the preferred order; null until loaded (an older node answers 404 and it stays null). */
  networks: Network[] | null;
  /** Layer 6: conversations per network, loaded when a view asks. */
  conversations: Record<NetworkId, ForeignConversation[]>;
  /** Layer 6: conversations opened this page load, by `fc-…` id, with their message window. */
  foreignPages: Record<string, ForeignSlot>;
  /** Layer 6: relay edges; null until loaded. */
  edges: BridgeEdge[] | null;
  /** Layer 6: state/bridge.json as the node mirrors it, loaded when Settings or the compose asks. */
  bridgeSettings: BridgeSettings | null;
  /** Layer 6: optional components (declared, cached, installed, running), loaded when Settings asks. */
  components: BridgeComponent[] | null;
  /** Layer 6: interfaces, posture, region, callsign; loaded when Settings asks. */
  transport: TransportStatus | null;
  /** Layer 7: the relay status (gateway, paired hubs, switches); null until a `relay` frame or a Layer 7 view loads it. No secret is in it. */
  relay: RelayStatus | null;
  /** Layer 7: the service registry rows; null until a `registry` frame or a Layer 7 view loads it. Untrusted strings. */
  registry: RegistryRow[] | null;
  /** Layer 8: the storage status (disk, budget, classes, notices); null until a `storage` frame or a Layer 8 view loads it. A frame carries the four budgeted classes and is completed by a `GET /storage`. */
  storage: StorageStatus | null;
  /** Layer 8, part 2: the datasets listing (publishers with their entries, holdings, jobs); null until a `dataset` frame or a Layer 8 view loads it. Publisher strings are untrusted: text only. */
  datasets: DatasetsListing | null;
  /** Layer 9: the Repairs verdict, what needs the person, the store and the model queue; null until an `incident` frame or a Layer 9 view loads it. */
  repairs: RepairsStatus | null;
  /** Layer 9: the incidents, oldest `seq` first; null until a Layer 9 view loads them (an `incident` frame is folded in only once they are; a frame alone loads the verdict, never the list). Excerpts are untrusted: text only. */
  incidents: Incident[] | null;
  connection: ConnectionSnapshot;
  /** Agent events, newest first, at most ACTIVITY_RING, deduped on (seq, ts). */
  activity: AgentEvent[];
  /** `status.node.version` as of the first status this page load saw. */
  baselineVersion: string | null;
  /** Current `status.node.version`. */
  version: string | null;
  /** The node updated underneath this page: show "Node updated - reload". */
  versionChanged: boolean;
  attention: Attention;
  meta: StoreMeta;
  /**
   * Bumped every time a fresh service list arrives (a `services` frame or a snapshot). A control that
   * acted on a service (restart) waits for this to move before it stops showing "restarting".
   */
  servicesRev: number;
}

export function isDisconnected(
  state: ConnectionState,
  everOpened: boolean,
): boolean {
  return (
    state === "stale" ||
    state === "closed" ||
    (state === "connecting" && everOpened)
  );
}

/**
 * Pure; also used by the header badge and the Overview "needs you" block. A request the user ignored on this device
 * (`ignored`, judged against its thread's newest receipt in `threads`) is still pending but no longer needs them.
 */
export function computeAttention(
  proposals: readonly Proposal[] | null,
  services: readonly ServiceRecord[] | null,
  devices: readonly DeviceRecord[] | null = null,
  contacts: readonly Contact[] | null = null,
  ignored: IgnoredRequests = NO_IGNORED,
  threads: readonly Thread[] | null = null,
): Attention {
  const openProposals = proposals
    ? proposals.filter((p) => p.decision === null).length
    : 0;
  const erroredServices = services
    ? services.filter((s) => s.state === "error").length
    : 0;
  const erroredDevices = devices
    ? devices.filter((d) => d.state === "error").length
    : 0;
  let pending = openRequests(contacts);
  if (
    pending.length > 0 &&
    ignored !== NO_IGNORED &&
    Object.keys(ignored).length > 0
  ) {
    const seqs = new Map(
      (threads ?? [])
        .filter((t) => t.request)
        .map((t) => [t.peer, requestSeq(t)] as const),
    );
    pending = pending.filter(
      (c) => !isIgnored(ignored, c.node_id, seqs.get(c.node_id) ?? null),
    );
  }
  const requests = pending.length;
  return {
    count: openProposals + erroredServices + erroredDevices + requests,
    openProposals,
    erroredServices,
    erroredDevices,
    openRequests: requests,
  };
}

export function openProposalsOf(
  proposals: readonly Proposal[] | null,
): Proposal[] {
  return proposals ? proposals.filter((p) => p.decision === null) : [];
}

/** Decided proposals whose apply was cut off or is still running: `decision.applied` is `{pending: true}` (Layer 8, §2.4 rule 5). */
export function applyingProposalsOf(
  proposals: readonly Proposal[] | null,
): Proposal[] {
  return proposals
    ? proposals.filter(
        (p) => p.decision !== null && p.decision.applied?.pending === true,
      )
    : [];
}

function sameJson(a: unknown, b: unknown): boolean {
  return a === b || JSON.stringify(a) === JSON.stringify(b);
}

/**
 * Keep object identity for records that did not change, so unrelated components do not re-render. Records are matched
 * by `key` (their id), so a reload costs one comparison per record, not one per pair: a list of hundreds of threads
 * stays cheap on a phone.
 */
function reuse<T>(
  prev: readonly T[] | null,
  next: readonly T[],
  key: (item: T) => string,
): T[] {
  if (!prev) return [...next];
  const before = new Map<string, T>();
  for (const p of prev) before.set(key(p), p);
  return next.map((n) => {
    const p = before.get(key(n));
    return p !== undefined && sameJson(p, n) ? p : n;
  });
}

/** The `relay` frame names no topic (the agent reads it too): each pair keeps the names a person's GET gave it. */
function keepTopics(prev: RelayStatus | null, next: RelayStatus): RelayStatus {
  const held = new Map(prev?.paired_hubs.map((p) => [p.node_id, p.topics]));
  const paired_hubs = next.paired_hubs.map((p) => {
    const topics = p.topics ?? held.get(p.node_id);
    return topics ? { ...p, topics } : p;
  });
  return { ...next, paired_hubs };
}

const byId = (x: { id: string }): string => x.id;
const byPeer = (t: Thread): string => t.peer;
const byNodeId = (c: Contact): string => c.node_id;

function coalesced(fn: () => Promise<void>): () => Promise<void> {
  let running: Promise<void> | null = null;
  let again = false;
  return () => {
    if (running) {
      again = true; // run once more after the current pass, whatever the number of callers
      return running;
    }
    running = (async () => {
      do {
        again = false;
        await fn();
      } while (again);
    })().finally(() => {
      running = null;
    });
    return running;
  };
}

/** `coalesced`, one lane per key: concurrent calls for the same key become one trailing pass; other keys do not wait. */
function coalescedBy<K extends string>(
  fn: (key: K) => Promise<void>,
): (key: K) => Promise<void> {
  const lanes = new Map<K, () => Promise<void>>();
  return (key) => {
    let lane = lanes.get(key);
    if (!lane) {
      lane = coalesced(() => fn(key));
      lanes.set(key, lane);
    }
    return lane();
  };
}

function newestFirst(list: readonly Proposal[]): Proposal[] {
  return [...list].sort((a, b) =>
    a.created_at < b.created_at ? 1 : a.created_at > b.created_at ? -1 : 0,
  );
}

const INITIAL_CONNECTION: ConnectionSnapshot = {
  state: "connecting",
  lastEventAt: null,
  everOpened: false,
  disconnected: false,
};

function initialState(): StoreState {
  return {
    status: null,
    services: null,
    devices: null,
    proposals: null,
    threads: null,
    threadPages: {},
    contacts: null,
    ignored: NO_IGNORED,
    ownCard: null,
    fabric: null,
    nearby: null,
    panels: null,
    networks: null,
    conversations: {},
    foreignPages: {},
    edges: null,
    bridgeSettings: null,
    components: null,
    transport: null,
    relay: null,
    registry: null,
    storage: null,
    datasets: null,
    repairs: null,
    incidents: null,
    connection: INITIAL_CONNECTION,
    activity: [],
    baselineVersion: null,
    version: null,
    versionChanged: false,
    attention: {
      count: 0,
      openProposals: 0,
      erroredServices: 0,
      erroredDevices: 0,
      openRequests: 0,
    },
    meta: { ready: false, needsPair: false, error: null },
    servicesRev: 0,
  };
}

export class ApiStore {
  private state: StoreState = initialState();
  private listeners = new Set<() => void>();
  private adapter: Adapter | null = null;
  /** Layer 7: how to reach the relay adapter. Called only to re-read a slice that is already loaded; never at start-up. */
  private relayLoader: (() => Promise<RelayAdapter>) | null = null;
  /** Layer 8: how to reach the storage adapter. Called after a `storage` frame and to re-read a loaded slice; never at start-up. */
  private storageLoader: (() => Promise<StorageAdapter>) | null = null;
  /** Layer 9: how to reach the repairs adapter. Called after an `incident` frame and to re-read a loaded slice; never at start-up. */
  private repairsLoader: (() => Promise<RepairsAdapter>) | null = null;
  private unsubscribe: (() => void) | null = null;
  /** The snapshot load started by the latest `attach`, while it is still running. */
  private initialLoad: Promise<void> | null = null;
  private readonly now: () => number;
  /** The `limit` each loaded conversation was last fetched with, so a reload keeps the same window. */
  private readonly pageLimits = new Map<NodeId, number>();
  /** The newest `loadThread` call per conversation; an older response that arrives later is dropped. */
  private readonly threadGen = new Map<NodeId, number>();
  /** `limit` per foreign conversation, and the newest load per conversation (same rule as the 111 threads). */
  private readonly foreignLimits = new Map<string, number>();
  private readonly foreignGen = new Map<string, number>();
  /** Never repeats (not even across `reset`), so a response from before a reset cannot pass for a current one. */
  private loadCounter = 0;
  /** Where the per-device fold of ignored requests is kept; null when the browser gives none. */
  private readonly storage: KeyValueStorage | null;

  constructor(
    deps: { now?: () => number; storage?: KeyValueStorage | null } = {},
  ) {
    this.now = deps.now ?? (() => Date.now());
    this.storage = deps.storage === undefined ? browserStorage() : deps.storage;
    this.state = { ...this.state, ignored: loadIgnored(this.storage) };
  }

  // --- useSyncExternalStore surface (arrow functions: safe to pass unbound) -------------------
  getState = (): StoreState => this.state;
  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  private commit(patch: Partial<StoreState>): void {
    const next: StoreState = { ...this.state, ...patch };
    if ("contacts" in patch || "threads" in patch) {
      // An ignored request that was accepted, forgotten, or wrote again is no longer folded.
      const ignored = pruneIgnored(next.ignored, next.contacts, next.threads);
      if (ignored !== next.ignored) {
        next.ignored = ignored;
        saveIgnored(this.storage, ignored);
      }
    }
    if (
      "proposals" in patch ||
      "services" in patch ||
      "devices" in patch ||
      "contacts" in patch ||
      "threads" in patch ||
      "ignored" in patch
    ) {
      next.attention = computeAttention(
        next.proposals,
        next.services,
        next.devices,
        next.contacts,
        next.ignored,
        next.threads,
      );
    }
    this.state = next;
    for (const l of [...this.listeners]) l();
  }

  // --- ignored message requests (a per-device fold; the node is never asked, §7.2) ---------------
  /**
   * Fold a pending request away on this device: it stays pending on the node (no ACK, nothing sent, nothing deleted),
   * is listed under "ignored", and leaves the attention count until the peer writes again. `seq` is the newest
   * `received_seq` the request holds now.
   */
  ignoreRequest(peer: NodeId, seq: number): void {
    const ignored = ignoreRequest(this.state.ignored, peer, seq);
    saveIgnored(this.storage, ignored);
    this.commit({ ignored });
  }

  /** Show an ignored request again. */
  restoreRequest(peer: NodeId): void {
    const ignored = restoreRequest(this.state.ignored, peer);
    if (ignored === this.state.ignored) return;
    saveIgnored(this.storage, ignored);
    this.commit({ ignored });
  }

  // --- lifecycle ------------------------------------------------------------------------------
  /**
   * Start (or restart) against an adapter: subscribe to the stream and load the snapshots. The returned
   * promise settles when that first load has finished (it never rejects).
   */
  attach(adapter: Adapter): Promise<void> {
    this.detach();
    this.adapter = adapter;
    this.watchVisibility();
    this.subscribeStream();
    // Recorded before the stream can deliver anything: the daemon's mandatory first `reset` frame must
    // not trigger a second load of what this one is already fetching.
    const load = this.refreshAll();
    this.initialLoad = load;
    void load.finally(() => {
      if (this.initialLoad === load) this.initialLoad = null;
    });
    return load;
  }

  detach(): void {
    this.unwatchVisibility?.();
    this.unwatchVisibility = null;
    this.unsubscribe?.();
    this.unsubscribe = null;
    this.adapter = null;
    this.relayLoader = null;
    this.storageLoader = null;
    this.repairsLoader = null;
    this.initialLoad = null;
  }

  /** Layer 7: hand the store the lazy loader of the relay adapter (call after `attach`). Nothing is fetched until a slice is loaded. */
  attachRelay(load: (() => Promise<RelayAdapter>) | null): void {
    this.relayLoader = load;
  }

  /** Layer 8: hand the store the lazy loader of the storage adapter (call after `attach`). Nothing is fetched until a frame or a view asks. */
  attachStorage(load: (() => Promise<StorageAdapter>) | null): void {
    this.storageLoader = load;
  }

  /** Layer 9: hand the store the lazy loader of the repairs adapter (call after `attach`). Nothing is fetched until a frame or a view asks. */
  attachRepairs(load: (() => Promise<RepairsAdapter>) | null): void {
    this.repairsLoader = load;
  }

  private subscribeStream(): void {
    const a = this.adapter;
    if (!a || this.unsubscribe) return;
    this.unsubscribe = a.events({
      onFrame: (f) => this.applyFrame(f),
      onState: (s, info) => this.setConnection(s, info),
    });
  }

  /**
   * An unpaired visitor gets 401 from /events and the browser would retry it forever: stop the stream
   * while `meta.needsPair` is set and start it again once the node accepts us. Runs after every snapshot.
   */
  private syncStream(): void {
    if (!this.adapter) return;
    if (this.state.meta.needsPair) {
      if (!this.unsubscribe) return;
      this.unsubscribe();
      this.unsubscribe = null;
      // The watchdog died with the stream: an "open" that nobody is watching any more is a lie.
      const c = this.state.connection;
      if (c.state === "open")
        this.commit({
          connection: { ...c, state: "closed", disconnected: true },
        });
    } else {
      this.subscribeStream();
    }
  }

  /** Back to the empty state (tests, and after logout). Listeners stay subscribed. */
  reset(): void {
    this.pageLimits.clear();
    this.threadGen.clear();
    this.foreignLimits.clear();
    this.foreignGen.clear();
    this.commit({ ...initialState(), ignored: loadIgnored(this.storage) });
  }

  // --- stream ---------------------------------------------------------------------------------
  setConnection(state: ConnectionState, info?: ConnectionInfo): void {
    const prev = this.state.connection;
    const everOpened = prev.everOpened || state === "open";
    const lastEventAt = info?.lastEventAt ?? prev.lastEventAt;
    if (
      prev.state === state &&
      prev.lastEventAt === lastEventAt &&
      prev.everOpened === everOpened
    )
      return;
    this.commit({
      connection: {
        state,
        lastEventAt,
        everOpened,
        disconnected: isDisconnected(state, everOpened),
      },
    });
    // A fatal close is usually a lost session: probe so a 401 reaches the shell.
    if (state === "closed" && this.unsubscribe) void this.refreshStatus();
  }

  applyFrame(frame: EventsFrameWithId): void {
    const patch: Partial<StoreState> = {};
    // Any frame is proof of life.
    const c = this.state.connection;
    const at = this.now();
    if (c.lastEventAt !== at || c.state !== "open") {
      patch.connection = {
        state: "open",
        lastEventAt: at,
        everOpened: true,
        disconnected: false,
      };
    }
    let refetchProposals = false;
    let refetchAll = false;
    let refetchThreads = false;
    switch (frame.event) {
      case "status": {
        // The stream is shared across subscribers, so a frame's `auth` block cannot be per-viewer:
        // keep the `auth` we learned from our own GET /status (it only changes on pair/logout).
        if (frame.data && typeof frame.data === "object" && frame.data.node) {
          const auth = this.state.status?.auth ?? frame.data.auth;
          Object.assign(patch, this.statusPatch({ ...frame.data, auth }));
        }
        break;
      }
      case "services":
        if (frame.data && Array.isArray(frame.data.services)) {
          patch.services = reuse(
            this.state.services,
            frame.data.services,
            byId,
          );
          patch.servicesRev = this.state.servicesRev + 1;
        }
        break;
      case "devices":
        if (frame.data && Array.isArray(frame.data.devices))
          patch.devices = reuse(this.state.devices, frame.data.devices, byId);
        break;
      case "proposal":
        refetchProposals = true;
        break;
      case "agent":
        if (frame.data && typeof frame.data.seq === "number")
          Object.assign(patch, this.activityPatch(frame.data));
        break;
      case "message":
        // The conversation, if it is open, takes the message at once; the list (last line, unread, state counts) is
        // cheaper to reload than to patch, and a coalesced reload is one request however many frames arrive.
        if (isMessageFrame(frame.data)) {
          Object.assign(patch, this.messagePatch(frame.data));
          refetchThreads = true;
        }
        break;
      case "contact":
        if (isContactFrame(frame.data)) {
          Object.assign(patch, this.contactPatch(frame.data));
          refetchThreads = true; // alias, accepted requests and forgotten peers all change the thread list
        }
        break;
      case "fabric":
        if (frame.data && Array.isArray(frame.data.links))
          patch.fabric = sameJson(this.state.fabric, frame.data)
            ? this.state.fabric
            : frame.data;
        break;
      case "nearby":
        if (frame.data && Array.isArray(frame.data.sources))
          patch.nearby = sameSources(this.state.nearby, frame.data.sources);
        break;
      case "panels":
        if (frame.data && Array.isArray(frame.data.panels))
          patch.panels = reuse(this.state.panels, frame.data.panels, byId);
        break;
      case "network_message":
        // Carries no text: refetch what it names. The open conversation takes the tail, the lists follow.
        if (isNetworkFrame(frame.data)) this.networkFrame(frame.data);
        break;
      case "relay":
        // A full RelayStatus snapshot (like `fabric`), less the topic names.
        if (isRelayStatus(frame.data)) {
          const next = keepTopics(this.state.relay, frame.data);
          patch.relay = sameJson(this.state.relay, next)
            ? this.state.relay
            : next;
        }
        break;
      case "registry":
        // The rows, as a full snapshot.
        if (frame.data && Array.isArray(frame.data.rows))
          patch.registry = reuse(this.state.registry, frame.data.rows, byId);
        break;
      case "storage":
        // The frame holds what the housekeeping pass already had (the four budgeted classes, never a figure that needs a walk): fold it into
        // the slice and read `GET /storage` for the rest. A node that sends none never loads the adapter.
        if (isStorageStatus(frame.data)) {
          patch.storage = mergeStorageFrame(this.state.storage, frame.data);
          void this.refreshStorage();
        }
        break;
      case "dataset":
        // One job, coalesced by the node (at most one per 5 s while it runs, plus each state change and its end). Fold it into a loaded
        // listing at once; any change of state (a job that ended moves a holding, a paused one is a state) re-reads the listing, and so
        // does a frame with nothing loaded yet (the adapter is imported lazily, here, like after a `storage` frame).
        if (isJob(frame.data)) {
          const job = frame.data;
          const cur = this.state.datasets;
          const prior = cur?.jobs.find((j) => j.id === job.id);
          this.datasetFrames.set(job.id, job);
          if (cur) patch.datasets = mergeJobFrame(cur, job);
          if (!cur || !prior || prior.state !== job.state) {
            void this.refreshDatasets();
            if (this.state.storage !== null && (!prior || prior.state !== job.state)) void this.refreshStorage();
          }
        }
        break;
      case "incident":
        // One incident on change. Fold it into a loaded list at once (the newest copy of an id wins, the list stays in `last.seq` order),
        // and read the verdict again: it is computed on the node. With no list loaded the adapter is imported here, lazily, and reads the verdict only: the list loads when a Layer 9 view asks for it.
        if (isIncident(frame.data)) {
          const cur = this.state.incidents;
          if (cur) patch.incidents = mergeIncidentFrame(cur, frame.data);
          void this.refreshRepairs();
        }
        break;
      case "bridge":
        // Full snapshots of whichever part changed.
        if (frame.data && Array.isArray(frame.data.networks))
          patch.networks = reuse(
            this.state.networks,
            frame.data.networks,
            byId,
          );
        if (frame.data && Array.isArray(frame.data.edges))
          patch.edges = reuse(this.state.edges, frame.data.edges, byId);
        break;
      case "reset":
        // The first reset after attach is the daemon saying "start from a snapshot". That snapshot is
        // already on its way; only a reset after the initial load is a reason to load again.
        refetchAll = this.initialLoad === null;
        break;
    }
    this.commit(patch);
    if (refetchAll) void this.refreshAll();
    else {
      if (refetchProposals) void this.refreshProposals();
      if (refetchThreads) void this.refreshThreads();
    }
  }

  private messagePatch(ev: MessageChangeEvent): Partial<StoreState> {
    const slot = this.state.threadPages[ev.peer];
    if (!slot?.page) return {};
    const page = applyMessageToPage(
      slot.page,
      ev.peer,
      ev.message,
      ev.change,
      this.pageLimits.get(ev.peer) ?? THREAD_PAGE_LIMIT,
    );
    if (!page || page === slot.page) return {};
    return {
      threadPages: { ...this.state.threadPages, [ev.peer]: { ...slot, page } },
    };
  }

  private contactPatch(ev: ContactChangeEvent): Partial<StoreState> {
    const contacts =
      ev.change === "removed"
        ? removeContact(this.state.contacts, ev.contact.node_id)
        : upsertContact(this.state.contacts, ev.contact);
    const patch: Partial<StoreState> = { contacts };
    // A request that was accepted or a peer that changed: an open conversation follows the flag.
    const slot = this.state.threadPages[ev.contact.node_id];
    if (
      slot?.page &&
      slot.page.request !== ev.contact.request &&
      ev.change !== "removed"
    ) {
      patch.threadPages = {
        ...this.state.threadPages,
        [ev.contact.node_id]: {
          ...slot,
          page: { ...slot.page, request: ev.contact.request },
        },
      };
    }
    return patch;
  }

  private statusPatch(status: Status): Partial<StoreState> {
    if (sameJson(this.state.status, status)) return {};
    const version = status.node.version ?? null;
    const baselineVersion = this.state.baselineVersion ?? version;
    return {
      status,
      version,
      baselineVersion,
      versionChanged:
        baselineVersion !== null &&
        version !== null &&
        version !== baselineVersion,
    };
  }

  private activityPatch(ev: AgentEvent): Partial<StoreState> {
    if (this.state.activity.some((a) => a.seq === ev.seq && a.ts === ev.ts))
      return {};
    return { activity: [ev, ...this.state.activity].slice(0, ACTIVITY_RING) };
  }

  // --- snapshots ------------------------------------------------------------------------------
  private fail(errors: unknown[]): Partial<StoreMeta> {
    const apiErrors = errors.filter(isApiError);
    return {
      needsPair: apiErrors.some((e) => e.unauthenticated),
      error: apiErrors[0] ?? null,
    };
  }

  /** Reload status, services, devices and proposals. Concurrent calls coalesce into one trailing pass. */
  refreshAll = coalesced(async () => {
    const a = this.adapter;
    if (!a) return;
    // Layer 5 reads are optional: an older daemon answers 404, and an adapter without them simply leaves the slice empty.
    const optional = <T>(read: (x: Adapter) => Promise<T>): Promise<T> => {
      try {
        return read(a);
      } catch (e) {
        return Promise.reject(e);
      }
    };
    const [st, sv, dv, pr, th, ct, fb, nb, pn, nw, eg] =
      await Promise.allSettled([
        a.status(),
        a.services(),
        a.devices(),
        a.proposals("all"),
        optional((x) => x.messages.threads()),
        optional((x) => x.contacts.list()),
        optional((x) => x.fabric.status()),
        optional((x) => x.nearby()),
        optional((x) => x.panels.list()),
        optional((x) => x.networks.list()),
        optional((x) => x.bridge.edges()),
      ]);
    if (this.adapter !== a) return; // detached or swapped while loading
    const patch: Partial<StoreState> = {};
    if (st.status === "fulfilled")
      Object.assign(patch, this.statusPatch(st.value));
    if (sv.status === "fulfilled") {
      patch.services = reuse(this.state.services, sv.value, byId);
      patch.servicesRev = this.state.servicesRev + 1;
    }
    if (dv.status === "fulfilled")
      patch.devices = reuse(this.state.devices, dv.value, byId);
    if (pr.status === "fulfilled") patch.proposals = newestFirst(pr.value);
    if (th.status === "fulfilled")
      patch.threads = reuse(this.state.threads, th.value, byPeer);
    if (ct.status === "fulfilled")
      patch.contacts = reuse(this.state.contacts, ct.value, byNodeId);
    if (fb.status === "fulfilled")
      patch.fabric = sameJson(this.state.fabric, fb.value)
        ? this.state.fabric
        : fb.value;
    if (nb.status === "fulfilled")
      patch.nearby = sameSources(this.state.nearby, nb.value);
    if (pn.status === "fulfilled")
      patch.panels = reuse(this.state.panels, pn.value, byId);
    if (nw.status === "fulfilled")
      patch.networks = reuse(this.state.networks, nw.value, byId);
    if (eg.status === "fulfilled")
      patch.edges = reuse(this.state.edges, eg.value, byId);
    const errors = [st, sv, dv, pr].flatMap((r) =>
      r.status === "rejected" ? [r.reason] : [],
    );
    // A Layer 5 read can only add the pairing signal: its other failures keep the previous slice and stay quiet.
    for (const r of [th, ct, fb, nb, pn, nw, eg])
      if (
        r.status === "rejected" &&
        isApiError(r.reason) &&
        r.reason.unauthenticated
      )
        errors.push(r.reason);
    patch.meta = {
      ready: true,
      ...(this.fail(errors) as { needsPair: boolean; error: ApiError | null }),
    };
    this.commit(patch);
    this.syncStream();
    // Conversations that are open follow a reload, with the window they had.
    for (const peer of Object.keys(this.state.threadPages))
      void this.loadThread(peer, this.pageLimits.get(peer));
    // The same for the foreign conversations that are open, and the network lists a view asked for.
    for (const [conv, slot] of Object.entries(this.state.foreignPages))
      void this.loadForeign(slot.network, conv, this.foreignLimits.get(conv));
    for (const net of Object.keys(this.state.conversations))
      void this.refreshConversations(net);
    // Layer 7 slices follow a reload only once something loaded them (a frame or a view): a node that never opens a Layer 7 view asks nothing.
    if (this.state.relay !== null) void this.refreshRelay();
    if (this.state.registry !== null) void this.refreshRegistry();
    // Layer 8: after `reset` the Storage views refetch `/storage` (the datasets listing is the contract's second part).
    if (this.state.storage !== null) void this.refreshStorage();
    if (this.state.datasets !== null) void this.refreshDatasets();
    // Layer 9: after `reset` the Repairs view refetches `/repairs` and `/repairs/incidents` (a loaded slice only).
    if (this.state.repairs !== null) void this.refreshRepairs();
    if (this.state.incidents !== null) void this.refreshIncidents();
  });

  refreshStatus = coalesced(async () => {
    const a = this.adapter;
    if (!a) return;
    const patch: Partial<StoreState> = {};
    let err: unknown = null;
    try {
      Object.assign(patch, this.statusPatch(await a.status()));
    } catch (e) {
      err = e;
    }
    if (this.adapter !== a) return;
    patch.meta = {
      ...this.state.meta,
      ...(err ? this.fail([err]) : { needsPair: false, error: null }),
    } as StoreMeta;
    this.commit(patch);
    this.syncStream();
  });

  refreshServices = coalesced(async () => {
    const a = this.adapter;
    if (!a) return;
    try {
      const services = await a.services();
      if (this.adapter === a)
        this.commit({
          services: reuse(this.state.services, services, byId),
          servicesRev: this.state.servicesRev + 1,
        });
    } catch {
      /* keep the previous snapshot; the connection state tells the user */
    }
  });

  refreshDevices = coalesced(async () => {
    const a = this.adapter;
    if (!a) return;
    try {
      const devices = await a.devices();
      if (this.adapter === a)
        this.commit({ devices: reuse(this.state.devices, devices, byId) });
    } catch {
      /* keep the previous snapshot */
    }
  });

  refreshProposals = coalesced(async () => {
    const a = this.adapter;
    if (!a) return;
    try {
      const proposals = await a.proposals("all");
      if (this.adapter === a)
        this.commit({ proposals: newestFirst(proposals) });
    } catch {
      /* keep the previous snapshot */
    }
  });

  // --- Layer 5 snapshots (messages, contacts, fabric, nearby, panels) ---------------------------------

  refreshThreads = coalesced(async () => {
    const a = this.adapter;
    if (!a) return;
    try {
      const threads = await a.messages.threads();
      if (this.adapter === a)
        this.commit({ threads: reuse(this.state.threads, threads, byPeer) });
    } catch {
      /* keep the previous list */
    }
  });

  refreshContacts = coalesced(async () => {
    const a = this.adapter;
    if (!a) return;
    try {
      const contacts = await a.contacts.list();
      if (this.adapter === a)
        this.commit({
          contacts: reuse(this.state.contacts, contacts, byNodeId),
        });
    } catch {
      /* keep the previous list */
    }
  });

  refreshFabric = coalesced(async () => {
    const a = this.adapter;
    if (!a) return;
    try {
      const fabric = await a.fabric.status();
      if (this.adapter === a)
        this.commit({
          fabric: sameJson(this.state.fabric, fabric)
            ? this.state.fabric
            : fabric,
        });
    } catch {
      /* keep the previous snapshot */
    }
  });

  refreshNearby = coalesced(async () => {
    const a = this.adapter;
    if (!a) return;
    try {
      const sources = await a.nearby();
      if (this.adapter === a)
        this.commit({ nearby: sameSources(this.state.nearby, sources) });
    } catch {
      /* keep the previous snapshot */
    }
  });

  refreshPanels = coalesced(async () => {
    const a = this.adapter;
    if (!a) return;
    try {
      const panels = await a.panels.list();
      if (this.adapter === a)
        this.commit({ panels: reuse(this.state.panels, panels, byId) });
    } catch {
      /* keep the previous snapshot */
    }
  });

  /**
   * Load one conversation (the newest `limit` messages, default 100). While it loads the slot is `loading` (or keeps the
   * page it already had); a 404 reads `missing`. The result replaces the slot only when something changed. Calls for
   * the same conversation overlap freely: only the newest call's answer is taken, and an answer is laid over what a
   * `message` frame has already added rather than over it (see `mergeThreadPage`).
   */
  async loadThread(
    peer: NodeId,
    limit: number = THREAD_PAGE_LIMIT,
  ): Promise<void> {
    const a = this.adapter;
    if (!a) return;
    this.pageLimits.set(peer, limit);
    const gen = ++this.loadCounter;
    this.threadGen.set(peer, gen);
    const have = this.state.threadPages[peer];
    if (!have)
      this.commit({
        threadPages: {
          ...this.state.threadPages,
          [peer]: { state: "loading", page: null, error: null },
        },
      });
    try {
      const fetched = await a.messages.thread(peer, { limit });
      if (this.adapter !== a || this.threadGen.get(peer) !== gen) return; // detached, or a newer call is in flight
      const prev = this.state.threadPages[peer];
      const page = trimPage(
        mergeThreadPage(prev?.page, fetched),
        this.pageLimits.get(peer) ?? limit,
      );
      const slot: ThreadSlot =
        prev?.page && sameJson(prev.page, page)
          ? { ...prev, state: "ready", error: null }
          : { state: "ready", page, error: null };
      this.commit({ threadPages: { ...this.state.threadPages, [peer]: slot } });
    } catch (e) {
      if (this.adapter !== a || this.threadGen.get(peer) !== gen) return;
      const error = isApiError(e) ? e : null;
      const prev = this.state.threadPages[peer];
      const next: ThreadSlot =
        error?.status === 404
          ? { state: "missing", page: null, error }
          : {
              state: prev?.page ? "ready" : "error",
              page: prev?.page ?? null,
              error,
            };
      this.commit({ threadPages: { ...this.state.threadPages, [peer]: next } });
    }
  }

  // --- Layer 7 snapshots (relay status, registry) -------------------------------------------------------------------------

  refreshRelay = coalesced(async () => {
    const a = this.adapter;
    const load = this.relayLoader;
    if (!a || !load) return;
    try {
      const relay = await (await load()).status();
      if (this.adapter === a)
        this.commit({
          relay: sameJson(this.state.relay, relay) ? this.state.relay : relay,
        });
    } catch {
      /* keep the previous snapshot (an older node answers 404 and the slice stays as it was) */
    }
  });

  refreshRegistry = coalesced(async () => {
    const a = this.adapter;
    const load = this.relayLoader;
    if (!a || !load) return;
    try {
      const rows = await (await load()).registry();
      if (this.adapter === a)
        this.commit({ registry: reuse(this.state.registry, rows, byId) });
    } catch {
      /* keep the previous snapshot */
    }
  });

  // --- Layer 8 snapshot (storage status) ----------------------------------------------------------------------------------

  refreshStorage = coalesced(async () => {
    const a = this.adapter;
    const load = this.storageLoader;
    if (!a || !load) return;
    try {
      const storage = await (await load()).status();
      if (this.adapter === a)
        this.commit({
          storage: sameJson(this.state.storage, storage)
            ? this.state.storage
            : storage,
        });
    } catch {
      /* keep the previous snapshot (an older node answers 404 and the slice stays as it was) */
    }
  });

  /** Job frames received while a `GET /datasets` is in flight: they are newer than its snapshot and are folded back over it. */
  private datasetFrames = new Map<string, Job>();

  refreshDatasets = coalesced(async () => {
    const a = this.adapter;
    const load = this.storageLoader;
    if (!a || !load) return;
    try {
      this.datasetFrames = new Map();
      let datasets = await (await load()).datasets();
      // Same state, more bytes: a progress frame newer than the snapshot. A state change re-reads anyway, so it is left to that read.
      for (const job of this.datasetFrames.values()) {
        const snap = datasets.jobs.find((j) => j.id === job.id);
        if (snap && snap.state === job.state && job.done_bytes > snap.done_bytes) datasets = mergeJobFrame(datasets, job);
      }
      this.datasetFrames = new Map();
      if (this.adapter === a)
        this.commit({
          datasets: sameJson(this.state.datasets, datasets)
            ? this.state.datasets
            : datasets,
        });
    } catch {
      /* keep the previous listing (an older node answers 404 and the slice stays as it was) */
    }
  });

  // --- Layer 9 snapshots (the Repairs status, the incidents) ----------------------------------------------------------------

  refreshRepairs = coalesced(async () => {
    const a = this.adapter;
    const load = this.repairsLoader;
    if (!a || !load) return;
    try {
      const repairs = await (await load()).status();
      if (this.adapter === a)
        this.commit({
          repairs: sameJson(this.state.repairs, repairs)
            ? this.state.repairs
            : repairs,
        });
    } catch {
      /* keep the previous snapshot (an older node answers 404 and the slice stays as it was) */
    }
  });

  refreshIncidents = coalesced(async () => {
    const a = this.adapter;
    const load = this.repairsLoader;
    if (!a || !load) return;
    try {
      const incidents = await listAllIncidents(await load());
      if (this.adapter === a)
        this.commit({
          incidents: sameJson(this.state.incidents, incidents)
            ? this.state.incidents
            : incidents,
        });
    } catch {
      /* keep the previous list (an older node answers 404 and the slice stays as it was) */
    }
  });

  // --- Layer 6 snapshots (networks, conversations, edges, settings, components, transport) -------------------------

  refreshNetworks = coalesced(async () => {
    const a = this.adapter;
    if (!a) return;
    try {
      const networks = await a.networks.list();
      if (this.adapter === a)
        this.commit({ networks: reuse(this.state.networks, networks, byId) });
    } catch {
      /* keep the previous list */
    }
  });

  refreshEdges = coalesced(async () => {
    const a = this.adapter;
    if (!a) return;
    try {
      const edges = await a.bridge.edges();
      if (this.adapter === a)
        this.commit({ edges: reuse(this.state.edges, edges, byId) });
    } catch {
      /* keep the previous list */
    }
  });

  refreshBridgeSettings = coalesced(async () => {
    const a = this.adapter;
    if (!a) return;
    try {
      const settings = await a.bridge.settings();
      if (this.adapter === a)
        this.commit({
          bridgeSettings: sameJson(this.state.bridgeSettings, settings)
            ? this.state.bridgeSettings
            : settings,
        });
    } catch {
      /* keep the previous snapshot */
    }
  });

  refreshComponents = coalesced(async () => {
    const a = this.adapter;
    if (!a) return;
    try {
      const components = await a.bridge.components();
      if (this.adapter === a)
        this.commit({
          components: reuse(this.state.components, components, byId),
        });
    } catch {
      /* keep the previous list */
    }
  });

  refreshTransport = coalesced(async () => {
    const a = this.adapter;
    if (!a) return;
    try {
      const transport = await a.transport.status();
      if (this.adapter === a)
        this.commit({
          transport: sameJson(this.state.transport, transport)
            ? this.state.transport
            : transport,
        });
    } catch {
      /* keep the previous snapshot */
    }
  });

  /** Store a snapshot a write just returned (the page shows the node's answer at once; the next frame or reload confirms it). */
  adoptBridgeSettings(settings: BridgeSettings): void {
    this.commit({ bridgeSettings: settings });
  }
  adoptTransport(transport: TransportStatus): void {
    this.commit({ transport });
  }

  /** One network's conversations (channels, DMs, groups), most recent first. Calls for the same network coalesce. */
  refreshConversations = coalescedBy<NetworkId>(async (net) => {
    const a = this.adapter;
    if (!a) return;
    try {
      const list = await a.networks.conversations(net);
      if (this.adapter === a)
        this.commit({
          conversations: {
            ...this.state.conversations,
            [net]: sameConversations(this.state.conversations[net], list),
          },
        });
    } catch {
      /* keep the previous list */
    }
  });

  /**
   * Load one foreign conversation (the newest `limit` rows, default 100), keyed by its `fc-…` id. Overlapping calls for the same
   * conversation are fine: only the newest call's answer is taken, laid over what a frame already added (`mergeForeignPage`).
   */
  async loadForeign(
    net: NetworkId,
    conv: string,
    limit: number = FOREIGN_PAGE_LIMIT,
  ): Promise<void> {
    const a = this.adapter;
    if (!a) return;
    this.foreignLimits.set(conv, limit);
    const gen = ++this.loadCounter;
    this.foreignGen.set(conv, gen);
    const have = this.state.foreignPages[conv];
    if (!have)
      this.commit({
        foreignPages: {
          ...this.state.foreignPages,
          [conv]: { state: "loading", network: net, page: null, error: null },
        },
      });
    try {
      const fetched = await a.networks.conversation(net, conv, { limit });
      if (this.adapter !== a || this.foreignGen.get(conv) !== gen) return;
      const prev = this.state.foreignPages[conv];
      const page = trimForeign(
        mergeForeignPage(prev?.page, {
          conversation: fetched.conversation,
          messages: fetched.messages,
          more: fetched.more,
        }),
        this.foreignLimits.get(conv) ?? limit,
      );
      const slot: ForeignSlot =
        prev?.page && sameJson(prev.page, page)
          ? { ...prev, state: "ready", error: null }
          : { state: "ready", network: net, page, error: null };
      this.commit({
        foreignPages: { ...this.state.foreignPages, [conv]: slot },
      });
    } catch (e) {
      if (this.adapter !== a || this.foreignGen.get(conv) !== gen) return;
      const error = isApiError(e) ? e : null;
      const prev = this.state.foreignPages[conv];
      const next: ForeignSlot =
        error?.status === 404
          ? { state: "missing", network: net, page: null, error }
          : {
              state: prev?.page ? "ready" : "error",
              network: net,
              page: prev?.page ?? null,
              error,
            };
      this.commit({
        foreignPages: { ...this.state.foreignPages, [conv]: next },
      });
    }
  }

  /** Take a row the page just changed itself (a cancel deletes it) out of the held window before the node's frame arrives. */
  dropForeignRows(conv: string, ids: readonly string[]): void {
    const slot = this.state.foreignPages[conv];
    if (!slot?.page || ids.length === 0) return;
    const gone = new Set(ids);
    const messages = slot.page.messages.filter((m) => !gone.has(m.id));
    if (messages.length === slot.page.messages.length) return;
    this.commit({
      foreignPages: {
        ...this.state.foreignPages,
        [conv]: { ...slot, page: { ...slot.page, messages } },
      },
    });
  }

  /**
   * A view holds this conversation open (the foreign thread is mounted): a `new` frame on it is followed by a read of the newest
   * window WITHOUT `since_seq`, which is the read the node counts as a person reading (a `since_seq` tail never clears `unread`).
   * Returns the release for the effect's cleanup. Counted, so two views of one conversation do not release each other.
   */
  openForeign(conv: string): () => void {
    this.openConvs.set(conv, (this.openConvs.get(conv) ?? 0) + 1);
    return () => {
      const n = (this.openConvs.get(conv) ?? 0) - 1;
      if (n > 0) this.openConvs.set(conv, n);
      else this.openConvs.delete(conv);
    };
  }
  private readonly openConvs = new Map<string, number>();
  private unwatchVisibility: (() => void) | null = null;
  /**
   * A tab that was hidden when a text landed was not marked read (`isReading`): the tail read leaves `unread` alone. One listener,
   * registered by `attach` and removed by `detach` (not one per view), reads the newest window of every open conversation that still
   * shows unread the moment the page becomes visible, so the node counts it read, then refreshes that network's list. No timer.
   */
  private watchVisibility(): void {
    if (
      typeof document === "undefined" ||
      typeof document.addEventListener !== "function"
    )
      return;
    const doc = document;
    const onVisible = () => {
      try {
        if (doc.visibilityState !== "visible") return;
      } catch {
        return;
      }
      void this.markOpenRead();
    };
    doc.addEventListener("visibilitychange", onVisible);
    this.unwatchVisibility = () =>
      doc.removeEventListener("visibilitychange", onVisible);
  }
  private async markOpenRead(): Promise<void> {
    const a = this.adapter;
    if (!a) return;
    for (const conv of this.openConvs.keys()) {
      const slot = this.state.foreignPages[conv];
      if (!slot?.page) continue;
      const listed = this.state.conversations[slot.network]?.find(
        (c) => c.id === conv,
      );
      if (Math.max(listed?.unread ?? 0, slot.page.conversation.unread) <= 0)
        continue;
      await this.loadForeign(slot.network, conv, this.foreignLimits.get(conv));
      if (
        this.adapter === a &&
        this.state.conversations[slot.network] !== undefined
      )
        await this.refreshConversations(slot.network);
    }
  }
  /** Is somebody looking at this conversation right now (a view is mounted and the page is not hidden)? */
  private isReading(conv: string): boolean {
    if (!this.openConvs.has(conv)) return false;
    try {
      return (
        typeof document === "undefined" || document.visibilityState !== "hidden"
      );
    } catch {
      return true;
    }
  }

  /**
   * A `network_message` frame: it carries no text, so the open conversation refetches. A frame naming a row we hold re-reads from that row
   * (a state change sits below the newest `seq`); one that does not re-reads above our newest `seq` (coalesced channel traffic). A
   * `conversation` change (a row cancelled, a conversation added) reloads the whole window. A `new` text on a conversation a view is
   * reading re-reads the newest window instead (see `openForeign`), then the list, so the rail and the badge show the node's own
   * `unread` (0). The lists follow only where a view holds them: a network's conversations when something loaded them, and the
   * network list is not read here: the node publishes the `bridge` snapshot when a network's counts change (no timer), and that frame
   * carries the counts (see the `bridge` case of `applyFrame`).
   */
  private networkFrame(ev: NetworkMessageEvent): void {
    const slot = this.state.foreignPages[ev.conv];
    const held = this.state.conversations[ev.network] !== undefined;
    const reading =
      ev.change === "new" && !!slot?.page && this.isReading(ev.conv);
    if (slot?.page) {
      if (ev.change === "conversation")
        void this.loadForeign(
          ev.network,
          ev.conv,
          this.foreignLimits.get(ev.conv),
        );
      else void this.refreshForeignTail(ev);
    }
    // A read in progress refreshes the list itself once the node has counted it read; a list read now would show the old count.
    if (held && !reading) void this.refreshConversations(ev.network);
  }

  private readonly tailLane = coalescedBy<string>(async (conv) => {
    const a = this.adapter;
    const slot = this.state.foreignPages[conv];
    const ev = this.tailEvents.get(conv);
    this.tailEvents.delete(conv);
    if (!a || !slot?.page || !ev) return;
    // A new text on a conversation somebody is reading: the node counts a read without `since_seq` as the person reading it.
    if (ev.change === "new" && this.isReading(conv)) {
      await this.loadForeign(slot.network, conv, this.foreignLimits.get(conv));
      if (
        this.adapter === a &&
        this.state.conversations[slot.network] !== undefined
      )
        await this.refreshConversations(slot.network);
      return;
    }
    const held = slot.page.messages;
    const row = ev.id ? held.find((m) => m.id === ev.id) : undefined;
    const since = row ? Math.max(0, row.seq - 1) : topSeq(held);
    try {
      const tail = await a.networks.conversation(slot.network, conv, {
        sinceSeq: since,
        limit: FOREIGN_PAGE_LIMIT,
      });
      if (this.adapter !== a) return;
      const cur = this.state.foreignPages[conv];
      if (!cur?.page) return;
      // More than a tail's worth arrived: the window itself is stale.
      if (tail.more)
        return void this.loadForeign(
          slot.network,
          conv,
          this.foreignLimits.get(conv),
        );
      const merged = trimForeign(
        applyForeignTail(cur.page, {
          conversation: tail.conversation,
          messages: tail.messages,
          more: tail.more,
        }),
        this.foreignLimits.get(conv) ?? FOREIGN_PAGE_LIMIT,
      );
      if (sameJson(cur.page, merged)) return;
      this.commit({
        foreignPages: {
          ...this.state.foreignPages,
          [conv]: { ...cur, state: "ready", page: merged, error: null },
        },
      });
    } catch {
      /* the next frame or a reload brings it */
    }
  });
  /** The newest frame per conversation waiting for its tail pass (older ones are covered by it). */
  private readonly tailEvents = new Map<string, NetworkMessageEvent>();
  private refreshForeignTail(ev: NetworkMessageEvent): Promise<void> {
    const waiting = this.tailEvents.get(ev.conv);
    // A frame that names a row we hold must not be replaced by a later nameless one: the state change sits below the newest `seq`.
    // A `new` text that is waiting stays `new` when a state frame replaces it: the read that marks the conversation read is still owed.
    if (!waiting || ev.id)
      this.tailEvents.set(
        ev.conv,
        waiting?.change === "new" && ev.change !== "new"
          ? { ...ev, change: "new" }
          : ev,
      );
    return this.tailLane(ev.conv);
  }

  /** Load this node's own card once (public material; it only changes when the identity does). */
  loadOwnCard = coalesced(async () => {
    const a = this.adapter;
    if (!a || this.state.ownCard) return;
    try {
      const card = await a.contacts.ownCard();
      if (this.adapter === a) this.commit({ ownCard: card });
    } catch {
      /* the view says the card could not be loaded; asking again is a remount */
    }
  });
}

function isMessageFrame(d: unknown): d is MessageChangeEvent {
  const x = d as Partial<MessageChangeEvent> | null;
  return (
    !!x &&
    typeof x === "object" &&
    typeof x.peer === "string" &&
    !!x.message &&
    typeof x.message === "object" &&
    typeof x.message.id === "string"
  );
}

function isNetworkFrame(d: unknown): d is NetworkMessageEvent {
  const x = d as Partial<NetworkMessageEvent> | null;
  return (
    !!x &&
    typeof x === "object" &&
    typeof x.network === "string" &&
    typeof x.conv === "string" &&
    typeof x.change === "string"
  );
}

function isContactFrame(d: unknown): d is ContactChangeEvent {
  const x = d as Partial<ContactChangeEvent> | null;
  return (
    !!x &&
    typeof x === "object" &&
    !!x.contact &&
    typeof x.contact === "object" &&
    typeof x.contact.node_id === "string"
  );
}

function isRelayStatus(d: unknown): d is RelayStatus {
  const x = d as Partial<RelayStatus> | null;
  return (
    !!x &&
    typeof x === "object" &&
    !!x.gateway &&
    typeof x.gateway === "object" &&
    Array.isArray(x.paired_hubs)
  );
}

function isStorageStatus(d: unknown): d is StorageStatus {
  const x = d as Partial<StorageStatus> | null;
  return (
    !!x &&
    typeof x === "object" &&
    !!x.disk &&
    typeof x.disk === "object" &&
    !!x.keep &&
    typeof x.keep === "object" &&
    Array.isArray(x.classes) &&
    Array.isArray(x.notices)
  );
}

/**
 * A `storage` frame over what the slice holds: the frame's classes replace the budgeted ones in place, the classes only a request can
 * measure (`datasets`, `updates`, `components`, `bridge`, `kb`) and the `settings` stay as the last `GET /storage` left them.
 */
export function mergeStorageFrame(
  prev: StorageStatus | null,
  frame: StorageStatus,
): StorageStatus {
  if (!prev) return frame;
  const byClass = new Map(frame.classes.map((c) => [c.id, c] as const));
  const kept = prev.classes.map((c) => byClass.get(c.id) ?? c);
  const added = frame.classes.filter(
    (c) => !prev.classes.some((p) => p.id === c.id),
  );
  const out: StorageStatus = { ...frame, classes: [...kept, ...added] };
  if (frame.settings === undefined && prev.settings !== undefined)
    out.settings = prev.settings;
  return sameJson(prev, out) ? prev : out;
}

function isIncident(d: unknown): d is Incident {
  const x = d as Partial<Incident> | null;
  return (
    !!x &&
    typeof x === "object" &&
    typeof x.id === "string" &&
    typeof x.state === "string" &&
    !!x.last &&
    typeof x.last === "object" &&
    typeof x.last.seq === "number" &&
    !!x.fingerprint &&
    typeof x.fingerprint === "object" &&
    Array.isArray(x.attempts)
  );
}

/** Every incident of a state (or of any), walking `next_after_seq` until it is null; stops on a cursor that does not advance. */
export async function listAllIncidents(a: Pick<RepairsAdapter, "incidents">, state?: "open" | "closed"): Promise<Incident[]> {
  const byId = new Map<string, Incident>();
  let after: number | undefined;
  for (let page = 0; page < 1000; page++) {
    const r = await a.incidents({ ...(state === undefined ? {} : { state }), ...(after === undefined ? {} : { after_seq: after }), limit: 1000 });
    for (const i of r.incidents) byId.set(i.id, i); // a recurrence moves `last.seq`, so a row can come again: the newest copy wins
    if (r.next_after_seq === null || (after !== undefined && r.next_after_seq <= after)) break;
    after = r.next_after_seq;
  }
  return [...byId.values()].sort((a, b) => a.last.seq - b.last.seq);
}

/** An `incident` frame over a loaded list: the incident replaces its older copy by `id` (or joins), and the list stays in `last.seq` order. */
export function mergeIncidentFrame(list: readonly Incident[], frame: Incident): Incident[] {
  const out = list.filter((i) => i.id !== frame.id);
  out.push(frame);
  return out.sort((a, b) => a.last.seq - b.last.seq);
}

function isJob(d: unknown): d is Job {
  const x = d as Partial<Job> | null;
  return (
    !!x &&
    typeof x === "object" &&
    typeof x.id === "string" &&
    typeof x.state === "string" &&
    typeof x.publisher === "string" &&
    typeof x.entry === "string" &&
    typeof x.version === "string" &&
    typeof x.done_bytes === "number" &&
    typeof x.total_bytes === "number"
  );
}

/** A `dataset` frame over a loaded listing: the job replaces its own row (by id) or joins the list; nothing else moves. */
export function mergeJobFrame(prev: DatasetsListing, job: Job): DatasetsListing {
  const i = prev.jobs.findIndex((j) => j.id === job.id);
  if (i >= 0 && sameJson(prev.jobs[i], job)) return prev;
  const jobs = i >= 0 ? prev.jobs.map((j, k) => (k === i ? job : j)) : [...prev.jobs, job];
  return { ...prev, jobs };
}

/** The app-wide store. Tests construct their own ApiStore. */
export const apiStore = new ApiStore();
