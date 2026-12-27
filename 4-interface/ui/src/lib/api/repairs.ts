// Layer 9 adapter (os/9-evolution/README.md §18; contract: api/openapi.yaml "Layer 9", parts 1 to 3: the incidents, their task,
// the playbooks, the engine's changes and attempts, part 4 the settings and the fixes, and part 5 the drafts). What the Repairs view
// reads: the verdict and what needs the person (`GET /repairs`), the incidents with their attempts (`GET /repairs/incidents`, `/{id}`),
// the dismissal of one (`POST /repairs/incidents/{id}/dismiss`), the question about one (`POST /repairs/incidents/{id}/task`), the
// playbooks (`GET /repairs/playbooks`), the audit trail (`GET /repairs/audit`), the kept changes and their Undo (`/repairs/changes`) and
// an attempt's confirm, restore and dismissal (`/repairs/attempts/{id}/…`), the settings (`/repairs/settings`) and the fixes
// (`/repairs/fixes`, `/{id}`, `/{id}/send`) and the drafts with their two downloads (`/repairs/drafts`, `/{id}/mbox`, `/{id}/pr`).
//
// A separate module on purpose (the Pi floor, the lazy budget of §14): the Repairs view is lazy, so this adapter is reached only through
// `getRepairs()` in ./index.ts, which imports it dynamically, and the store holds the loader, never the module. Nothing here runs at
// start-up. Every method rejects with ApiError (problem.ts) on problem+json, on transport failure (code "network") and on 401.
//
// Rules the views rely on:
//  - Paging (§18.1): `after_seq` is the last `seq` read, `limit` is at most 1,000 and 1,000 when absent; `next_after_seq` is the last row's
//    `seq`, or null when no row follows (an incident row's `seq` is its `last.seq`). `listAllIncidents` in ./store walks it, so the store
//    does not import this module.
//  - An incident's excerpts, subjects, titles and an explanation are untrusted: text only, preformatted, never Markdown or HTML.
//  - A peer's words in a fix are untrusted text: preformatted, never Markdown; a `their_words` action gets no button.
//  - A draft's title, mbox and `PR.md` are untrusted text: preformatted, never Markdown or HTML; the NodeId is asked for only by the person's tick.
//  - The settings are written on loopback only, and a switch shows the node's answer, never an optimistic one.
//  - The dismissals, the incident task, the Undo, the confirm, the restore, the settings and the send of a fix are a human's (a loopback or paired session); the agent's bearer is refused (401) on every write.
import { ApiError, errorFromResponse, synthProblem } from "./problem";
import type { ChangeList, DraftList, DraftState, Fix, FixList, FixSend, Incident, IncidentList, IncidentState, IncidentTaskAccepted, IncidentTaskMode, PlaybookList, RepairAudit, RepairsSettings, RepairsSettingsPatch, RepairsStatus } from "./types";

export interface PageQuery {
  /** The `seq` of the last row already read. */
  after_seq?: number;
  /** 1..=1,000; absent reads 1,000. */
  limit?: number;
}

export interface IncidentQuery extends PageQuery {
  state?: IncidentState;
}

export interface DraftQuery extends PageQuery {
  state?: DraftState;
}

/** The Layer 9 adapter. The HTTP one is `createHttpRepairs`; the dev mock (mock/repairs.ts) answers the same calls. */
export interface RepairsAdapter {
  readonly kind: "http" | "mock";
  /** `GET /repairs`: the verdict, what needs the person, the counts, the store and the model queue. */
  status(): Promise<RepairsStatus>;
  /** `GET /repairs/incidents`: one page, oldest `seq` first. */
  incidents(query?: IncidentQuery): Promise<IncidentList>;
  /** `GET /repairs/incidents/{id}`; 404 `not_found` for an id the node does not hold. */
  incident(id: string): Promise<Incident>;
  /** `POST /repairs/incidents/{id}/dismiss` (a human): 204; 404 `not_found`. */
  dismissIncident(id: string): Promise<void>;
  /**
   * `POST /repairs/incidents/{id}/task` (a human): 202 with the task's id, or null on 204 (`diagnose` where no agent runs). 409 `busy`,
   * `needs_hub`, `component_unavailable`, `heal_full`; 503 `store_unavailable`; 404 `not_found`.
   */
  incidentTask(id: string, mode: IncidentTaskMode): Promise<IncidentTaskAccepted | null>;
  /** `GET /repairs/playbooks`: every playbook of the release, loaded or refused. No cursor. */
  playbooks(): Promise<PlaybookList>;
  /** `GET /repairs/audit` (a session or loopback): one page, oldest `seq` first. */
  audit(query?: PageQuery): Promise<RepairAudit>;
  /** `GET /repairs/changes`: one page, oldest `kept_seq` first. */
  changes(query?: PageQuery): Promise<ChangeList>;
  /** `POST /repairs/changes/{id}/undo` (a human), `id` the change's `attempt_id`: 202. 409 `busy`, `nothing_to_undo`, `changed_since`. */
  undoChange(id: string): Promise<void>;
  /** `POST /repairs/attempts/{id}/confirm` (the accept's session or peer): 204. 409 `confirm_window_closed`, `refused`. */
  confirmAttempt(id: string): Promise<void>;
  /** `POST /repairs/attempts/{id}/restore` (a human): 202. 409 `consent_required` (repeat with its hash), `busy`. */
  restoreAttempt(id: string, accept_warning?: string): Promise<void>;
  /** `POST /repairs/attempts/{id}/dismiss` (a human), "leave as is": 204. */
  dismissAttempt(id: string): Promise<void>;
  /** `GET /repairs/settings` (a session or loopback). */
  settings(): Promise<RepairsSettings>;
  /** `PATCH /repairs/settings` (loopback): 409 `consent_required` (repeat with `accept_warning`), `needs_hub`, `component_unavailable`; 403 `loopback_only`. */
  patchSettings(patch: RepairsSettingsPatch): Promise<RepairsSettings>;
  /** `GET /repairs/fixes`: one page, oldest `seq` first. */
  fixes(query?: PageQuery): Promise<FixList>;
  /** `GET /repairs/fixes/{id}`, `id` the 64-hex `fix_id`. */
  fix(id: string): Promise<Fix>;
  /** `POST /repairs/fixes/{id}/send` (a human), `id` the kept change's `attempt_id`: 202. 409 `consent_required` (every send asks), `refused`. */
  sendFix(id: string, send: FixSend): Promise<void>;
  /** `GET /repairs/drafts`: one page, oldest `seq` first. */
  drafts(query?: DraftQuery): Promise<DraftList>;
  /** `GET /repairs/drafts/{id}/mbox` (a session only): the file's text. The first call marks the draft `exported`, a preview too: say so before calling, and save the text returned rather than fetching again. */
  draftMbox(id: string, includeNodeId?: boolean): Promise<string>;
  /** `GET /repairs/drafts/{id}/pr` (a session only): the text of `PR.md`. */
  draftPr(id: string, includeNodeId?: boolean): Promise<string>;
}

export interface RepairsDeps {
  fetch?: typeof fetch;
  /** Origin prefix; default "" (same-origin, which is the only production mode). */
  base?: string;
}

function isAbort(e: unknown): boolean {
  return typeof e === "object" && e !== null && (e as { name?: string }).name === "AbortError";
}

/** `?after_seq&limit` (and `state`) as a query string, with no key for an absent value. */
export function pageQuery(q: IncidentQuery | DraftQuery = {}): string {
  const qs = new URLSearchParams();
  if (q.state !== undefined) qs.set("state", q.state);
  if (q.after_seq !== undefined) qs.set("after_seq", String(q.after_seq));
  if (q.limit !== undefined) qs.set("limit", String(q.limit));
  const s = qs.toString();
  return s === "" ? "" : `?${s}`;
}

export function createHttpRepairs(deps: RepairsDeps = {}): RepairsAdapter {
  const api = `${(deps.base ?? "").replace(/\/+$/, "")}/api/v1`;
  const doFetch = (input: string, init: RequestInit): Promise<Response> => (deps.fetch ?? globalThis.fetch)(input, init);

  /** `maybe`: JSON, or null on 204; `text`: a `text/plain` download. */
  async function call<T>(method: string, path: string, as: "json" | "none" | "maybe" | "text" = "json", body?: unknown): Promise<T> {
    const headers: Record<string, string> = { Accept: as === "text" ? "text/plain" : "application/json" };
    // The daemon's CSRF rule: every mutating route requires this header, body or not.
    if (method !== "GET") headers["Content-Type"] = "application/json";
    let res: Response;
    try {
      res = await doFetch(`${api}${path}`, { method, headers, credentials: "same-origin", cache: "no-store", ...(body === undefined ? {} : { body: JSON.stringify(body) }) });
    } catch (e) {
      if (isAbort(e)) throw e;
      throw ApiError.network(e);
    }
    if (!res.ok) throw await errorFromResponse(res);
    if (as === "none") return undefined as T;
    if (as === "maybe" && res.status === 204) return null as T;
    try {
      return (await (as === "text" ? res.text() : res.json())) as T;
    } catch (e) {
      throw new ApiError(synthProblem(res.status, "Bad response", as === "text" ? "The node's answer could not be read." : "The node answered with something that is not JSON."), { cause: e, code: "upstream_error" });
    }
  }

  const attempt = (id: string, verb: "confirm" | "restore" | "dismiss", body?: unknown): Promise<void> =>
    call<void>("POST", `/repairs/attempts/${encodeURIComponent(id)}/${verb}`, "none", body);

  const download = (id: string, file: "mbox" | "pr", includeNodeId: boolean): Promise<string> =>
    call<string>("GET", `/repairs/drafts/${encodeURIComponent(id)}/${file}${includeNodeId ? "?include_node_id=true" : ""}`, "text");

  return {
    kind: "http",
    status: () => call<RepairsStatus>("GET", "/repairs"),
    incidents: (q) => call<IncidentList>("GET", `/repairs/incidents${pageQuery(q)}`),
    incident: (id) => call<Incident>("GET", `/repairs/incidents/${encodeURIComponent(id)}`),
    dismissIncident: (id) => call<void>("POST", `/repairs/incidents/${encodeURIComponent(id)}/dismiss`, "none"),
    incidentTask: (id, mode) => call<IncidentTaskAccepted | null>("POST", `/repairs/incidents/${encodeURIComponent(id)}/task`, "maybe", { mode }),
    playbooks: () => call<PlaybookList>("GET", "/repairs/playbooks"),
    audit: (q) => call<RepairAudit>("GET", `/repairs/audit${pageQuery(q)}`),
    changes: (q) => call<ChangeList>("GET", `/repairs/changes${pageQuery(q)}`),
    undoChange: (id) => call<void>("POST", `/repairs/changes/${encodeURIComponent(id)}/undo`, "none"),
    confirmAttempt: (id) => attempt(id, "confirm"),
    restoreAttempt: (id, accept_warning) => attempt(id, "restore", { accept_warning }),
    dismissAttempt: (id) => attempt(id, "dismiss"),
    settings: () => call<RepairsSettings>("GET", "/repairs/settings"),
    patchSettings: (patch) => call<RepairsSettings>("PATCH", "/repairs/settings", "json", patch),
    fixes: (q) => call<FixList>("GET", `/repairs/fixes${pageQuery(q)}`),
    fix: (id) => call<Fix>("GET", `/repairs/fixes/${encodeURIComponent(id)}`),
    sendFix: (id, send) => call<void>("POST", `/repairs/fixes/${encodeURIComponent(id)}/send`, "none", send),
    drafts: (q) => call<DraftList>("GET", `/repairs/drafts${pageQuery(q)}`),
    draftMbox: (id, includeNodeId = false) => download(id, "mbox", includeNodeId),
    draftPr: (id, includeNodeId = false) => download(id, "pr", includeNodeId),
  };
}
