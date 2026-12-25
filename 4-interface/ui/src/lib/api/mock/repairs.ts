// Layer 9 mock (os/9-evolution/README.md §3.4, §3.5, §18): the Repairs status, the incidents and their dismissal, the audit trail and the
// `incident` frame, for part 1 of the contract (task C1), and the incident task and the playbooks of part 2 (task C2) and the changes and attempts of part 3 (task C3) and the settings and fixes of part 4 (task C4; the consent texts here are stand-ins, the node holds §17.2's) and the drafts of part 5 (task C5; the two files are stand-ins, the node renders §9's). The routes are synchronous and throw ApiError; the adapter (index.ts) wraps
// them in its latency, auth gate and structuredClone, and republishes the frames this file hands to `publish`. The verdict and the open
// count are computed from the incidents held; the verdict is always `clear` here (the mock holds no proposal, confirm or refusal yet). Nothing here is imported by production code.
import { ApiError } from "../problem";
import type { DraftQuery, IncidentQuery, PageQuery } from "../repairs";
import { DRAFT_STATES, FIXES_RECEIVE, FIXES_SEND, INCIDENT_TASK_MODES, REPAIRS_AUTONOMY, REPAIRS_NOTIFY, type AttemptState, type AuditEntry, type Change, type ChangeList, type Draft, type DraftList, type EventsFrame, type Incident, type IncidentList, type IncidentTaskAccepted, type IncidentTaskMode, type Fix, type FixList, type FixSend, type Playbook, type PlaybookList, type Problem, type ProblemCode, type RepairAudit, type RepairsSettings, type RepairsSettingsPatch, type RepairsStatus } from "../types";
import { buildChange, buildFix, buildIncident, buildRepairsSettings, buildRepairsStatus } from "./fixtures";

const problem = (status: number, code: ProblemCode, title: string, detail?: string): ApiError => {
  const p: Problem = { type: "about:blank", title, status, code, ...(detail === undefined ? {} : { detail }) };
  return new ApiError(p);
};

const MAX_OPEN = 64;
const NODE_ID = /^[0-9a-f]{64}$/;
/** The mock node's own id, written into a download only when asked. */
const NODE = "9".repeat(64);
const PAGE_MAX = 1000;
/** The hash the mock's blocked restore asks the person to echo. */
export const RESTORE_HASH = "b".repeat(64);
/** The hashes the mock's three Layer 9 consents ask the person to echo. */
export const CONSENT_HASHES = { heal_delegate: "c".repeat(64), heal_serve: "d".repeat(64), fix_send: "e".repeat(64) } as const;
/** The mock's home hub. */
export const HUB_ID = "f".repeat(64);

const consentNeeded = (action: keyof typeof CONSENT_HASHES, subject: string): ApiError => {
  const consent = { action, subject, warning_text: `Stand-in ${action} consent for ${subject}.`, hash: CONSENT_HASHES[action], addons: [] };
  return new ApiError({ type: "about:blank", title: "Consent required", status: 409, code: "consent_required", consent });
};

export interface RepairsMockDeps {
  /** Publish a frame on the mock's bus; returns its id. */
  publish(frame: EventsFrame): number;
  /** Whether the caller is on the node itself; absent reads true. */
  loopback?(): boolean;
}

/** The synchronous routes; index.ts wraps each in its latency, auth gate and clone. */
export interface RepairsRoutes {
  status(): RepairsStatus;
  incidents(query?: IncidentQuery): IncidentList;
  incident(id: string): Incident;
  dismissIncident(id: string): void;
  incidentTask(id: string, mode: IncidentTaskMode): IncidentTaskAccepted | null;
  playbooks(): PlaybookList;
  audit(query?: PageQuery): RepairAudit;
  changes(query?: PageQuery): ChangeList;
  undoChange(id: string): void;
  confirmAttempt(id: string): void;
  restoreAttempt(id: string, accept_warning?: string): void;
  dismissAttempt(id: string): void;
  settings(): RepairsSettings;
  patchSettings(patch: RepairsSettingsPatch): RepairsSettings;
  fixes(query?: PageQuery): FixList;
  fix(id: string): Fix;
  sendFix(id: string, send: FixSend): void;
  drafts(query?: DraftQuery): DraftList;
  draftMbox(id: string, includeNodeId?: boolean): string;
  draftPr(id: string, includeNodeId?: boolean): string;
  /** Mock controls for tests and scenario scripts. */
  readonly control: {
    /** Open an incident (the next number picks its id and `seq`), one `incident` frame; past 64 open it opens nothing and `overflow` counts. Returns the incident, or null on overflow. */
    open(patch?: Partial<Incident>): Incident | null;
    /** Close an incident as `self_recovered` (or another outcome): one `incident` frame. */
    close(id: string, outcome?: Incident["outcome"]): void;
    /** The store's state as `GET /repairs` reports it. */
    setStore(state: RepairsStatus["store"]["state"], reason?: string | null): void;
    /** Whether a local agent runs (default yes). Without one, `diagnose` answers 204 and the other modes 409 `component_unavailable`. */
    setAgent(runs: boolean): void;
    /** The task running for this incident is over: another may start. */
    finishTask(id: string): void;
    /** Add one audit entry (the next `seq`). */
    audit(entry: Partial<AuditEntry> & Pick<AuditEntry, "kind">): AuditEntry;
    /** A kept change (the next `seq` is its `kept_seq`). */
    keep(patch?: Partial<Change>): Change;
    /** Put one attempt in a state (`awaiting_confirm`, `revert_blocked`, …). */
    setAttempt(id: string, state: AttemptState): void;
    attemptState(id: string): AttemptState | undefined;
    /** Another change holds the node: the Undo and the restore answer 409 `busy` with its attempt's id. */
    setBusy(attemptId: string | null): void;
    /** Whether this node is a hub and whether its `opencode` component is enabled (default neither). */
    setHub(isHub: boolean, opencode?: boolean): void;
    /** Hold a fix (the next `seq`); a fix with an id already held replaces it. */
    addFix(patch?: Partial<Fix>): Fix;
    /** The enrolled home hub (default `HUB_ID`), or none. */
    setHomeHub(id: string | null): void;
    /** Hold a draft (the next number picks its id and `seq`), `open` by default. */
    addDraft(patch?: Partial<Draft>): Draft;
  };
}

const PLAYBOOKS: Playbook[] = [
  { slug: "repair-model-child-exit", schema: 1, state: "loaded", reason: null },
  { slug: "repair-transport-stack-down", schema: 2, state: "refused", reason: "unsupported grammar 2, needs release newer than 2026.12.0 (schema: this release reads grammar 1 to 1)" },
];

/** `after_seq` and `limit` as the node reads them: a whole number, `limit` 1..=1000 and 1000 when absent; anything else is 400 `bad_request`. */
function paging(q: PageQuery | undefined): { after: number | undefined; limit: number } {
  const after = q?.after_seq;
  const limit = q?.limit ?? PAGE_MAX;
  if (after !== undefined && (!Number.isSafeInteger(after) || after < 0)) throw problem(400, "bad_request", "Bad request", "after_seq is not a whole number");
  if (!Number.isSafeInteger(limit) || limit < 1 || limit > PAGE_MAX) throw problem(400, "bad_request", "Bad request", "limit is 1 to 1000");
  return { after, limit };
}

export function createRepairsMock(deps: RepairsMockDeps): RepairsRoutes {
  const rows: Incident[] = [];
  const audit: AuditEntry[] = [];
  let seq = 0;
  let overflow = 0;
  let store: RepairsStatus["store"] = { state: "open", reason: null };
  let agent = true;
  let tasks = 0;
  const running = new Set<string>();
  const changes: Change[] = [];
  const attempts = new Map<string, AttemptState>();
  let holder: string | null = null;
  let settings = buildRepairsSettings();
  let hub = false;
  let opencode = false;
  let homeHub: string | null = HUB_ID;
  const fixes: { seq: number; fix: Fix }[] = [];
  const addFix = (patch?: Partial<Fix>): Fix => {
    seq += 1;
    const f: Fix = { ...buildFix(seq), ...patch };
    const old = fixes.findIndex((r) => r.fix.id === f.id);
    if (old >= 0) fixes.splice(old, 1);
    fixes.push({ seq, fix: f });
    return structuredClone(f);
  };
  const drafts: { seq: number; draft: Draft }[] = [];
  const draftRow = (id: string): { seq: number; draft: Draft } => {
    if (store.state === "unavailable") throw problem(503, "store_unavailable", "Store unavailable");
    const r = drafts.find((x) => x.draft.id === id);
    if (!r) throw problem(404, "not_found", "Not found", "No such draft.");
    return r;
  };
  const author = (includeNodeId: boolean): string => (includeNodeId ? `mock node ${NODE}` : "mock node");
  const free = (): void => {
    if (holder) throw problem(409, "busy", "Busy", holder);
  };
  const storeTakesWrites = (): void => {
    if (store.state === "unavailable") throw problem(503, "store_unavailable", "Store unavailable");
    if (store.state === "full") throw problem(409, "heal_full", "Repairs storage is full", "Free space on the Storage page.");
  };
  const attemptIn = (id: string, ...states: AttemptState[]): void => {
    const state = attempts.get(id);
    if (state === undefined || !states.includes(state)) throw problem(404, "not_found", "Not found", "No such attempt waits.");
  };

  const frame = (i: Incident): void => void deps.publish({ event: "incident", data: structuredClone(i) });
  const find = (id: string): Incident => {
    const i = rows.find((r) => r.id === id);
    if (!i) throw problem(404, "not_found", "Not found", "No such incident.");
    return i;
  };

  return {
    status() {
      const open = rows.filter((r) => r.state === "open").length;
      return { ...buildRepairsStatus(), verdict: "clear", open, overflow, store: { ...store } };
    },
    incidents(query) {
      const { after, limit } = paging(query);
      if (query?.state !== undefined && query.state !== "open" && query.state !== "closed") throw problem(400, "bad_request", "Bad request", "state is open or closed");
      const all = rows.filter((r) => (query?.state === undefined || r.state === query.state) && (after === undefined || r.last.seq > after)).sort((a, b) => a.last.seq - b.last.seq);
      const page = all.slice(0, limit);
      return { schema: 1, incidents: structuredClone(page), next_after_seq: page.length === all.length ? null : page[page.length - 1]!.last.seq };
    },
    incident: (id) => structuredClone(find(id)),
    dismissIncident(id) {
      const i = find(id);
      if (i.state === "closed") return;
      seq += 1;
      i.state = "closed";
      i.outcome = "dismissed";
      i.dismissed = { cause_id: i.diagnosis?.cause_id ?? null };
      i.closed = { ...i.last, seq };
      i.last = { ...i.last, seq };
      audit.push({ seq: (seq += 1), boot_id: i.last.boot_id, mono_ms: i.last.mono_ms, kind: "dismissed", proposal_id: null, action_hash: null, probe_result: null, revert_result: null, confirmer: null, by: "human" });
      frame(i);
    },
    incidentTask(id, mode) {
      find(id);
      if (!INCIDENT_TASK_MODES.includes(mode)) throw problem(400, "bad_request", "Bad request", "mode is diagnose, explain, kb_draft or patch");
      storeTakesWrites();
      if (running.has(id)) throw problem(409, "busy", "Busy", "A task is already running for this incident.");
      if (mode === "patch") throw problem(409, "needs_hub", "Needs a hub", "Code drafts run on a hub that opted in.");
      if (!agent) {
        if (mode === "diagnose") return null;
        throw problem(409, "component_unavailable", "No local AI", "This node runs no agent.");
      }
      running.add(id);
      return { schema: 1, task_id: `task-${++tasks}` };
    },
    playbooks: () => ({ schema: 1, playbooks: structuredClone(PLAYBOOKS) }),
    audit(query) {
      const { after, limit } = paging(query);
      const all = audit.filter((a) => after === undefined || a.seq > after);
      const page = all.slice(0, limit);
      return { schema: 1, entries: structuredClone(page), next_after_seq: page.length === all.length ? null : page[page.length - 1]!.seq };
    },
    changes(query) {
      const { after, limit } = paging(query);
      const all = changes.filter((c) => after === undefined || c.kept_seq > after);
      const page = all.slice(0, limit);
      return { schema: 1, changes: structuredClone(page), next_after_seq: page.length === all.length ? null : page[page.length - 1]!.kept_seq };
    },
    undoChange(id) {
      const c = changes.find((r) => r.attempt_id === id);
      if (!c) throw problem(404, "not_found", "Not found", "No such change.");
      free();
      if (c.undo_reason === "changed_since") throw problem(409, "changed_since", "Changed since, cannot undo");
      if (!c.undo_available) throw problem(409, "nothing_to_undo", "Nothing to undo");
      c.undo_available = false;
      c.undo_reason = "not_kept";
    },
    confirmAttempt(id) {
      if (!attempts.has(id)) throw problem(404, "not_found", "Not found", "No such attempt.");
      if (attempts.get(id) !== "awaiting_confirm") throw problem(409, "confirm_window_closed", "The confirm window closed");
      attempts.set(id, "kept");
    },
    restoreAttempt(id, accept_warning) {
      attemptIn(id, "revert_blocked");
      free();
      if (accept_warning !== RESTORE_HASH) {
        const consent = { action: "component_enable" as const, subject: "kiwix", warning_text: "Turn this on again to restore it.", hash: RESTORE_HASH, addons: [] };
        throw new ApiError({ type: "about:blank", title: "Consent required", status: 409, code: "consent_required", consent });
      }
      attempts.set(id, "reverted");
    },
    dismissAttempt(id) {
      attemptIn(id, "revert_blocked", "revert_failed");
      attempts.set(id, "dismissed");
    },
    settings: () => structuredClone(settings),
    patchSettings(patch) {
      if (deps.loopback && !deps.loopback()) throw problem(403, "loopback_only", "Available on the node itself", "Change this from the machine the node runs on.");
      const { accept_warning, ...rest } = patch;
      const values: Record<string, readonly unknown[]> = {
        "heal.autonomy": REPAIRS_AUTONOMY,
        "heal.fixes.receive": FIXES_RECEIVE,
        "heal.fixes.send": FIXES_SEND,
        "heal.notify": REPAIRS_NOTIFY,
        "heal.ask_hub": [true, false],
        "heal.serve_members": [true, false],
        "heal.code_drafts": [true, false],
      };
      for (const [key, value] of Object.entries(rest)) {
        const ids = key === "heal.fixes.senders" && Array.isArray(value) && value.length <= 8 && value.every((v) => typeof v === "string" && NODE_ID.test(v));
        if (!ids && !values[key]?.includes(value)) throw problem(400, "bad_request", "Bad request", `${key} does not take that value`);
      }
      if (!hub && (rest["heal.serve_members"] || rest["heal.code_drafts"] || rest["heal.fixes.receive"] === "paired_hubs")) throw problem(409, "needs_hub", "Needs a hub");
      if (rest["heal.ask_hub"] && !homeHub) throw problem(409, "needs_hub", "Needs a hub", "Join a hub first.");
      if (rest["heal.code_drafts"] && !opencode) throw problem(409, "component_unavailable", "No coding agent", "Enable the opencode component first.");
      if (rest["heal.ask_hub"] && !settings["heal.ask_hub"] && accept_warning !== CONSENT_HASHES.heal_delegate) throw consentNeeded("heal_delegate", homeHub!.slice(0, 8));
      if (rest["heal.serve_members"] && !settings["heal.serve_members"] && accept_warning !== CONSENT_HASHES.heal_serve) throw consentNeeded("heal_serve", "this-hub");
      settings = { ...settings, ...rest };
      return structuredClone(settings);
    },
    fixes(query) {
      const { after, limit } = paging(query);
      const all = fixes.filter((r) => after === undefined || r.seq > after);
      const page = all.slice(0, limit);
      return { schema: 1, fixes: page.map((r) => structuredClone(r.fix)), next_after_seq: page.length === all.length ? null : page[page.length - 1]!.seq };
    },
    fix(id) {
      const r = fixes.find((x) => x.fix.id === id);
      if (!r) throw problem(404, "not_found", "Not found", "No such fix.");
      return structuredClone(r.fix);
    },
    sendFix(id, send) {
      const c = changes.find((r) => r.attempt_id === id);
      if (!c) throw problem(404, "not_found", "Not found", "No such change.");
      if (!NODE_ID.test(send.to)) throw problem(400, "bad_request", "Bad request", "to is a NodeId");
      storeTakesWrites();
      const mode = settings["heal.fixes.send"];
      if (mode === "off" || (mode === "home_hub" && send.to !== homeHub)) throw problem(409, "refused", "Refused", "Sending fixes to that node is not turned on.");
      if (send.accept_warning !== CONSENT_HASHES.fix_send) throw consentNeeded("fix_send", send.to.slice(0, 8));
      addFix({ direction: "sent", state: "sent", shown: "sent", actions: [{ action: { action: c.action }, shown_as: "action" }] });
    },
    drafts(query) {
      const { after, limit } = paging(query);
      if (store.state === "unavailable") throw problem(503, "store_unavailable", "Store unavailable");
      if (query?.state !== undefined && !DRAFT_STATES.includes(query.state)) throw problem(400, "bad_request", "Bad request", "state is open or exported");
      const all = drafts.filter((r) => (query?.state === undefined || r.draft.state === query.state) && (after === undefined || r.seq > after)).sort((a, b) => a.seq - b.seq);
      const page = all.slice(0, limit);
      return { schema: 1, drafts: page.map((r) => structuredClone(r.draft)), next_after_seq: page.length === all.length ? null : page[page.length - 1]!.seq };
    },
    draftMbox(id, includeNodeId = false) {
      const r = draftRow(id);
      if (r.draft.state === "open") {
        r.draft.state = "exported";
        r.seq = seq += 1;
      }
      return `From ${"0".repeat(40)} Mon Sep 17 00:00:00 2001\nFrom: ${author(includeNodeId)} <node@111.invalid>\nSubject: [PATCH] ${r.draft.title}\n`;
    },
    draftPr(id, includeNodeId = false) {
      const r = draftRow(id);
      return `## 111 fix ${r.draft.id}\n\n- Author node: ${author(includeNodeId)}\n`;
    },
    control: {
      addDraft(patch) {
        seq += 1;
        const d: Draft = { id: `dft-${seq.toString(16).padStart(12, "0")}`, class: "code", state: "open", incident_id: null, title: "Retry the transport stack after a failed probe", issue_url: null, ...patch };
        drafts.push({ seq, draft: d });
        return structuredClone(d);
      },
      setHub(isHub, enabled = false) {
        hub = isHub;
        opencode = enabled;
      },
      addFix,
      setHomeHub(id) {
        homeHub = id;
      },
      keep(patch) {
        seq += 1;
        const c: Change = { ...buildChange(seq), ...patch };
        changes.push(c);
        return structuredClone(c);
      },
      setAttempt(id, state) {
        attempts.set(id, state);
      },
      attemptState: (id) => attempts.get(id),
      setBusy(attemptId) {
        holder = attemptId;
      },
      open(patch) {
        if (rows.filter((r) => r.state === "open").length >= MAX_OPEN) {
          overflow += 1;
          return null;
        }
        seq += 1;
        const base = buildIncident(seq);
        const i: Incident = { ...base, ...patch, id: patch?.id ?? base.id };
        rows.push(i);
        frame(i);
        return structuredClone(i);
      },
      close(id, outcome = "self_recovered") {
        const i = find(id);
        seq += 1;
        i.state = "closed";
        i.outcome = outcome;
        i.last = { ...i.last, seq };
        i.closed = { ...i.last };
        frame(i);
      },
      setStore(state, reason = null) {
        store = { state, reason: state === "open" ? null : reason };
      },
      setAgent(runs) {
        agent = runs;
      },
      finishTask(id) {
        running.delete(id);
      },
      audit(entry) {
        seq += 1;
        const e: AuditEntry = { seq, boot_id: "3f2a9c1e5b7d4a0c8e6f1b2d9a7c5e30", mono_ms: 41_000 + seq, proposal_id: null, action_hash: null, probe_result: null, revert_result: null, confirmer: null, by: "daemon", ...entry };
        audit.push(e);
        return structuredClone(e);
      },
    },
  };
}
