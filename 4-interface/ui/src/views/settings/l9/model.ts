// Pure helpers for the Repairs page (os/9-evolution/README.md §7.6, §7.8, §14.1, §14.2, §14.5). No React and no DOM; the adapter is only a
// type here. Nothing here starts a timer. Everything a model, a peer or a log wrote is untrusted: cleaned and clipped, drawn as text.
import type { apiStore } from "../../../lib/api";
import { cleanPeerText } from "../../../lib/api/messages";
import { isApiError } from "../../../lib/api/problem";
import type { RepairsAdapter } from "../../../lib/api/repairs";
import type { Attempt, Change, ConsentRequired, Incident, IncidentTaskMode, Proposal, RepairsStatus, RepairsStore } from "../../../lib/api/types";
import { formatWhen } from "../model";

/** Untrusted text for display: control and bidi characters out, at most `max` characters. */
export function quoted(v: unknown, max = 512): string {
  if (v === undefined || v === null) return "";
  const s = cleanPeerText(typeof v === "string" ? v : JSON.stringify(v));
  const chars = Array.from(s);
  return chars.length <= max ? s : `${chars.slice(0, max - 1).join("")}…`;
}

// ---------------------------------------------------------------- verdict and store line (§14.1)

export function verdictText(s: Pick<RepairsStatus, "verdict" | "needs_you">): string {
  if (s.verdict === "confirm") return "A change is waiting for your confirmation";
  if (s.verdict === "clear") return "Nothing needs repair.";
  const n = s.needs_you.length;
  return n === 1 ? "1 repair is waiting for you." : `${n} repairs are waiting for you.`;
}

/** "Is anything broken": the open incidents the node counts, and those past its bound. */
export function openText(s: Pick<RepairsStatus, "open" | "overflow">): string {
  const open = s.open === 0 ? "No problem is open on this node." : s.open === 1 ? "1 problem is open." : `${s.open} problems are open.`;
  return s.overflow > 0 ? `${open} ${s.overflow} more could not be recorded, because 64 are already open.` : open;
}

export interface StoreLine {
  text: string;
  /** The Storage page's export offer (§4.1 rule 4). */
  href?: string;
}

export function storeLine(store: RepairsStore): StoreLine | null {
  switch (store.state) {
    case "full":
      return { text: "The repairs store is full. New records are not written until you make room.", href: "/settings/l8" };
    case "unavailable":
      return { text: `The repairs store is unavailable: ${quoted(store.reason, 128) || "no reason given"}. What is recorded now is held in memory only.` };
    case "journal":
      return { text: "Repairs wait for the store. Until it is there, the node keeps only a short record." };
    default:
      return null;
  }
}

// ---------------------------------------------------------------- proposals

export interface RepairAction {
  action: string;
  [k: string]: unknown;
}

export interface RepairBody {
  why: string;
  cause: string;
  incident: string;
  actions: RepairAction[];
}

/** A `repair`, `fix` or `human_step` body (§7.3): one JSON object. Anything else is null and is shown as plain text. */
export function parseRepairBody(body: string): RepairBody | null {
  try {
    const v = JSON.parse(body) as Record<string, unknown> | null;
    if (typeof v?.why !== "string" || !Array.isArray(v.actions)) return null;
    if (!v.actions.every((a) => typeof (a as RepairAction | null)?.action === "string")) return null;
    const s = (x: unknown): string => (typeof x === "string" ? x : "");
    return { why: v.why, cause: s(v.cause), incident: s(v.incident), actions: v.actions as RepairAction[] };
  } catch {
    return null;
  }
}

export interface ActionWords {
  /** The capability probe the action is checked with (§7.2). */
  probe: string;
  /** §7.2's "Not undone" column. */
  notUndone: string;
}

const AS_BUILT = "the change is checked for up to 30 seconds and put back if it does not work";

/** §7.2's probe and "Not undone" columns, by action name. */
export function actionWords(a: RepairAction): ActionWords {
  const key = typeof a.key === "string" ? a.key : "";
  switch (a.action) {
    case "service.restart":
      return { probe: "the service is out of error and did not exit again, within 30 seconds", notUndone: "the restart and what the service held in memory. A restart cannot be undone" };
    case "identify":
      return { probe: "none: it runs once", notUndone: "nothing" };
    case "rns.posture.set":
      return { probe: AS_BUILT, notUndone: "the Reticulum restart and the links it dropped" };
    case "rns.interface.upsert":
    case "rns.interface.remove":
    case "radio.region.set":
      return { probe: AS_BUILT, notUndone: "nothing" };
    case "settings.set":
      return {
        probe: key.startsWith("fabric.quota.") ? "the node reports the new quota" : "the listener is in the state that was set",
        notUndone: key.startsWith("fabric.quota.") ? "stored items that a lower limit removes" : "nothing",
      };
    case "component.enable":
      return { probe: "the component is running and healthy", notUndone: "the installed files and your recorded acceptance of its notice" };
    case "component.disable":
      return { probe: "the component is stopped", notUndone: "nothing" };
    case "bridge.edge.pause":
      return { probe: "the relay reads the new values", notUndone: "nothing" };
    case "bridge.edge.set":
      return { probe: "the relay reads the new values", notUndone: "copies already relayed" };
    case "bridge.order.set":
      return { probe: "the file reads back with that order", notUndone: "nothing" };
    case "advise":
    case "human_step":
      return { probe: "none: nothing runs", notUndone: "nothing runs" };
    default:
      return { probe: "unknown: this node does not apply this action", notUndone: "unknown" };
  }
}

/** Everything an action carries but its name, so nothing that would run is left off the card. */
export const actionArgs = ({ action: _name, ...args }: RepairAction): string =>
  Object.entries(args)
    .map(([k, v]) => `${quoted(k, 40)}: ${quoted(v, 2100)}`)
    .join("\n");

/** The route fragment of a received fix's full review screen (§11.4 step 7), the only place it is accepted. */
export const REVIEW_PREFIX = "fix=";
export const reviewHref = (proposalId: string): string => `/settings/l9#${REVIEW_PREFIX}${encodeURIComponent(proposalId)}`;

// ---------------------------------------------------------------- display phases (§14.2)

export const PHASES = [
  "open",
  "diagnosing",
  "proposed",
  "applying",
  "kept",
  "resolved",
  "reverted",
  "revert_failed",
  "dismissed",
  "refused",
  "unable_to_diagnose",
  "revert_blocked",
  "awaiting_confirm",
] as const;
export type Phase = (typeof PHASES)[number];

export const PHASE_WORD: Record<Phase, string> = {
  open: "open",
  diagnosing: "diagnosing",
  proposed: "waiting for you",
  applying: "applying",
  kept: "kept",
  resolved: "resolved",
  reverted: "reverted",
  revert_failed: "reverting failed",
  dismissed: "dismissed",
  refused: "refused",
  unable_to_diagnose: "unable to diagnose",
  revert_blocked: "revert blocked",
  awaiting_confirm: "waiting for your confirm",
};

export interface PhaseContext {
  proposals: readonly Proposal[] | null;
  needs: RepairsStatus["needs_you"];
  /** A task for this incident is running (`stillRunning`). */
  running: boolean;
}

const repairKinds = new Set(["repair", "fix", "human_step"]);
// A body is up to 16 KiB and a fix's is a peer's: each list is parsed once, however many rows ask.
const byIncident = new WeakMap<readonly Proposal[], Map<string, Proposal[]>>();
export function proposalsFor(incident: Incident, proposals: readonly Proposal[] | null): Proposal[] {
  if (proposals === null) return [];
  let map = byIncident.get(proposals);
  if (!map) {
    map = new Map();
    for (const p of proposals) {
      const id = repairKinds.has(p.kind) ? parseRepairBody(p.body)?.incident : undefined;
      if (!id) continue;
      const list = map.get(id);
      if (list) list.push(p);
      else map.set(id, [p]);
    }
    byIncident.set(proposals, map);
  }
  return map.get(incident.id) ?? [];
}

const withdrawn = (p: Proposal): boolean => (p.decision?.applied as { withdrawn?: unknown } | undefined)?.withdrawn === true;

/** The record as it was when the person asked about it: the contract has no "a task runs" member on it. */
export interface AskMark {
  said: string;
  count: number;
  seq: number;
}
const saidOf = (i: Incident): string => JSON.stringify([i.diagnosis, i.explanation, i.state]);
export const askMark = (i: Incident): AskMark => ({ said: saidOf(i), count: i.count, seq: i.last.seq });

/**
 * The asked task is taken to run while the node counts a model task, the record says what it said, and nothing but a recurrence wrote it
 * since (a write that leaves `count` as it was is the task's own answer, the same as before).
 */
export function stillRunning(mark: AskMark | undefined, i: Incident, tasks: RepairsStatus["model_tasks"]): boolean {
  if (!mark || tasks.running + tasks.waiting === 0) return false;
  return mark.said === saidOf(i) && (mark.seq === i.last.seq || mark.count !== i.count);
}

/** Computed from the store's states, never stored. */
export function phaseOf(incident: Incident, ctx: PhaseContext): Phase {
  if (incident.state === "closed") return incident.outcome === "dismissed" ? "dismissed" : "resolved";
  const attempt: Attempt | undefined = incident.attempts[incident.attempts.length - 1];
  if (attempt?.state === "armed") return "applying";
  if (attempt?.state === "awaiting_confirm" || attempt?.state === "revert_failed" || attempt?.state === "revert_blocked") return attempt.state;
  if (ctx.needs.some((n) => n.kind === "refused" && n.incident_id === incident.id)) return "refused";
  const mine = proposalsFor(incident, ctx.proposals);
  if (mine.some((p) => p.decision === null)) return "proposed";
  if (ctx.running) return "diagnosing";
  if (attempt?.state === "kept" || attempt?.state === "reverted") return attempt.state;
  // The store lists the newest proposal first.
  if (mine[0]?.decision?.decision === "dismissed" && !withdrawn(mine[0])) return "dismissed";
  return incident.diagnosis?.cause_id === "unknown" ? "unable_to_diagnose" : "open";
}

/** Who took the last step on this incident, as far as the record says. */
export function actorText(incident: Incident, proposals: readonly Proposal[] | null): string {
  if (incident.outcome === "dismissed") return "you dismissed it";
  if (incident.outcome === "self_recovered") return "nobody: it recovered by itself";
  if (incident.state === "closed") return "the node closed it";
  const attempt = incident.attempts[incident.attempts.length - 1];
  switch (attempt?.state) {
    case "armed":
      return "the node is applying a change";
    case "awaiting_confirm":
      return "the node applied a change and waits for you";
    case "kept":
      return "the node kept the change";
    case "reverted":
      return "the node put the change back";
    case "revert_failed":
    case "revert_blocked":
      return "the node tried to put the change back";
    case "interrupted":
      return "the node was interrupted while applying";
    case "dismissed":
      return "you left the change as it is";
  }
  const last = proposalsFor(incident, proposals)[0];
  if (last) return last.decision === null ? "the node proposed a repair" : withdrawn(last) ? "the node withdrew its proposal" : "you decided its proposal";
  const by = incident.diagnosis?.by;
  if (by) return by === "t0" ? "the node's checks diagnosed it" : by === "t1" ? "the local model diagnosed it" : "your hub diagnosed it";
  return "the node recorded it";
}

/** An open incident with no cause: the tiers found none. */
export const undiagnosed = (i: Incident): boolean => i.state === "open" && (i.diagnosis === null || i.diagnosis.cause_id === "unknown");
/** §5.1 T2: only when the node says `heal.ask_hub` is off; unknown settings claim nothing. */
export const needsHub = (i: Incident, askHub: boolean | undefined): boolean => undiagnosed(i) && askHub === false;
export const ASK_HUB_HREF = "/settings/l9#heal.ask_hub";

/** The node's own clock claim, for display only. */
export function seenText(wall: number | null): string {
  // The contract bounds the claim only from below: a date past what JavaScript holds would throw.
  const d = new Date(wall === null ? Number.NaN : wall * 1000);
  return Number.isNaN(d.getTime()) ? "time not known" : formatWhen(d.toISOString());
}

/** Open first, then closed; newest `seq` first in each. */
export const timelineOrder = (list: readonly Incident[]): Incident[] =>
  [...list].sort((a, b) => Number(a.state === "closed") - Number(b.state === "closed") || b.last.seq - a.last.seq);

/** "Validated" names its probe (§7.8). */
export const probeText = (a: Pick<Attempt, "probe">): string => (a.probe ? `probe ${quoted(a.probe.name, 64)}: ${quoted(a.probe.result, 64)}` : "no probe has run");

// ---------------------------------------------------------------- confirm, changes (§7.6, §7.7)

export const CONFIRM_LABEL = "I looked again, keep it";

export function confirmWords(a: Pick<Attempt, "target" | "confirm_by"> | undefined): string[] {
  const out = ["The change is applied. Keeping it says that you looked again. If nobody confirms in time, the node puts it back."];
  // An attempt the page cannot see may be one of the two, so the sentence stays.
  if (!a || a.target.includes("fabric.listen_lan") || a.target.includes("fabric.hub_role")) out.push("It does not prove that members can still reach this hub.");
  if (a?.confirm_by === "session") out.push("Confirm from the same browser session that accepted it.");
  if (a?.confirm_by === "peer") out.push("Confirm from the same device that accepted it.");
  return out;
}

export function undoReasonText(c: Pick<Change, "undo_reason">): string {
  if (c.undo_reason === "changed_since") return "changed since, cannot undo";
  if (c.undo_reason === "not_kept") return "no longer kept, cannot undo";
  return "A restart cannot be undone";
}

export async function listAllChanges(a: Pick<RepairsAdapter, "changes">): Promise<Change[]> {
  const out: Change[] = [];
  let after: number | undefined;
  for (;;) {
    const r = await a.changes({ ...(after === undefined ? {} : { after_seq: after }), limit: 1000 });
    out.push(...r.changes);
    if (r.next_after_seq === null || (after !== undefined && r.next_after_seq <= after)) return out;
    after = r.next_after_seq;
  }
}

// ---------------------------------------------------------------- the human's acts

export function repairProblem(err: unknown): string {
  if (!isApiError(err)) return "Something went wrong.";
  const detail = err.problem.detail ?? "";
  switch (err.code) {
    case "busy":
      return /^att-[0-9a-f]{12}$/.test(detail) ? `Another change is in progress (${detail}). Try again when it has finished.` : "Busy: something else is running. Try again when it has finished.";
    case "changed_since":
      return "changed since, cannot undo";
    case "nothing_to_undo":
      return "There is nothing to undo.";
    case "confirm_window_closed":
      return "The window has closed: the node puts the change back.";
    case "refused":
      return `The node refused. ${quoted(detail, 200)}`.trim();
    case "needs_hub":
      return "This needs a hub.";
    case "component_unavailable":
      return "No local AI runs on this node.";
    case "heal_full":
      return "The repairs store is full. Make room on the Storage page.";
    case "store_unavailable":
      return "The repairs store is unavailable.";
    case "network":
      return "The node could not be reached. Check the connection and try again.";
    default:
      return quoted(detail || err.problem.title, 200) || "The node refused the request.";
  }
}

export type TaskWords = { ok: boolean; text: string; running: boolean };

/** "Explain" and "Ask again": 202 runs a task, 204 ran the checks without a model. */
export async function askAbout(a: Pick<RepairsAdapter, "incidentTask">, id: string, mode: IncidentTaskMode): Promise<TaskWords> {
  try {
    const task = await a.incidentTask(id, mode);
    return task === null
      ? { ok: true, text: "Checked again without a model.", running: false }
      : { ok: true, text: "Asked. If the node has an answer, it shows here.", running: true };
  } catch (err) {
    // The act's own handler sends the person to sign-in.
    if (isApiError(err) && err.unauthenticated) throw err;
    return { ok: false, text: repairProblem(err), running: isApiError(err) && err.code === "busy" };
  }
}

/** The consent round-trip of the messages views (`runConsent`, through `useConsentFlow().attempt`). */
export type Attempter = <T>(call: (hash?: string, consent?: ConsentRequired) => Promise<T>) => Promise<{ ok: true; value: T } | { ok: false; cancelled: true } | { ok: false; cancelled: false; error: unknown }>;

/** Restore a blocked revert: the node asks for the consent that is not current, its text is shown, the repeat carries its hash. */
export async function restore(attempt: Attempter, a: Pick<RepairsAdapter, "restoreAttempt">, id: string): Promise<"done" | "cancelled"> {
  const out = await attempt((hash) => a.restoreAttempt(id, hash));
  if (out.ok) return "done";
  if (out.cancelled) return "cancelled";
  throw out.error;
}

// ---------------------------------------------------------------- when the page reads (§14.1: event-fed, no timer)

export type RepairsSource = Pick<typeof apiStore, "getState" | "subscribe" | "refreshRepairs" | "refreshIncidents" | "refreshProposals">;

/** One pass at a time; calls during a pass become one trailing pass, so a flapping service costs no overlapping walks. */
export function oneAtATime(pass: () => Promise<void>): () => void {
  let running = false;
  let again = false;
  return () => {
    if (running) {
      again = true;
      return;
    }
    running = true;
    void (async () => {
      do {
        again = false;
        await pass();
      } while (again);
      running = false;
    })();
  };
}

/** What the store does not hold: the kept changes and, when `all` (or not read yet), the settings. */
export function repairsReader(
  load: () => Promise<Pick<RepairsAdapter, "changes" | "settings">>,
  on: { changes: (list: Change[] | null) => void; askHub: (v: boolean) => void },
): (all: boolean) => void {
  let wanted = false;
  let known = false;
  const read = oneAtATime(async () => {
    const all = wanted || !known;
    wanted = false;
    try {
      const r = await load();
      const [list, settings] = await Promise.allSettled([listAllChanges(r), all ? r.settings() : Promise.resolve(null)]);
      on.changes(list.status === "fulfilled" ? list.value : null);
      if (settings.status === "fulfilled" && settings.value) {
        known = true;
        on.askHub(settings.value["heal.ask_hub"]);
      }
    } catch {
      on.changes(null);
    }
  });
  return (all) => {
    wanted ||= all;
    read();
  };
}

/**
 * Read the slices now; a proposal change re-reads the verdict; `reload` (`repairsReader`) reads everything now and after a reload of the
 * store (`reset`), and the changes when the incidents, the verdict or what waits change. Returns the unsubscribe.
 */
export function watchRepairs(store: RepairsSource, reload: (all: boolean) => void): () => void {
  void store.refreshRepairs();
  void store.refreshIncidents();
  void store.refreshProposals();
  reload(true);
  const waits = (s: RepairsStatus | null): string => JSON.stringify(s && [s.verdict, s.needs_you]);
  let { proposals, incidents, meta, repairs } = store.getState();
  return store.subscribe(() => {
    const now = store.getState();
    const moved = now.incidents !== incidents || (now.repairs !== repairs && waits(now.repairs) !== waits(repairs));
    const decided = now.proposals !== proposals;
    const reset = now.meta !== meta;
    ({ proposals, incidents, meta, repairs } = now);
    if (decided) void store.refreshRepairs();
    // A first read that failed leaves an empty slice the store's own reload skips.
    if (reset && now.repairs === null) void store.refreshRepairs();
    if (reset && now.incidents === null) void store.refreshIncidents();
    if (reset || moved) reload(reset);
  });
}
