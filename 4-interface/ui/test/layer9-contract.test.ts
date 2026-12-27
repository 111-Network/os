// Layer 9 contract pins, part 1 (9-evolution/README.md §3.4, §3.5, §4, §18.1, §18.2, §18.4, task C1): the closed enums, the id families, the
// SSE map's `incident`, the operations, fixtures for `RepairsStatus`, `Incident`, `Attempt`, the lists and the audit entry validated against
// api/openapi.yaml, the repairs adapter's calls and the paging rule, its mock, the store's handling of the `incident` event and the lazy
// `getRepairs()` seam. Part 2 (§5, §6.3, task C2) is in the last block: the incident task, the playbooks, the task request's four members held
// to what `111-agent` parses, and `heal_full`. Part 3 (§7, task C3): the changes and attempts, their codes, `applied`'s
// shapes and the four proposal cards. Part 4 (§11, §17, task C4): the settings, the fixes and the send. Part 5 (§9, task C5) is the last block: the drafts and their two downloads. Fixtures are hand-written here, not daemon output. The Layer 8 precedent is test/layer8-contract.test.ts.
import { readFileSync } from "node:fs";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Adapter, EventsFrameWithId } from "../src/lib/api/adapter";
import { getRepairs, resetAdapterForTests } from "../src/lib/api/index";
import { createMockAdapter, type MockAdapter } from "../src/lib/api/mock";
import { buildChange, buildFix, buildFixtures, buildIncident, buildRepairsSettings, buildRepairsStatus } from "../src/lib/api/mock/fixtures";
import { CONSENT_HASHES, createRepairsMock, HUB_ID, RESTORE_HASH } from "../src/lib/api/mock/repairs";
import { ApiError } from "../src/lib/api/problem";
import { createHttpRepairs, pageQuery, type RepairsAdapter } from "../src/lib/api/repairs";
import { ApiStore, listAllIncidents, mergeIncidentFrame } from "../src/lib/api/store";
import {
  ATTEMPT_CONFIRM_BY,
  CONSENT_ACTIONS,
  DRAFT_CLASSES,
  DRAFT_STATES,
  INCIDENT_TASK_MODES,
  PLAYBOOK_STATES,
  PROBLEM_CODES,
  PROPOSAL_KINDS,
  ATTEMPT_STATES,
  AUDIT_KINDS,
  EVENTS_EVENT_NAMES,
  INCIDENT_AGREEMENTS,
  INCIDENT_EVIDENCE_KINDS,
  INCIDENT_OUTCOMES,
  INCIDENT_SEVERITIES,
  INCIDENT_STATES,
  NEEDS_YOU_KINDS,
  REPAIRS_STORE_STATES,
  REPAIRS_VERDICTS,
  type Attempt,
  type EventsFrame,
  type Incident,
  type TaskIncident,
  type TaskRequest,
} from "../src/lib/api/types";
import { ProposalBody } from "../src/views/agent/proposal-body";
import { acceptRunsConsent, ProposalCards } from "../src/views/agent/proposals";
import { actionWord } from "../src/views/messages/net/consent";
import { operations, schemas, sse } from "./contract.gen";
import { FakeClock, flush, jsonResponse, problemResponse } from "./helpers/fakes";
import { validate, validateAgainst } from "./helpers/validate";

const T0 = Date.parse("2026-11-16T09:00:00Z");
const made: MockAdapter[] = [];
afterEach(() => {
  for (const a of made.splice(0)) a.mock.dispose();
  vi.unstubAllGlobals();
  resetAdapterForTests();
});

/** A diagnosed incident with one attempt waiting for the person's confirm (§4.2, §7.6), every optional member filled. */
const FULL: Incident = (() => {
  const i = buildIncident(7);
  const attempt: Attempt = {
    id: "att-0123456789ab",
    proposal_id: "prop-1",
    incident_id: i.id,
    action: "service.restart",
    target: "agent",
    state: "awaiting_confirm",
    probe: { name: "service_running", result: "ok" },
    confirm_by: "session",
  };
  i.count = 3;
  i.severity = "critical";
  i.closed = { ...i.last, seq: 9, wall_claim: 1_790_000_000 };
  i.ruled_out = ["model_missing"];
  i.diagnosis = { cause_id: "oom", by: "t1", confidence: { checks_satisfied: 750, agreement: "agree" } };
  i.explanation = { task_id: "task-9", text: "The agent was killed for memory.\nIt restarts clean." };
  i.attempts = [attempt];
  i.dismissed = { cause_id: "oom" };
  return i;
})();

describe("Layer 9 enums (part 1: the tuples gen-sse.mjs lists in ENUMS)", () => {
  it("the verdict, the needs-you kinds, the store states", () => {
    expect([...REPAIRS_VERDICTS]).toEqual(["clear", "waiting", "confirm"]);
    expect([...NEEDS_YOU_KINDS]).toEqual(["proposal", "confirm", "revert_failed", "revert_blocked", "refused"]);
    expect([...REPAIRS_STORE_STATES]).toEqual(["open", "full", "unavailable", "journal"]);
  });
  it("the incident's state, outcome, severity, evidence kinds and agreement", () => {
    expect([...INCIDENT_STATES]).toEqual(["open", "closed"]);
    expect([...INCIDENT_OUTCOMES]).toEqual(["open", "self_recovered", "fixed", "unresolved", "dismissed"]);
    expect([...INCIDENT_SEVERITIES]).toEqual(["warning", "error", "critical"]);
    expect([...INCIDENT_EVIDENCE_KINDS]).toEqual(["service_record", "health", "counters", "exit", "witness", "update_tombstone", "child_log_tail", "storage"]);
    expect([...INCIDENT_AGREEMENTS]).toEqual(["rule_only", "model_only", "agree", "disagree"]);
  });
  it("the attempt's states are §4.2's eight and `confirm_by` is session or peer", () => {
    expect([...ATTEMPT_STATES]).toEqual(["armed", "awaiting_confirm", "kept", "reverted", "revert_failed", "revert_blocked", "interrupted", "dismissed"]);
    expect([...ATTEMPT_CONFIRM_BY]).toEqual(["session", "peer"]);
  });
  it("the audit kinds are §4's fourteen", () => {
    expect([...AUDIT_KINDS]).toEqual(["proposed", "accepted", "applied", "kept", "reverted", "revert_failed", "dismissed", "undo", "fix_sent", "fix_received", "delegated", "refused", "revert_blocked", "vouch_sent"]);
  });
  it("the SSE map appends `incident` after Layer 8's `dataset`; the earlier seventeen are untouched", () => {
    expect(sse.events.incident).toBe("SseIncident");
    expect([...EVENTS_EVENT_NAMES].slice(15)).toEqual(["storage", "dataset", "incident"]);
    expect([...EVENTS_EVENT_NAMES]).toHaveLength(18);
  });
  it("part 1 appends no Problem code, no consent action and no Proposal kind: those belong to the contract's later parts", () => {
    expect(operations.dismissRepairIncident!.errors).toEqual([404]);
    // Layer 8's closed lists as they stand: part 1 appends nothing to them (a later part appends after these).
    expect([...PROBLEM_CODES].slice(28, 32)).toEqual(["untrusted_publisher", "job_running", "store_unavailable", "range_not_satisfiable"]);
    expect(PROBLEM_CODES[31]).toBe("range_not_satisfiable");
    expect([...PROPOSAL_KINDS].slice(8, 10)).toEqual(["relay", "storage"]);
    expect([...CONSENT_ACTIONS].slice(9, 15)).toEqual(["dataset_fetch", "dataset_override", "datasets_serve", "components_serve", "update_without_copy", "store_start_empty"]);
  });
});

describe("every confirmation names what it does", () => {
  it("no consent action of the contract falls back to a bare Confirm", () => {
    expect([...CONSENT_ACTIONS].filter((a) => actionWord(a) === "Confirm")).toEqual([]);
  });
});

describe("Layer 9 fixtures validate against the contract", () => {
  it("the quiet status and the open incident of the fixtures", () => {
    expect(validateAgainst("RepairsStatus", buildRepairsStatus())).toEqual([]);
    expect(validateAgainst("Incident", buildIncident())).toEqual([]);
    expect(validateAgainst("SseIncident", buildIncident(2))).toEqual([]);
  });
  it("a status that needs the person, with the store full", () => {
    const s = {
      ...buildRepairsStatus(),
      verdict: "confirm",
      open: 2,
      overflow: 1,
      store: { state: "full", reason: "heal class full" },
      model_tasks: { running: 1, waiting: 3 },
      needs_you: NEEDS_YOU_KINDS.map((kind) => ({ kind, id: "x-1", incident_id: kind === "proposal" ? null : "inc-0123456789ab", title: "Restart the agent" })),
    };
    expect(validateAgainst("RepairsStatus", s)).toEqual([]);
    expect(validateAgainst("RepairsStatus", { ...s, verdict: "ok" })).not.toEqual([]);
    expect(validateAgainst("RepairsStatus", { ...s, store: { state: "gone", reason: null } })).not.toEqual([]);
    expect(validateAgainst("RepairsStatus", { ...s, needs_you: [{ kind: "later", id: "x", incident_id: null, title: "t" }] })).not.toEqual([]);
    for (const k of ["verdict", "needs_you", "open", "overflow", "store", "model_tasks"]) {
      const { [k]: _gone, ...rest } = s as Record<string, unknown>;
      expect(validateAgainst("RepairsStatus", rest), k).not.toEqual([]);
    }
  });
  it("a closed, diagnosed incident with an attempt in every state", () => {
    expect(validateAgainst("Incident", FULL)).toEqual([]);
    for (const state of ATTEMPT_STATES) expect(validateAgainst("Attempt", { ...FULL.attempts[0]!, state }), state).toEqual([]);
    for (const by of ["t0", "t1", "hub"]) expect(validateAgainst("Incident", { ...FULL, diagnosis: { ...FULL.diagnosis, by } }), by).toEqual([]);
  });
  it("the ids are `inc-` and `att-` plus 12 hex, never anything else", () => {
    for (const bad of ["inc-0123456789a", "inc-0123456789abc", "INC-0123456789ab", "inc-0123456789ag", "att-0123456789ab"])
      expect(validateAgainst("Incident", { ...FULL, id: bad }), bad).not.toEqual([]);
    expect(validateAgainst("Attempt", { ...FULL.attempts[0]!, id: "inc-0123456789ab" })).not.toEqual([]);
    expect(validate("del-0123456789ab", schemas.DelegationId!)).toEqual([]);
    expect(validate("dft-0123456789ab", schemas.DraftId!)).toEqual([]);
    expect(validate("a".repeat(64), schemas.FixId!)).toEqual([]);
    expect(validate("a".repeat(63), schemas.FixId!)).not.toEqual([]);
  });
  it("the record's closed members refuse a value they do not list", () => {
    for (const patch of [{ state: "paused" }, { outcome: "ok" }, { severity: "fatal" }, { count: 0 }, { schema: 2 }])
      expect(validateAgainst("Incident", { ...FULL, ...patch }), JSON.stringify(patch)).not.toEqual([]);
    expect(validateAgainst("Incident", { ...FULL, evidence: [{ id: "e", kind: "message_body", ref: "r", excerpt: "x" }] })).not.toEqual([]);
    expect(validateAgainst("Incident", { ...FULL, evidence: [{ id: "e", kind: "exit", ref: "r", excerpt: "x".repeat(513) }] })).not.toEqual([]);
    expect(validateAgainst("Incident", { ...FULL, diagnosis: { cause_id: "oom", by: "t3", confidence: { checks_satisfied: 1, agreement: "agree" } } })).not.toEqual([]);
    expect(validateAgainst("Incident", { ...FULL, diagnosis: { cause_id: "oom", by: "t0", confidence: { checks_satisfied: 1001, agreement: "agree" } } })).not.toEqual([]);
    expect(validateAgainst("Incident", { ...FULL, diagnosis: { cause_id: "oom", by: "t0", confidence: { checks_satisfied: 5, agreement: "unsure" } } })).not.toEqual([]);
    expect(validateAgainst("Incident", { ...FULL, opened: { ...FULL.opened, epoch: 3 } })).not.toEqual([]); // `epoch` stays null (§3.5)
    for (const k of Object.keys(FULL)) {
      const { [k]: _gone, ...rest } = FULL as unknown as Record<string, unknown>;
      expect(validateAgainst("Incident", rest), k).not.toEqual([]);
    }
  });
  it("an attempt's `confirm_by` and `probe` are optional-null, never absent, and `confirm_by` is session or peer", () => {
    const a = FULL.attempts[0]!;
    expect(validateAgainst("Attempt", { ...a, probe: null, confirm_by: null, proposal_id: null, incident_id: null })).toEqual([]);
    expect(validateAgainst("Attempt", { ...a, confirm_by: "email" })).not.toEqual([]);
    expect(validateAgainst("Attempt", { ...a, state: "running" })).not.toEqual([]);
    const { confirm_by: _c, ...rest } = a;
    expect(validateAgainst("Attempt", rest)).not.toEqual([]);
  });
  it("the incident list and the audit list carry the paging cursor, `null` when no row follows", () => {
    expect(validateAgainst("IncidentList", { schema: 1, incidents: [FULL], next_after_seq: 9 })).toEqual([]);
    expect(validateAgainst("IncidentList", { schema: 1, incidents: [], next_after_seq: null })).toEqual([]);
    expect(validateAgainst("IncidentList", { schema: 1, incidents: [] })).not.toEqual([]);
    const entry = { seq: 4, boot_id: "b", mono_ms: 1, kind: "kept", proposal_id: "prop-1", action_hash: "a".repeat(64), probe_result: "ok", revert_result: null, confirmer: "human", by: "human" };
    expect(validateAgainst("RepairAudit", { schema: 1, entries: [entry], next_after_seq: 4 })).toEqual([]);
    expect(validateAgainst("RepairAudit", { schema: 1, entries: [{ ...entry, kind: "deleted" }], next_after_seq: 4 })).not.toEqual([]);
    expect(validateAgainst("RepairAudit", { schema: 1, entries: [{ ...entry, by: "model" }], next_after_seq: 4 })).not.toEqual([]);
    expect(validateAgainst("RepairAudit", { schema: 1, entries: [{ ...entry, confirmer: null, action_hash: null, proposal_id: null, probe_result: null }], next_after_seq: null })).toEqual([]);
  });
  it("no Layer 9 part-1 schema carries a secret, a token or a message body", () => {
    const names = Object.keys(schemas).filter((n) => /^(Repairs|Incident|Attempt|NeedsYou|Audit|RepairAudit|SseIncident)/.test(n) && n !== "RepairsSettingsPatch"); // a patch carries `accept_warning` (part 4)
    expect(names.length).toBeGreaterThan(20);
    for (const n of names) expect(JSON.stringify(schemas[n]), n).not.toMatch(/accept_warning|"hash"|token|secret|password|"body"/i);
  });
});

describe("Layer 9 operations (part 1)", () => {
  const want: Record<string, [string, string, number]> = {
    getRepairs: ["GET", "/api/v1/repairs", 200],
    listRepairIncidents: ["GET", "/api/v1/repairs/incidents", 200],
    getRepairIncident: ["GET", "/api/v1/repairs/incidents/{id}", 200],
    dismissRepairIncident: ["POST", "/api/v1/repairs/incidents/{id}/dismiss", 204],
    listRepairAudit: ["GET", "/api/v1/repairs/audit", 200],
  };
  it("are all in the contract with the expected verbs, paths and success codes", () => {
    for (const [id, [method, path, success]] of Object.entries(want)) expect([operations[id]?.method, operations[id]?.path, operations[id]?.success], id).toEqual([method, path, success]);
  });
  it("only the dismissal is a write: the global gate refuses the agent's bearer on it, and it has no request body", () => {
    for (const id of Object.keys(want)) expect(operations[id]!.method === "GET", id).toBe(id !== "dismissRepairIncident");
    expect(operations.dismissRepairIncident!.requestSchema ?? null).toBeNull();
  });
  it("the two lists take `after_seq` and `limit` (at most 1,000); the incident list also `state`", () => {
    expect(operations.listRepairIncidents!.errors).toContain(400);
    expect(operations.listRepairAudit!.errors).toContain(400);
    expect(operations.listRepairIncidents!.query.map((q) => q.name).sort()).toEqual(["after_seq", "limit", "state"]);
    expect(operations.listRepairAudit!.query.map((q) => q.name).sort()).toEqual(["after_seq", "limit"]);
    const yaml = readFileSync(new URL("../../api/openapi.yaml", import.meta.url), "utf8");
    expect(yaml).toMatch(/pageLimit:.*minimum: 1, maximum: 1000, default: 1000/);
    expect(yaml).toMatch(/afterSeq:.*minimum: 0/);
  });
  it("a missing incident is 404 on the read and on the dismissal", () => {
    expect(operations.getRepairIncident!.errors).toContain(404);
    expect(operations.dismissRepairIncident!.errors).toContain(404);
  });
});

/** A fetch recorder for the HTTP adapter. */
function recorder(respond: (c: { method: string; path: string; query: URLSearchParams; headers: Record<string, string> }) => Response | Promise<Response>) {
  const calls: { method: string; path: string; query: URLSearchParams; headers: Record<string, string>; init: RequestInit }[] = [];
  const fetchFn = (async (input: RequestInfo | URL, init: RequestInit = {}) => {
    const url = new URL(String(input), "http://node.test");
    const c = { method: init.method ?? "GET", path: url.pathname, query: url.searchParams, headers: (init.headers ?? {}) as Record<string, string>, init };
    calls.push(c);
    return respond(c);
  }) as typeof fetch;
  return { calls, fetch: fetchFn };
}

describe("the Layer 9 repairs adapter (src/lib/api/repairs.ts)", () => {
  it("each method makes the one call its operation names, same-origin and uncached, with the CSRF header only on the write", async () => {
    const r = recorder((c) => (c.method === "POST" ? new Response(null, { status: 204 }) : jsonResponse(c.path.endsWith("/audit") ? { schema: 1, entries: [], next_after_seq: null } : { schema: 1 })));
    const a = createHttpRepairs({ fetch: r.fetch });
    await a.status();
    await a.incidents({ state: "open", after_seq: 12, limit: 50 });
    await a.incident("inc-0123456789ab");
    await expect(a.dismissIncident("inc-0123456789ab")).resolves.toBeUndefined();
    await a.audit({ limit: 5 });
    expect(r.calls.map((c) => [c.method, c.path])).toEqual([
      ["GET", "/api/v1/repairs"],
      ["GET", "/api/v1/repairs/incidents"],
      ["GET", "/api/v1/repairs/incidents/inc-0123456789ab"],
      ["POST", "/api/v1/repairs/incidents/inc-0123456789ab/dismiss"],
      ["GET", "/api/v1/repairs/audit"],
    ]);
    expect(Object.fromEntries(r.calls[1]!.query)).toEqual({ state: "open", after_seq: "12", limit: "50" });
    expect(Object.fromEntries(r.calls[4]!.query)).toEqual({ limit: "5" });
    for (const c of r.calls) expect(c.init).toMatchObject({ credentials: "same-origin", cache: "no-store" });
    expect(r.calls.map((c) => c.headers["Content-Type"])).toEqual([undefined, undefined, undefined, "application/json", undefined]);
  });
  it("an id is one path segment: a hostile one is percent-encoded, never a path", async () => {
    const r = recorder(() => new Response(null, { status: 204 }));
    await createHttpRepairs({ fetch: r.fetch }).dismissIncident("../x/y?z");
    expect(r.calls[0]!.path).toBe("/api/v1/repairs/incidents/..%2Fx%2Fy%3Fz/dismiss");
  });
  it("pageQuery adds no key for an absent value", () => {
    expect(pageQuery()).toBe("");
    expect(pageQuery({ after_seq: 0 })).toBe("?after_seq=0");
    expect(pageQuery({ state: "closed", limit: 1000 })).toBe("?state=closed&limit=1000");
  });
  it("404, 401 and 400 arrive as the problem's own code; a reply that is not JSON is a bad response; a failed fetch is a network error", async () => {
    for (const [status, code] of [[404, "not_found"], [401, "unauthenticated"], [400, "bad_request"]] as const) {
      const err = await createHttpRepairs({ fetch: recorder(() => problemResponse(status, code)).fetch }).incident("inc-0123456789ab").catch((e: unknown) => e);
      expect((err as ApiError).code).toBe(code);
    }
    const bad = await createHttpRepairs({ fetch: recorder(() => new Response("<html>", { status: 200 })).fetch }).status().catch((e: unknown) => e);
    expect((bad as ApiError).code).toBe("upstream_error");
    const down = createHttpRepairs({ fetch: (() => Promise.reject(new TypeError("Failed to fetch"))) as typeof fetch });
    expect(((await down.status().catch((e: unknown) => e)) as ApiError).code).toBe("network");
  });
  it("listAllIncidents walks `next_after_seq` until null, 1,000 a page, and stops on a cursor that does not advance", async () => {
    const seen: (number | undefined)[] = [];
    const rows = [buildIncident(1), buildIncident(2), buildIncident(3)];
    const pages: Record<string, number | null> = { "-": 2, "2": 3, "3": null };
    const a = {
      incidents: async (q?: { after_seq?: number; limit?: number; state?: string }) => {
        seen.push(q?.after_seq);
        expect(q?.limit).toBe(1000);
        const next = pages[String(q?.after_seq ?? "-")] ?? null;
        return { schema: 1 as const, incidents: rows.filter((r) => r.last.seq > (q?.after_seq ?? 0) && (next === null || r.last.seq <= next)), next_after_seq: next };
      },
    };
    expect((await listAllIncidents(a)).map((i) => i.last.seq)).toEqual([1, 2, 3]);
    expect(seen).toEqual([undefined, 2, 3]);
    // a recurrence between two pages moves `last.seq`: the row comes again and the newest copy wins, once
    const a1 = buildIncident(1);
    const moved: Incident = { ...a1, count: 2, last: { ...a1.last, seq: 10 } };
    const replies = [
      { schema: 1 as const, incidents: [a1, buildIncident(2)], next_after_seq: 2 },
      { schema: 1 as const, incidents: [moved], next_after_seq: null },
    ];
    const twice = { incidents: async () => replies.shift()! };
    const got = await listAllIncidents(twice);
    expect(got.map((i) => [i.id, i.last.seq])).toEqual([[buildIncident(2).id, 2], [a1.id, 10]]);
    let n = 0;
    const stuck = { incidents: async () => ({ schema: 1 as const, incidents: [rows[n++]!], next_after_seq: 5 }) };
    expect(await listAllIncidents(stuck)).toHaveLength(2); // the first page, then one more that does not advance, then it stops
  });
});

describe("the Layer 9 mock answers the contract", () => {
  const direct = () => {
    const frames: EventsFrame[] = [];
    const m = createRepairsMock({ publish: (f) => (frames.push(f), frames.length) });
    return { m, frames };
  };
  it("a quiet node: the status validates and is clear", () => {
    const { m } = direct();
    expect(m.status()).toEqual(buildRepairsStatus());
    expect(m.incidents()).toEqual({ schema: 1, incidents: [], next_after_seq: null });
    expect(validateAgainst("RepairAudit", m.audit())).toEqual([]);
  });
  it("an incident opens with one `incident` frame, is listed, filtered by state and read by id", () => {
    const { m, frames } = direct();
    const a = m.control.open()!;
    const b = m.control.open({ fingerprint: { layer: 6, subject: "transport", reason_code: "stack_down" } })!;
    expect(frames.map((f) => f.event)).toEqual(["incident", "incident"]);
    expect(m.status().open).toBe(2);
    expect(m.incidents({ state: "open" }).incidents.map((i) => i.id)).toEqual([a.id, b.id]);
    expect(m.incidents({ state: "closed" }).incidents).toEqual([]);
    expect(m.incident(b.id).fingerprint.subject).toBe("transport");
    for (const f of frames) expect(validateAgainst(sse.events[f.event]!, f.data), f.event).toEqual([]);
    for (const i of m.incidents().incidents) expect(validateAgainst("Incident", i)).toEqual([]);
  });
  it("a store-closed node's rows (seq 0) list in one page only when `after_seq` is absent; `after_seq=0` lists none", () => {
    const { m } = direct();
    m.control.open({ last: { ...buildIncident(1).last, seq: 0 } });
    m.control.open({ last: { ...buildIncident(2).last, seq: 0 } });
    const all = m.incidents();
    expect(all.incidents).toHaveLength(2);
    expect(all.next_after_seq).toBeNull();
    expect(m.incidents({ after_seq: 0 }).incidents).toHaveLength(0);
  });
  it("paging: `limit` 1..1000, `after_seq` resumes, the last page's cursor is null; a bad number is 400", () => {
    const { m } = direct();
    for (let n = 0; n < 5; n++) m.control.open();
    const p1 = m.incidents({ limit: 2 });
    expect(p1.incidents).toHaveLength(2);
    expect(p1.next_after_seq).toBe(p1.incidents[1]!.last.seq);
    const p2 = m.incidents({ limit: 2, after_seq: p1.next_after_seq! });
    expect(p2.incidents[0]!.last.seq).toBeGreaterThan(p1.next_after_seq!);
    const p3 = m.incidents({ after_seq: p2.next_after_seq! });
    expect(p3.incidents).toHaveLength(1);
    expect(p3.next_after_seq).toBeNull(); // the last page, not only an empty one
    expect(m.incidents({ limit: 5 }).next_after_seq).toBeNull();
    expect(m.incidents({ after_seq: 99 })).toEqual({ schema: 1, incidents: [], next_after_seq: null });
    for (const bad of [{ limit: 0 }, { limit: 1001 }, { limit: 1.5 }, { after_seq: -1 }, { state: "all" as never }])
      expect(() => m.incidents(bad), JSON.stringify(bad)).toThrow(ApiError);
    try {
      m.incidents({ limit: 0 });
    } catch (e) {
      expect((e as ApiError).code).toBe("bad_request");
    }
  });
  it("a 65th open fingerprint opens nothing and counts `overflow` (§3.4)", () => {
    const { m, frames } = direct();
    for (let n = 0; n < 64; n++) expect(m.control.open()).not.toBeNull();
    expect(m.control.open()).toBeNull();
    expect(frames).toHaveLength(64);
    expect(m.status()).toMatchObject({ open: 64, overflow: 1 });
    expect(validateAgainst("RepairsStatus", m.status())).toEqual([]);
  });
  it("a dismissal closes with outcome `dismissed`, records the cause, audits, sends a frame; a missing id is 404; closing twice changes nothing", () => {
    const { m, frames } = direct();
    const i = m.control.open({ diagnosis: FULL.diagnosis })!;
    m.dismissIncident(i.id);
    const after = m.incident(i.id);
    expect(after).toMatchObject({ state: "closed", outcome: "dismissed", dismissed: { cause_id: "oom" } });
    expect(after.closed).not.toBeNull();
    expect(validateAgainst("Incident", after)).toEqual([]);
    expect(frames[frames.length - 1]!.event).toBe("incident");
    expect(m.status().open).toBe(0);
    const audit = m.audit();
    expect(audit.entries.map((e) => [e.kind, e.by])).toEqual([["dismissed", "human"]]);
    expect(validateAgainst("RepairAudit", audit)).toEqual([]);
    const n = frames.length;
    m.dismissIncident(i.id);
    expect(frames).toHaveLength(n);
    expect(() => m.dismissIncident("inc-ffffffffffff")).toThrow(/No such incident/);
    try {
      m.incident("inc-ffffffffffff");
    } catch (e) {
      expect([(e as ApiError).status, (e as ApiError).code]).toEqual([404, "not_found"]);
    }
  });
  it("the store state is reported and a reason only with a state that is not `open`", () => {
    const { m } = direct();
    m.control.setStore("unavailable", "no key");
    expect(m.status().store).toEqual({ state: "unavailable", reason: "no key" });
    m.control.setStore("open", "ignored");
    expect(m.status().store).toEqual({ state: "open", reason: null });
    expect(validateAgainst("RepairsStatus", m.status())).toEqual([]);
  });
  it("through the mock adapter: the same answers from the same bus, and `incident` frames reach a subscriber", async () => {
    const clock = new FakeClock(T0);
    const a = createMockAdapter({ scenario: "healthy", clock, tokenDelayMs: 0 });
    made.push(a);
    const frames: EventsFrameWithId[] = [];
    a.events({ onFrame: (f) => frames.push(f), onState: () => undefined });
    const rp: RepairsAdapter = a.mock.repairs;
    expect(rp.kind).toBe("mock");
    expect(validateAgainst("RepairsStatus", await rp.status())).toEqual([]);
    const opened = a.mock.repairsControl.open()!;
    await clock.advanceAsync(200, 100);
    expect(frames.some((f) => f.event === "incident")).toBe(true);
    expect((await rp.incident(opened.id)).id).toBe(opened.id);
    await expect(rp.dismissIncident(opened.id)).resolves.toBeUndefined();
    expect((await rp.audit()).entries).toHaveLength(1);
  });
  it("getRepairs() hands a mock page the mock's repairs and a real page the HTTP adapter, importing ./repairs lazily", async () => {
    resetAdapterForTests();
    const fetchFn = vi.fn(async () => jsonResponse(buildRepairsStatus()));
    vi.stubGlobal("fetch", fetchFn);
    vi.stubGlobal("location", { search: "" });
    const rp = await getRepairs();
    expect(rp.kind).toBe("http");
    expect((await rp.status()).verdict).toBe("clear");
    expect(fetchFn).toHaveBeenCalledTimes(1);
    const first = getRepairs();
    expect(getRepairs()).toBe(first);
    resetAdapterForTests();
    expect(getRepairs()).not.toBe(first);
  });
});

describe("the store handles `incident`", () => {
  function storeWith(rows: () => Incident[] = () => [buildIncident(1)]) {
    const fx = buildFixtures(T0);
    const adapter = {
      kind: "http",
      status: async () => structuredClone(fx.status),
      services: async () => structuredClone(fx.services),
      devices: async () => structuredClone(fx.devices),
      proposals: async () => [],
      events: () => () => undefined,
    } as unknown as Adapter;
    const calls = { status: 0, incidents: 0 };
    const repairs = {
      kind: "http",
      status: vi.fn(async () => (calls.status++, { ...buildRepairsStatus(), open: rows().length })),
      incidents: vi.fn(async () => (calls.incidents++, { schema: 1 as const, incidents: structuredClone(rows()), next_after_seq: null })),
    } as unknown as RepairsAdapter;
    const load = vi.fn(async () => repairs);
    const store = new ApiStore({ now: () => T0, storage: null });
    return { store, adapter, calls, load };
  }
  const frame = (event: string, data: unknown) => ({ event, data, id: "1" }) as unknown as EventsFrameWithId;

  it("a node that sends no `incident` frame never loads the adapter", async () => {
    const { store, adapter, calls, load } = storeWith();
    await store.attach(adapter);
    store.attachRepairs(load);
    await store.refreshAll();
    await flush();
    expect(load).not.toHaveBeenCalled();
    expect(store.getState().repairs).toBeNull();
    expect(store.getState().incidents).toBeNull();
    expect(calls).toEqual({ status: 0, incidents: 0 });
    store.detach();
  });
  it("a frame with nothing loaded reads the verdict only, never the list; a frame with the list loaded folds in at once and reads the verdict only", async () => {
    const { store, adapter, calls, load } = storeWith();
    await store.attach(adapter);
    store.attachRepairs(load);
    store.applyFrame(frame("incident", buildIncident(1)));
    await flush();
    await flush();
    expect(calls).toEqual({ status: 1, incidents: 0 });
    expect(store.getState().incidents).toBeNull();
    await store.refreshIncidents(); // a Layer 9 view asks for the list
    expect(calls).toEqual({ status: 1, incidents: 1 });
    expect(store.getState().incidents).toHaveLength(1);
    expect(store.getState().repairs!.verdict).toBe("clear");
    const next = { ...buildIncident(2), count: 4 };
    store.applyFrame(frame("incident", next));
    expect(store.getState().incidents!.map((i) => i.id)).toEqual([buildIncident(1).id, next.id]); // before the read comes back
    await flush();
    await flush();
    expect(calls).toEqual({ status: 2, incidents: 1 });
    store.detach();
  });
  it("the newest copy of an id wins and the list stays in `last.seq` order", () => {
    const a = buildIncident(1);
    const b = buildIncident(5);
    const a2: Incident = { ...a, count: 2, last: { ...a.last, seq: 9 } };
    const merged = mergeIncidentFrame([a, b], a2);
    expect(merged.map((i) => [i.id, i.last.seq])).toEqual([[b.id, 5], [a.id, 9]]);
    expect(mergeIncidentFrame([], a)).toEqual([a]);
  });
  it("a malformed frame changes nothing and loads nothing", async () => {
    const { store, adapter, load } = storeWith();
    await store.attach(adapter);
    store.attachRepairs(load);
    for (const bad of [null, {}, { id: 3 }, { id: "inc-0123456789ab", state: "open" }, { ...buildIncident(), attempts: null }, { ...buildIncident(), last: null }])
      store.applyFrame(frame("incident", bad));
    await flush();
    expect(load).not.toHaveBeenCalled();
    expect(store.getState().incidents).toBeNull();
    store.detach();
  });
  it("after `reset` a loaded slice is refetched (the verdict and the list), an unloaded one is not", async () => {
    const quiet = storeWith();
    await quiet.store.attach(quiet.adapter);
    quiet.store.attachRepairs(quiet.load);
    quiet.store.applyFrame(frame("reset", {}));
    await flush();
    await quiet.store.refreshAll();
    await flush();
    expect(quiet.load).not.toHaveBeenCalled();
    quiet.store.detach();

    const { store, adapter, calls, load } = storeWith();
    await store.attach(adapter);
    store.attachRepairs(load);
    store.applyFrame(frame("incident", buildIncident(1)));
    await flush();
    await flush();
    await store.refreshIncidents(); // a Layer 9 view loaded the list
    const before = { ...calls };
    await store.refreshAll();
    await flush();
    await flush();
    expect(calls.status).toBe(before.status + 1);
    expect(calls.incidents).toBe(before.incidents + 1);
    store.detach();
  });
  it("a failing read keeps the previous snapshot (an older node answers 404); reset() clears both slices; detach() forgets the loader", async () => {
    let fail = false;
    const { store, adapter, calls, load } = storeWith(() => {
      if (fail) throw new ApiError({ type: "about:blank", title: "x", status: 404, code: "not_found" });
      return [buildIncident(1)];
    });
    await store.attach(adapter);
    store.attachRepairs(load);
    store.applyFrame(frame("incident", buildIncident(1)));
    await flush();
    await flush();
    await store.refreshIncidents();
    fail = true;
    await store.refreshIncidents();
    expect(store.getState().incidents).toHaveLength(1);
    store.reset();
    expect(store.getState().repairs).toBeNull();
    expect(store.getState().incidents).toBeNull();
    store.detach();
    const n = calls.status;
    await store.refreshRepairs();
    expect(calls.status).toBe(n);
  });
});

describe("Layer 9 part 2: the incident task and the playbooks (task C2)", () => {
  /** §3.5's record without `attempts` and `explanation` (§5.2). */
  const record: TaskIncident = (() => {
    const { attempts: _a, explanation: _e, ...rest } = FULL;
    return rest;
  })();
  const request: TaskRequest = { kind: "diagnose", incident: record, causes: [{ id: "oom", text: "Killed for memory." }], narrative: false };
  const agent = readFileSync(new URL("../../../3-intelligence/crates/agent111/src/tasks.rs", import.meta.url), "utf8");
  type Node = { properties?: Record<string, Node>; items?: Node; maxItems?: number; minLength?: number; maxLength?: number; pattern?: string; enum?: string[]; required?: string[]; oneOf?: Node[] };
  const of = (name: string) => schemas[name] as unknown as Node;

  it("the modes, the playbook states, and `heal_full` after `busy`", () => {
    expect([...INCIDENT_TASK_MODES]).toEqual(["diagnose", "explain", "kb_draft", "patch"]);
    expect([...PLAYBOOK_STATES]).toEqual(["loaded", "refused"]);
    expect([...PROBLEM_CODES].slice(32, 34)).toEqual(["busy", "heal_full"]);
  });
  it("the operations: a human's write answering 202 (or 204) and a read", () => {
    const task = operations.startRepairIncidentTask!;
    expect([task.method, task.path, task.success]).toEqual(["POST", "/api/v1/repairs/incidents/{id}/task", 202]);
    expect([...task.errors].sort()).toEqual([400, 401, 404, 409, 503]);
    expect([operations.listRepairPlaybooks!.method, operations.listRepairPlaybooks!.path, operations.listRepairPlaybooks!.query]).toEqual(["GET", "/api/v1/repairs/playbooks", []]);
    const yaml = readFileSync(new URL("../../api/openapi.yaml", import.meta.url), "utf8");
    expect(yaml).toMatch(/startRepairIncidentTask[\s\S]*?"204": \{ description:/);
    expect(yaml).toMatch(/startRepairIncidentTask[\s\S]*?"409": \{ description: "busy, needs_hub, component_unavailable or heal_full/);
  });
  it("the task's bodies and the playbook list", () => {
    for (const mode of INCIDENT_TASK_MODES) expect(validateAgainst("IncidentTask", { mode }), mode).toEqual([]);
    for (const bad of [{}, { mode: "fix" }]) expect(validateAgainst("IncidentTask", bad), JSON.stringify(bad)).not.toEqual([]);
    expect(validateAgainst("IncidentTaskAccepted", { schema: 1, task_id: "task-1" })).toEqual([]);
    const row = { slug: "repair-model-child-exit", schema: null, state: "refused", reason: "unsupported grammar ?" };
    expect(validateAgainst("PlaybookList", { schema: 1, playbooks: [row, { ...row, schema: 1, state: "loaded", reason: null }] })).toEqual([]);
    for (const bad of [{ ...row, state: "off" }, { slug: "x", state: "loaded", reason: null }, { ...row, slug: "" }])
      expect(validateAgainst("PlaybookList", { schema: 1, playbooks: [bad] }), JSON.stringify(bad)).not.toEqual([]);
  });
  it("a task request carries the record; a request of before Layer 9 stays valid", () => {
    expect(validateAgainst("TaskRequest", request)).toEqual([]);
    expect(validateAgainst("TaskRequest", { kind: "diagnose", refs: [], note: null })).toEqual([]);
    expect(validateAgainst("TaskRequest", { kind: "diagnose", incident: null, causes: null })).toEqual([]);
    expect(validateAgainst("TaskRequest", { kind: "propose", kb_draft: true })).toEqual([]);
    const evidence = { id: "e1", kind: "exit", ref: "r", excerpt: "x" };
    for (const patch of [{ id: "x" }, { severity: "fatal" }, { evidence: [{ ...evidence, id: "a b" }] }, { ruled_out: ["a".repeat(25)] }, { checks: [{ check_id: "c", result: "" }] }, { diagnosis: {} }])
      expect(validateAgainst("TaskRequest", { ...request, incident: { ...record, ...patch } }), JSON.stringify(patch)).not.toEqual([]);
    expect(validateAgainst("TaskRequest", { ...request, causes: [{ id: "oom" }] })).not.toEqual([]);
    // `:` is printable, and outside what the agent takes as an id
    for (const patch of [{ checks: [{ check_id: "a:b", result: "true" }] }, { ruled_out: ["a:b"] }, { diagnosis: { cause_id: "a:b" } }])
      expect(validateAgainst("TaskRequest", { ...request, incident: { ...record, ...patch } }), JSON.stringify(patch)).not.toEqual([]);
    expect(validateAgainst("TaskRequest", { ...request, causes: [{ id: "a:b", text: "t" }] })).not.toEqual([]);
  });
  it("the task record is the narrower of the two, and says so", () => {
    const mock = createRepairsMock({ publish: () => 1 });
    for (const incident of [FULL, buildIncident(1), buildIncident(2), mock.control.open()!]) {
      const { attempts: _a, explanation: _e, ...rest } = incident;
      expect(validateAgainst("TaskIncident", rest), incident.id).toEqual([]);
    }
    const wide: Incident = { ...FULL, checks: [{ check_id: "unit:active", result: "true" }] };
    expect(validateAgainst("Incident", wide)).toEqual([]);
    const { attempts: _a, explanation: _e, ...narrow } = wide;
    expect(validateAgainst("TaskIncident", narrow)).not.toEqual([]);
    for (const file of ["openapi.yaml", "README.md"]) {
      const text = readFileSync(new URL(`../../api/${file}`, import.meta.url), "utf8");
      expect(text, file).toMatch(/narrower than `Incident`.*`111d` must submit nothing outside/);
    }
  });
  it("is what `111-agent` parses: the four members, the record's fields and every bound, read from its source", () => {
    const constant = (name: string) => Number(new RegExp(`const ${name}: usize = (\\d+);`).exec(agent)![1]);
    const task = of("TaskIncident").properties!;
    expect([task.evidence!.maxItems, task.checks!.maxItems, task.ruled_out!.maxItems, of("TaskRequest").properties!.causes!.maxItems]).toEqual(
      ["MAX_EVIDENCE", "MAX_CHECKS", "MAX_RULED_OUT", "MAX_CAUSES"].map(constant),
    );
    const evidence = of("TaskEvidence").properties!;
    const check = of("TaskCheck").properties!;
    const cause = of("TaskCause").properties!;
    expect([evidence.id!, evidence.ref!, evidence.excerpt!, check.check_id!, check.result!, cause.id!, task.ruled_out!.items!, cause.text!].map((n) => n.maxLength)).toEqual(
      ["MAX_EVIDENCE_ID", "MAX_EVIDENCE_REF", "MAX_EXCERPT", "MAX_WORD", "MAX_WORD", "MAX_CAUSE_ID", "MAX_CAUSE_ID", "MAX_CAUSE_TEXT"].map(constant),
    );
    // the closed lists
    const list = (name: string) => [...new RegExp(`const ${name}: \\[&str; \\d+\\] = \\[([\\s\\S]*?)\\];`).exec(agent)![1]!.matchAll(/"(\w+)"/g)].map((m) => m[1]);
    expect([of("IncidentSeverity").enum, of("IncidentEvidenceKind").enum]).toEqual([list("SEVERITIES"), list("EVIDENCE_KINDS")]);
    // `id_ok`'s bytes are every id's pattern; it and `text_ok` refuse the empty string
    const idOk = /fn id_ok\([\s\S]*?\n\}/.exec(agent)![0];
    expect(idOk).toContain("is_ascii_alphanumeric()");
    const punct = [...idOk.matchAll(/b'(.)'/g)].map((m) => m[1]!);
    const pattern = `^[A-Za-z0-9${punct.filter((c) => c !== "-").join("")}${punct.includes("-") ? "-" : ""}]+$`;
    const diagnosis = task.diagnosis!.oneOf![0]!.properties!.cause_id!;
    const ids = [evidence.id!, check.check_id!, cause.id!, task.ruled_out!.items!, diagnosis];
    expect(ids.map((n) => n.pattern)).toEqual(ids.map(() => pattern));
    for (const fn of [idOk, /fn text_ok\([\s\S]*?\n\}/.exec(agent)![0]]) expect(fn).toContain("!s.is_empty()");
    for (const call of ["id_ok(&e.id", "id_ok(&c.check_id", "id_ok(&c.id", "id_ok(c, MAX_CAUSE_ID)", "id_ok(&d.cause_id", "text_ok(&c.result"]) expect(agent).toContain(call);
    expect([...ids, check.result!].map((n) => n.minLength)).toEqual([1, 1, 1, 1, 1, 1]);
    expect(diagnosis.maxLength).toBe(constant("MAX_CAUSE_ID"));
    const struct = /struct Incident \{([\s\S]*?)\n\}/.exec(agent)![1]!;
    const read = [...struct.matchAll(/^ {4}(\w+): (\S+),$/gm)];
    // an `Option` may be left out
    expect([...of("TaskIncident").required!].sort()).toEqual(read.filter((m) => !m[2]!.startsWith("Option<")).map((m) => m[1]).sort());
    for (const m of read) expect(Object.keys(task), m[1]).toContain(m[1]);
    const http = readFileSync(new URL("../../../3-intelligence/crates/agent111/src/http.rs", import.meta.url), "utf8");
    const req = /pub struct TaskRequest \{([\s\S]*?)\n\}/.exec(http)![1]!;
    expect(Object.keys(of("TaskRequest").properties!).sort()).toEqual([...req.matchAll(/pub (\w+):/g)].map((m) => m[1]).sort());
  });
  it("the adapter sends the mode, reads 202 and 204, and passes a refusal's code on", async () => {
    const replies = [jsonResponse({ schema: 1, task_id: "task-4" }, 202), new Response(null, { status: 204 }), problemResponse(409, "heal_full")];
    const r = recorder(() => replies.shift()!);
    const a = createHttpRepairs({ fetch: r.fetch });
    await expect(a.incidentTask("inc-0123456789ab", "explain")).resolves.toEqual({ schema: 1, task_id: "task-4" });
    await expect(a.incidentTask("../x", "diagnose")).resolves.toBeNull();
    await expect(a.incidentTask("inc-0123456789ab", "patch")).rejects.toMatchObject({ code: "heal_full" });
    expect(r.calls[0]!.init.body).toBe('{"mode":"explain"}');
    expect(r.calls[1]!.path).toBe("/api/v1/repairs/incidents/..%2Fx/task");
    expect(r.calls[0]!.headers["Content-Type"]).toBe("application/json");
  });
  it("the mock: each mode's answers and refusals, and the playbooks", () => {
    const m = createRepairsMock({ publish: () => 1 });
    const id = m.control.open()!.id;
    const code = (f: () => unknown) => {
      try {
        f();
      } catch (e) {
        return [(e as ApiError).status, (e as ApiError).code];
      }
      return null;
    };
    expect(validateAgainst("IncidentTaskAccepted", m.incidentTask(id, "diagnose"))).toEqual([]);
    expect(code(() => m.incidentTask(id, "explain"))).toEqual([409, "busy"]);
    m.control.finishTask(id);
    expect(code(() => m.incidentTask(id, "patch"))).toEqual([409, "needs_hub"]);
    m.control.setAgent(false);
    expect(m.incidentTask(id, "diagnose")).toBeNull();
    expect(code(() => m.incidentTask(id, "explain"))).toEqual([409, "component_unavailable"]);
    m.control.setStore("full", "heal class full");
    expect(code(() => m.incidentTask(id, "diagnose"))).toEqual([409, "heal_full"]);
    m.control.setStore("unavailable", "no key");
    expect(code(() => m.incidentTask(id, "diagnose"))).toEqual([503, "store_unavailable"]);
    expect(code(() => m.incidentTask("inc-ffffffffffff", "diagnose"))).toEqual([404, "not_found"]);
    expect(code(() => m.incidentTask(id, "fix" as never))).toEqual([400, "bad_request"]);
    const list = m.playbooks();
    expect(validateAgainst("PlaybookList", list)).toEqual([]);
    expect(list.playbooks.map((p) => p.state)).toEqual(["loaded", "refused"]);
  });
  it("through the mock adapter too", async () => {
    const a = createMockAdapter({ scenario: "healthy", clock: new FakeClock(T0), tokenDelayMs: 0 });
    made.push(a);
    const id = a.mock.repairsControl.open()!.id;
    await expect(a.mock.repairs.incidentTask(id, "explain")).resolves.toMatchObject({ schema: 1 });
    expect((await a.mock.repairs.playbooks()).playbooks.length).toBeGreaterThan(0);
  });
});

describe("part 3: the engine's changes, attempts, `applied` and cards (task C3)", () => {
  const ATT = "att-0123456789ab";
  it("the operations: a read and four writes, with their success codes and refusals", () => {
    const want: Record<string, [string, string, number, number[]]> = {
      listRepairChanges: ["GET", "/api/v1/repairs/changes", 200, [400]],
      undoRepairChange: ["POST", "/api/v1/repairs/changes/{id}/undo", 202, [401, 404, 409]],
      confirmRepairAttempt: ["POST", "/api/v1/repairs/attempts/{id}/confirm", 204, [401, 404, 409]],
      restoreRepairAttempt: ["POST", "/api/v1/repairs/attempts/{id}/restore", 202, [400, 401, 404, 409]],
      dismissRepairAttempt: ["POST", "/api/v1/repairs/attempts/{id}/dismiss", 204, [401, 404]],
    };
    for (const [id, [method, path, success, errors]] of Object.entries(want)) {
      const op = operations[id]!;
      expect([op.method, op.path, op.success, [...op.errors].sort()], id).toEqual([method, path, success, errors]);
    }
    const yaml = readFileSync(new URL("../../api/openapi.yaml", import.meta.url), "utf8");
    for (const [id, codes] of [["undoRepairChange", "busy, nothing_to_undo or changed_since"], ["confirmRepairAttempt", "confirm_window_closed or refused"], ["restoreRepairAttempt", "consent_required (`consent` carries text and hash) or busy"]] as const) {
      const block = yaml.slice(yaml.indexOf(`operationId: ${id}\n`)).split("\n  /api/")[0]!;
      expect(block, id).toContain(`"409": { description: "${codes}`);
    }
    const decide = yaml.slice(yaml.indexOf("operationId: decideProposal")).split("\n  /api/")[0]!;
    for (const word of ["403 `loopback_only`", "`action_hash`, answers 409 `refused`", "`heal_remove`"]) expect(decide).toContain(word);
    expect(PROBLEM_CODES as readonly string[]).not.toContain("would_lock_out");
  });
  it("a change and the list: every member there, the reasons closed", () => {
    const c = buildChange(3);
    expect(validateAgainst("Change", c)).toEqual([]);
    for (const undo_reason of ["changed_since", "not_kept", "one_shot"]) expect(validateAgainst("Change", { ...c, undo_available: false, undo_reason })).toEqual([]);
    expect(validateAgainst("Change", { ...c, incident_id: "inc-0123456789ab", issue_url: "https://example.org/new?title=x" })).toEqual([]);
    for (const bad of [{ undo_reason: "old" }, { attempt_id: "inc-0123456789ab" }, { kept_seq: -1 }])
      expect(validateAgainst("Change", { ...c, ...bad }), JSON.stringify(bad)).not.toEqual([]);
    for (const k of Object.keys(c)) {
      const { [k]: _gone, ...rest } = c as unknown as Record<string, unknown>;
      expect(validateAgainst("Change", rest), k).not.toEqual([]);
    }
    expect(validateAgainst("ChangeList", { schema: 1, changes: [c], next_after_seq: null })).toEqual([]);
    expect(validateAgainst("ChangeList", { schema: 1, changes: [c] })).not.toEqual([]);
    expect(validateAgainst("RestoreRequest", {})).toEqual([]);
    expect(validateAgainst("RestoreRequest", { accept_warning: "x" })).not.toEqual([]);
  });
  it("each `applied` shape is its own member", () => {
    const report = { applied: false, reverted: true, reason: "probe_failed", actions: [{ action: "identify", applied: false, reverted: true, skipped: false, reason: null }] };
    const shapes: [string, unknown][] = [
      ["AppliedPending", { pending: true }],
      ["AppliedPending", { pending: true, actions: [] }],
      ["AppliedMessage", { message_id: "msg-1" }],
      ["AppliedGroup", { group_id: "g", items: [{ target: "fc-1", id: "i" }] }],
      ["AppliedEdge", { edge_id: "e" }],
      ["AppliedRelay", { actions: ["carrier.flush"], flush_started: true }],
      ["ApplyReport", report],
      ["AppliedAttempt", { attempt_id: ATT, state: "awaiting_confirm" }],
      ["AppliedWithdrawn", { withdrawn: true }],
    ];
    for (const [name, value] of shapes) {
      expect(validateAgainst(name, value), name).toEqual([]);
      expect(validateAgainst("DecisionApplied", value), name).toEqual([]);
      // exactly one member takes it (the helper reads `oneOf` as `anyOf`; node111's validators do not)
      const takes = (schemas.DecisionApplied as { oneOf: { $ref: string }[] }).oneOf.map((m) => m.$ref.split("/").pop()!).filter((m) => validateAgainst(m, value).length === 0);
      expect(takes, name).toEqual([name]);
    }
    // a result no member names stays allowed, and is no named member's
    expect(validateAgainst("AppliedOther", { quota: 1 })).toEqual([]);
    expect(validateAgainst("AppliedPending", { pending: false })).not.toEqual([]);
    expect(validateAgainst("AppliedWithdrawn", { withdrawn: false })).not.toEqual([]);
    expect(validateAgainst("AppliedAttempt", { attempt_id: ATT, state: "running" })).not.toEqual([]);
    expect(validateAgainst("ApplyReport", { ...report, actions: [{ action: "identify" }] })).not.toEqual([]);
    expect((schemas.DecisionApplied as { oneOf: unknown[] }).oneOf).toHaveLength(9);
  });
  it("the adapter: the paths, the restore's body and a refusal's consent", async () => {
    const consent = { action: "component_enable", subject: "kiwix", warning_text: "t", hash: "c".repeat(64), addons: [] };
    const replies = [new Response(null, { status: 202 }), new Response(null, { status: 204 }), new Response(JSON.stringify({ type: "about:blank", title: "Consent required", status: 409, code: "consent_required", consent }), { status: 409, headers: { "Content-Type": "application/problem+json" } })];
    const r = recorder(() => replies.shift() ?? new Response(null, { status: 202 }));
    const a = createHttpRepairs({ fetch: r.fetch });
    await a.undoChange("../x");
    await a.confirmAttempt(ATT);
    await expect(a.restoreAttempt(ATT)).rejects.toMatchObject({ code: "consent_required" });
    await a.restoreAttempt(ATT, "c".repeat(64));
    await a.dismissAttempt(ATT);
    expect(r.calls.map((c) => c.path)).toEqual([
      "/api/v1/repairs/changes/..%2Fx/undo",
      `/api/v1/repairs/attempts/${ATT}/confirm`,
      `/api/v1/repairs/attempts/${ATT}/restore`,
      `/api/v1/repairs/attempts/${ATT}/restore`,
      `/api/v1/repairs/attempts/${ATT}/dismiss`,
    ]);
    expect([r.calls[2]!.init.body, r.calls[3]!.init.body]).toEqual(["{}", `{"accept_warning":"${"c".repeat(64)}"}`]);
    expect(r.calls.every((c) => c.headers["Content-Type"] === "application/json")).toBe(true);
  });
  it("the mock: the Undo, the confirm, the restore round trip and the dismissal", () => {
    const m = createRepairsMock({ publish: () => 1 });
    const code = (f: () => unknown) => {
      try {
        f();
      } catch (e) {
        return [(e as ApiError).status, (e as ApiError).code];
      }
      return null;
    };
    const a = m.control.keep();
    const b = m.control.keep({ undo_available: false, undo_reason: "changed_since" });
    const c = m.control.keep({ undo_available: false, undo_reason: "one_shot" });
    expect(validateAgainst("ChangeList", m.changes())).toEqual([]);
    expect(m.changes({ limit: 1 }).next_after_seq).toBe(a.kept_seq);
    expect(m.changes({ after_seq: a.kept_seq }).changes.map((x) => x.attempt_id)).toEqual([b.attempt_id, c.attempt_id]);
    m.control.setBusy(ATT);
    expect(code(() => m.undoChange(a.attempt_id))).toEqual([409, "busy"]);
    m.control.setBusy(null);
    m.undoChange(a.attempt_id);
    expect(code(() => m.undoChange(a.attempt_id))).toEqual([409, "nothing_to_undo"]);
    expect(code(() => m.undoChange(b.attempt_id))).toEqual([409, "changed_since"]);
    expect(code(() => m.undoChange(c.attempt_id))).toEqual([409, "nothing_to_undo"]);
    expect(code(() => m.undoChange(ATT))).toEqual([404, "not_found"]);
    m.control.setAttempt(ATT, "awaiting_confirm");
    expect(code(() => m.restoreAttempt(ATT))).toEqual([404, "not_found"]);
    m.confirmAttempt(ATT);
    expect(m.control.attemptState(ATT)).toBe("kept");
    expect(code(() => m.confirmAttempt(ATT))).toEqual([409, "confirm_window_closed"]);
    m.control.setAttempt(ATT, "revert_blocked");
    expect(code(() => m.restoreAttempt(ATT))).toEqual([409, "consent_required"]);
    expect(m.control.attemptState(ATT)).toBe("revert_blocked");
    m.restoreAttempt(ATT, RESTORE_HASH);
    expect(m.control.attemptState(ATT)).toBe("reverted");
    m.control.setAttempt(ATT, "revert_failed");
    m.dismissAttempt(ATT);
    expect(m.control.attemptState(ATT)).toBe("dismissed");
    expect(code(() => m.dismissAttempt(ATT))).toEqual([404, "not_found"]);
  });
  it("through the mock adapter too", async () => {
    const a = createMockAdapter({ scenario: "healthy", clock: new FakeClock(T0), tokenDelayMs: 0 });
    made.push(a);
    const change = a.mock.repairsControl.keep();
    await a.mock.repairs.undoChange(change.attempt_id);
    expect((await a.mock.repairs.changes()).changes[0]!.undo_available).toBe(false);
    await expect(a.mock.repairs.confirmAttempt(ATT)).rejects.toMatchObject({ code: "not_found" });
    await expect(a.mock.repairs.restoreAttempt(ATT)).rejects.toMatchObject({ code: "not_found" });
    await expect(a.mock.repairs.dismissAttempt(ATT)).rejects.toMatchObject({ code: "not_found" });
  });

  const card = (kind: string, body: unknown) => renderToStaticMarkup(createElement(ProposalBody, { kind, body: typeof body === "string" ? body : JSON.stringify(body) }));
  const plan = (actions: unknown[]) => ({ why: "**bold** [x](http://e)", incident: "inc-0123456789ab", playbook: "repair-x", cause: "oom", actions });
  it("`repair`, `fix` and `human_step` render from the parsed JSON, every argument shown, never as Markdown", () => {
    for (const kind of ["repair", "fix", "human_step"]) {
      const out = card(kind, plan([{ action: "settings.set", key: "fabric.hub_role", value: true }, { action: "human_step", steps: ["Run it.", "<b>again</b>"] }, { action: "advise", text: "*wait*" }]));
      expect(out, kind).toContain('data-testid="repair-card"');
      expect(out).toContain("key: fabric.hub_role · value: true");
      expect(out).toContain("1. Run it.\n2. &lt;b&gt;again&lt;/b&gt;");
      expect(out).toContain("**bold** [x](http://e)");
      expect(out).toContain("*wait*");
      expect(out).toContain("incident: inc-0123456789ab · playbook: repair-x · cause: oom");
      expect(out).not.toMatch(/<a |<strong|<em>|<b>/);
      expect(out.includes("Accepting tells the sender"), kind).toBe(kind === "fix");
    }
  });
  it("`kb_draft` renders its target, incidents and text preformatted", () => {
    const out = card("kb_draft", { target: "N03/transport/x.md", body: "## Details\n[x](http://e)", not_verified: ["alternatives"], incidents: ["inc-0123456789ab"] });
    expect(out).toContain("target: N03/transport/x.md · incidents: [&quot;inc-0123456789ab&quot;] · not verified: [&quot;alternatives&quot;]");
    expect(out).toMatch(/<pre[^>]*>## Details\n\[x\]\(http:\/\/e\)<\/pre>/);
    expect(out).not.toContain("<a ");
  });
  it("a body that is not the kind's shape is plain text, never a card and never Markdown", () => {
    for (const [kind, body] of [["repair", "**no**"], ["fix", "[]"], ["human_step", '{"actions":[]}'], ["kb_draft", "null"], ["kb_draft", '{"why":"w","actions":[]}']] as const) {
      const out = card(kind, body);
      expect(out, `${kind} ${body}`).not.toContain("repair-card");
      expect(out).toContain("not in the expected shape");
      expect(out).not.toContain("<strong");
    }
  });
  it("the `device` card names the three bridge actions", () => {
    const out = card("device", { why: "w", actions: [{ action: "bridge.edge.pause", edge_id: "e1" }, { action: "bridge.edge.set", edge_id: "e2", oversize: "drop", honour_ok_to_mqtt: true }, { action: "bridge.order.set", order: ["meshtastic", "tcp"] }] });
    for (const words of ["pause one relay", "relay e1.", "change one relay&#x27;s settings", "relay e2 · oversize: drop · honour ok-to-MQTT: true", "set the order of the bridge interfaces", "order: &quot;meshtastic&quot;, &quot;tcp&quot;"]) expect(out).toContain(words);
    expect(out).not.toContain("unknown action");
  });
  it("`bridge.order.set` shows every entry as its own, and no card for an order it cannot show", () => {
    const order = (o: unknown) => card("device", { why: "w", actions: [{ action: "bridge.order.set", order: o }] });
    const out = order(["tcp, meshtastic", ...Array.from({ length: 30 }, (_, n) => `interface-${n}`), "last"]);
    expect(out).toContain("order: &quot;tcp, meshtastic&quot;, &quot;interface-0&quot;");
    expect(out).toContain("&quot;interface-29&quot;, &quot;last&quot;");
    for (const bad of [["tcp", { name: "lora" }], ["tcp", 1], "tcp, lora", undefined]) {
      expect(order(bad), JSON.stringify(bad)).toContain("not in the expected shape");
      expect(order(bad)).not.toContain("set the order");
    }
  });
  it("a `fix` has no accept on a list row (§11.4 step 7); every other kind has, and a repair's runs its consent", () => {
    const row = (kind: (typeof PROPOSAL_KINDS)[number]) =>
      renderToStaticMarkup(createElement(ProposalCards, { proposals: [{ id: "p-1", title: "t", schema: 1, node_id: null, task_id: null, kind, created_at: "2026-11-16T09:00:00Z", body: "{}", decision: null }], onWhy: () => {}, onDecided: () => {} }));
    for (const kind of PROPOSAL_KINDS) {
      expect(row(kind).includes("Mark accepted"), kind).toBe(kind !== "fix");
      expect(row(kind), kind).toContain("Dismiss");
      expect(row(kind).includes("accepted on its review screen"), kind).toBe(kind === "fix");
    }
    expect(acceptRunsConsent("repair")).toBe(true);
    expect(acceptRunsConsent("fix")).toBe(true);
  });
  it("no text of the decision route counts the `device` vocabulary as it was before the bridge actions", () => {
    const api = readFileSync(new URL("../../api/openapi.yaml", import.meta.url), "utf8") + readFileSync(new URL("../../api/README.md", import.meta.url), "utf8");
    expect(api).not.toContain("four applied");
  });
});

describe("part 4: the settings and the fixes (task C4)", () => {
  const PEER = "a".repeat(64);
  it("the operations: who may call, success codes and refusals", () => {
    const want: Record<string, [string, string, number, number[]]> = {
      getRepairsSettings: ["GET", "/api/v1/repairs/settings", 200, [401]],
      patchRepairsSettings: ["PATCH", "/api/v1/repairs/settings", 200, [400, 401, 403, 409]],
      listRepairFixes: ["GET", "/api/v1/repairs/fixes", 200, [400]],
      getRepairFix: ["GET", "/api/v1/repairs/fixes/{id}", 200, [404]],
      sendRepairFix: ["POST", "/api/v1/repairs/fixes/{id}/send", 202, [400, 401, 404, 409, 503]],
    };
    for (const [id, [method, path, success, errors]] of Object.entries(want)) {
      const op = operations[id]!;
      expect([op.method, op.path, op.success, [...op.errors].sort()], id).toEqual([method, path, success, errors]);
    }
    expect(operations.patchRepairsSettings!.requestSchema).not.toBeNull();
    expect(operations.sendRepairFix!.requestSchema).not.toBeNull();
    const yaml = readFileSync(new URL("../../api/openapi.yaml", import.meta.url), "utf8");
    const block = (id: string) => yaml.slice(yaml.indexOf(`operationId: ${id}\n`)).split("\n  /api/")[0]!;
    expect(block("patchRepairsSettings")).toContain("consent_required (`consent` carries text and hash), needs_hub or component_unavailable");
    expect(block("patchRepairsSettings")).toContain("Loopback-only (403 `loopback_only`");
    expect(block("getRepairsSettings")).toContain("the agent's bearer does not read it (401)");
    expect(block("sendRepairFix")).toContain("`id` is the change's `attempt_id`");
  });
  it("`RepairsSettings` needs every §17.1 key; a patch takes any subset and only §17.1's values", () => {
    const s = buildRepairsSettings();
    expect(validateAgainst("RepairsSettings", s)).toEqual([]);
    expect(Object.keys(s)).toHaveLength(9);
    for (const k of Object.keys(s)) {
      const { [k]: _gone, ...rest } = s as unknown as Record<string, unknown>;
      expect(validateAgainst("RepairsSettings", rest), k).not.toEqual([]);
      expect(validateAgainst("RepairsSettingsPatch", { [k]: (s as unknown as Record<string, unknown>)[k] }), k).toEqual([]);
    }
    expect(validateAgainst("RepairsSettingsPatch", {})).toEqual([]);
    for (const bad of [{ "heal.autonomy": "auto" }, { "heal.fixes.send": "all" }, { "heal.fixes.receive": "anyone" }, { "heal.ask_hub": "true" }, { "heal.fixes.senders": ["x"] }, { accept_warning: "x" }])
      expect(validateAgainst("RepairsSettingsPatch", bad), JSON.stringify(bad)).not.toEqual([]);
    expect((schemas.RepairsSettingsPatch as { properties: Record<string, { maxItems?: number }> }).properties["heal.fixes.senders"]!.maxItems).toBe(8); // the helper does not check `maxItems`
  });
  it("a fix: every member there; the closed values; nulls only where a later schema leaves them", () => {
    const f = buildFix(3);
    expect(validateAgainst("Fix", f)).toEqual([]);
    expect(validateAgainst("Fix", { ...f, shown: "needs_later_release", state: "parked", fingerprint: null, cause_id: null, applies_to: null, actions: [] })).toEqual([]);
    for (const bad of [{ direction: "out" }, { state: "high_water" }, { shown: "hidden" }, { id: "att-0123456789ab" }, { author: "x" }, { actions: [{ action: {}, shown_as: "action" }] }, { actions: [{ action: { action: "x" }, shown_as: "button" }] }, { vouches: { accepted: -1, reverted: 0 } }])
      expect(validateAgainst("Fix", { ...f, ...bad }), JSON.stringify(bad)).not.toEqual([]);
    for (const k of Object.keys(f)) {
      const { [k]: _gone, ...rest } = f as unknown as Record<string, unknown>;
      expect(validateAgainst("Fix", rest), k).not.toEqual([]);
    }
    expect(validateAgainst("FixList", { schema: 1, fixes: [f], next_after_seq: null })).toEqual([]);
    expect(validateAgainst("FixList", { schema: 1, fixes: [f] })).not.toEqual([]);
    expect(validateAgainst("FixSend", { to: PEER })).toEqual([]);
    for (const bad of [{}, { to: "hub" }, { to: PEER.toUpperCase() }]) expect(validateAgainst("FixSend", bad), JSON.stringify(bad)).not.toEqual([]);
  });
  const caught = (f: () => unknown): ApiError => {
    try {
      f();
    } catch (e) {
      return e as ApiError;
    }
    throw new Error("did not throw");
  };
  const mock = (loopback = true) => createRepairsMock({ publish: () => 1, loopback: () => loopback });
  it("no view carries a consent hash; only the two requests take `accept_warning` (§17.3)", () => {
    const shape = (n: string) => JSON.stringify(schemas[n], (k, v: unknown) => (k === "description" ? undefined : v));
    for (const n of ["RepairsSettings", "Fix", "FixList", "FixAction", "FixAppliesTo", "FixFingerprint"]) expect(shape(n), n).not.toMatch(/accept_warning|hash|token|secret/i);
    for (const n of ["RepairsSettingsPatch", "FixSend"]) expect(shape(n), n).toContain("accept_warning");
  });
  it("a kept record outside this release's vocabulary still fits `Fix` (§11.4 step 5)", () => {
    const f = buildFix(3);
    const theirs = {
      ...f,
      state: "refused",
      shown: "does_not_apply",
      fingerprint: { layer: 12, subject: "s".repeat(200), reason_code: "" },
      applies_to: { category: "Hub5C", layers_run: Array.from({ length: 14 }, (_, i) => i), release: "r".repeat(100), components: Array.from({ length: 40 }, () => "c".repeat(100)) },
      actions: [{ action: { action: "x".repeat(100) }, shown_as: "their_words" }],
    };
    expect(validateAgainst("Fix", theirs)).toEqual([]);
  });
  it("the send has a code for a closed store and a full class, and the agent is given no way to the fixes", () => {
    const m = mock();
    const c = m.control.keep();
    m.patchSettings({ "heal.fixes.send": "home_hub" });
    for (const [state, status, code] of [["unavailable", 503, "store_unavailable"], ["full", 409, "heal_full"]] as const) {
      m.control.setStore(state);
      const e = caught(() => m.sendFix(c.attempt_id, { to: HUB_ID, accept_warning: CONSENT_HASHES.fix_send }));
      expect([e.status, e.code], state).toEqual([status, code]);
      expect(m.fixes().fixes).toEqual([]);
    }
    const yaml = readFileSync(new URL("../../api/openapi.yaml", import.meta.url), "utf8");
    const block = (id: string) => yaml.slice(yaml.indexOf(`operationId: ${id}\n`)).split("\n  /api/")[0]!;
    for (const word of ["503 `store_unavailable`", "409 `heal_full`"]) expect(block("sendRepairFix")).toContain(word);
    expect(block("listRepairFixes")).toContain("the agent has no tool over the fixes routes");
    expect(block("patchRepairsSettings")).toContain("with no enrolled home hub");
  });
  it("the mock's `heal.ask_hub` without a home hub: 409 `needs_hub`, nothing written", () => {
    const m = mock();
    m.control.setHomeHub(null);
    for (const accept_warning of [undefined, CONSENT_HASHES.heal_delegate])
      expect(caught(() => m.patchSettings({ "heal.ask_hub": true, "heal.notify": "transitions", accept_warning })).code).toBe("needs_hub");
    expect(m.settings()).toEqual(buildRepairsSettings());
    expect(m.patchSettings({ "heal.ask_hub": false })["heal.ask_hub"]).toBe(false);
  });
  it("the mock's settings: off loopback 403; a refused patch writes nothing; a widening asks its consent once", () => {
    expect(caught(() => mock(false).patchSettings({ "heal.notify": "off" })).code).toBe("loopback_only");
    const m = mock();
    expect(caught(() => m.patchSettings({ "heal.autonomy": "auto" as never })).code).toBe("bad_request");
    for (const patch of [{ "heal.serve_members": true }, { "heal.code_drafts": true }, { "heal.fixes.receive": "paired_hubs" as const }])
      expect(caught(() => m.patchSettings(patch)).code, JSON.stringify(patch)).toBe("needs_hub");
    m.control.setHub(true);
    expect(caught(() => m.patchSettings({ "heal.code_drafts": true })).code).toBe("component_unavailable");
    const ask = caught(() => m.patchSettings({ "heal.ask_hub": true, "heal.notify": "transitions" }));
    expect([ask.status, ask.code, ask.problem.consent?.action, ask.problem.consent?.hash]).toEqual([409, "consent_required", "heal_delegate", CONSENT_HASHES.heal_delegate]);
    expect(validateAgainst("ConsentRequired", ask.problem.consent)).toEqual([]);
    expect(m.settings()).toEqual(buildRepairsSettings());
    expect(caught(() => m.patchSettings({ "heal.ask_hub": true, accept_warning: CONSENT_HASHES.heal_serve })).code).toBe("consent_required");
    expect(m.patchSettings({ "heal.ask_hub": true, accept_warning: CONSENT_HASHES.heal_delegate })["heal.ask_hub"]).toBe(true);
    expect(m.patchSettings({ "heal.ask_hub": true })["heal.ask_hub"]).toBe(true);
    expect(caught(() => m.patchSettings({ "heal.serve_members": true })).problem.consent?.action).toBe("heal_serve");
    expect(validateAgainst("RepairsSettings", m.settings())).toEqual([]);
  });
  it("the mock's send: off refuses, the hub only under `home_hub`, every send asks `fix_send`, then a sent fix lists", () => {
    const m = mock();
    const c = m.control.keep();
    const send = (to: string, accept_warning?: string) => m.sendFix(c.attempt_id, { to, accept_warning });
    expect(caught(() => send(HUB_ID, CONSENT_HASHES.fix_send)).code).toBe("refused");
    m.patchSettings({ "heal.fixes.send": "home_hub" });
    expect(caught(() => send(PEER)).code).toBe("refused");
    expect(caught(() => m.sendFix("att-ffffffffffff", { to: HUB_ID })).code).toBe("not_found");
    expect(caught(() => send(HUB_ID)).problem.consent?.action).toBe("fix_send");
    expect(m.fixes().fixes).toEqual([]);
    send(HUB_ID, CONSENT_HASHES.fix_send);
    const list = m.fixes();
    expect(validateAgainst("FixList", list)).toEqual([]);
    expect(list.fixes.map((f) => [f.direction, f.shown])).toEqual([["sent", "sent"]]);
    expect(caught(() => send(HUB_ID)).code).toBe("consent_required"); // the next send asks again
    m.patchSettings({ "heal.fixes.send": "contacts" });
    send(PEER, CONSENT_HASHES.fix_send);
    expect(m.fixes().fixes).toHaveLength(2);
  });
  it("the mock's fixes page by their `seq` and are read by id", () => {
    const m = mock();
    const [a, b] = [m.control.addFix(), m.control.addFix()];
    const p1 = m.fixes({ limit: 1 });
    expect(p1.fixes.map((f) => f.id)).toEqual([a.id]);
    expect(m.fixes({ after_seq: p1.next_after_seq! })).toMatchObject({ fixes: [{ id: b.id }], next_after_seq: null });
    expect(m.fix(b.id)).toEqual(b);
    expect(caught(() => m.fix("0".repeat(64))).code).toBe("not_found");
    expect(caught(() => m.fixes({ limit: 0 })).code).toBe("bad_request");
  });
  it("through the mock adapter, the settings write follows the session's loopback", async () => {
    const a = createMockAdapter({ scenario: "healthy", clock: new FakeClock(T0), tokenDelayMs: 0, latencyMs: 0 });
    made.push(a);
    await expect(a.mock.repairs.patchSettings({ "heal.notify": "transitions" })).resolves.toMatchObject({ "heal.notify": "transitions" });
    await expect(a.mock.repairs.settings()).resolves.toMatchObject({ "heal.notify": "transitions" });
    const lan = createMockAdapter({ scenario: "lan-unpaired", clock: new FakeClock(T0), tokenDelayMs: 0, latencyMs: 0 });
    made.push(lan);
    await lan.auth.pair("aaaa bbbb");
    await expect(lan.mock.repairs.patchSettings({ "heal.notify": "off" })).rejects.toMatchObject({ status: 403, code: "loopback_only" });
    await expect(lan.mock.repairs.settings()).resolves.toEqual(buildRepairsSettings());
  });
});

describe("part 5: the drafts (task C5)", () => {
  const yaml = () => readFileSync(new URL("../../api/openapi.yaml", import.meta.url), "utf8");
  const block = (id: string) => yaml().slice(yaml().indexOf(`operationId: ${id}\n`)).split("\n  /api/")[0]!.split("\ncomponents:")[0]!;
  const draft = { id: "dft-0123456789ab", class: "kb", state: "open", incident_id: null, title: "A note", issue_url: null };

  it("the operations: three reads, the two downloads `text/plain` with the node-id flag off by default", () => {
    const want: Record<string, [string, number[], string[], string]> = {
      listRepairDrafts: ["/api/v1/repairs/drafts", [400, 503], ["after_seq", "limit", "state"], "application/json"],
      getRepairDraftMbox: ["/api/v1/repairs/drafts/{id}/mbox", [400, 401, 403, 404, 503], ["include_node_id"], "text/plain"],
      getRepairDraftPr: ["/api/v1/repairs/drafts/{id}/pr", [400, 401, 404, 503], ["include_node_id"], "text/plain"],
    };
    for (const [id, [path, errors, query, type]] of Object.entries(want)) {
      const op = operations[id]!;
      expect([op.method, op.path, op.success, [...op.errors].sort(), op.query.map((q) => q.name).sort(), op.contentType], id).toEqual(["GET", path, 200, errors, query, type]);
    }
    expect(yaml()).toMatch(/includeNodeId: \{ name: include_node_id, in: query, .*default: false \} \}/);
  });
  it("a download is bounded, untrusted and refused to the agent's bearer; the list is not", () => {
    for (const id of ["getRepairDraftMbox", "getRepairDraftPr"]) {
      expect(operations[id]!.schema, id).toMatchObject({ type: "string", maxLength: 1_048_576 });
      expect(block(id)).toContain("the agent's bearer is refused (401)");
      expect(block(id)).toContain("preformatted");
    }
    expect(block("listRepairDrafts")).toContain("The agent's bearer reads it");
  });
  it("the fetch is the export and says so; a GET that writes refuses another origin; every held draft is servable", () => {
    const mbox = block("getRepairDraftMbox");
    for (const words of ["no preview leaves it `open`", "without a second fetch", "403 `bad_request`", "`Sec-Fetch-Site` is `cross-site` or `same-site`", "409 `oversize`, files nothing"]) expect(mbox).toContain(words);
    expect(["getRepairDraftMbox", "getRepairDraftPr", "listRepairDrafts"].map((id) => operations[id]!.bearerRefused === true)).toEqual([true, true, false]);
    // the other two GETs the bearer does not read carry the same mark
    expect(["listRepairAudit", "getRepairsSettings"].map((id) => operations[id]!.bearerRefused)).toEqual([true, true]);
    expect(block("decideProposal")).toContain("a `patch` or `kb_draft` accept whose draft would render past 1,048,576 bytes; nothing is filed");
  });
  it("a draft: every member there, the values closed, the title and URL bounded", () => {
    expect(validateAgainst("Draft", draft)).toEqual([]);
    expect(validateAgainst("Draft", { ...draft, class: "code", state: "exported", incident_id: "inc-0123456789ab" })).toEqual([]);
    for (const bad of [{ class: "typed" }, { state: "sent" }, { id: "att-0123456789ab" }, { incident_id: "x" }, { title: null }]) expect(validateAgainst("Draft", { ...draft, ...bad }), JSON.stringify(bad)).not.toEqual([]);
    for (const k of Object.keys(draft)) {
      const { [k]: _gone, ...rest } = draft as unknown as Record<string, unknown>;
      expect(validateAgainst("Draft", rest), k).not.toEqual([]);
    }
    const props = (schemas.Draft as { properties: Record<string, { maxLength?: number }> }).properties;
    expect([props.title!.maxLength, props.issue_url!.maxLength]).toEqual([256, 8192]); // the helper does not check `maxLength` on a union
    expect(validateAgainst("DraftList", { schema: 1, drafts: [draft], next_after_seq: null })).toEqual([]);
    expect(validateAgainst("DraftList", { schema: 1, drafts: [draft] })).not.toEqual([]);
    expect([[...DRAFT_CLASSES], [...DRAFT_STATES]]).toEqual([schemas.DraftClass!.enum, schemas.DraftState!.enum]);
  });
  it("the `agent` row's reason codes name `prompts_invalid`", () => {
    expect((schemas.ServiceRecord as { properties: { reason_code: { description: string } } }).properties.reason_code.description).toContain("prompts_invalid");
  });
  it("the adapter: the paths, the flag only when ticked, the text as it came, a refusal's code", async () => {
    const seen: [string, string | undefined][] = [];
    let reply = () => new Response("From x\n<b>not html</b>\n", { headers: { "Content-Type": "text/plain" } });
    const r = createHttpRepairs({ fetch: (async (input: unknown, init?: RequestInit) => (seen.push([String(input), (init?.headers as Record<string, string>).Accept]), reply())) as typeof fetch });
    await expect(r.draftMbox("dft-0123456789ab")).resolves.toBe("From x\n<b>not html</b>\n");
    await r.draftPr("dft-0123456789ab", true);
    await r.draftMbox("../x?include_node_id=true");
    reply = () => jsonResponse({ schema: 1, drafts: [], next_after_seq: null });
    await r.drafts({ state: "exported", limit: 5 });
    expect(seen).toEqual([
      ["/api/v1/repairs/drafts/dft-0123456789ab/mbox", "text/plain"],
      ["/api/v1/repairs/drafts/dft-0123456789ab/pr?include_node_id=true", "text/plain"],
      ["/api/v1/repairs/drafts/..%2Fx%3Finclude_node_id%3Dtrue/mbox", "text/plain"],
      ["/api/v1/repairs/drafts?state=exported&limit=5", "application/json"],
    ]);
    reply = () => problemResponse(503, "store_unavailable");
    await expect(r.draftPr("dft-0123456789ab")).rejects.toMatchObject({ status: 503, code: "store_unavailable" });
  });
  it("the mock: the mbox download exports, `PR.md` does not, the node id only when asked, paging and refusals", () => {
    const m = createRepairsMock({ publish: () => 1 });
    const [a, b] = [m.control.addDraft(), m.control.addDraft({ class: "kb" })];
    expect(validateAgainst("DraftList", m.drafts())).toEqual([]);
    expect(m.draftPr(a.id)).not.toMatch(/[0-9a-f]{64}/);
    expect(m.drafts({ state: "open" }).drafts).toHaveLength(2);
    expect(m.draftMbox(a.id)).not.toMatch(/9{64}/);
    expect(m.draftMbox(a.id, true)).toMatch(/9{64}/);
    expect(m.drafts({ state: "exported" }).drafts.map((d) => d.id)).toEqual([a.id]);
    const p1 = m.drafts({ limit: 1 }); // an export moved `a` past `b`
    expect(p1.drafts.map((d) => d.id)).toEqual([b.id]);
    expect(m.drafts({ after_seq: p1.next_after_seq! })).toMatchObject({ drafts: [{ id: a.id }], next_after_seq: null });
    const code = (f: () => unknown): string => {
      try {
        f();
      } catch (e) {
        return (e as ApiError).code;
      }
      return "ok";
    };
    expect(code(() => m.draftMbox("dft-ffffffffffff"))).toBe("not_found");
    expect(code(() => m.drafts({ state: "sent" as never }))).toBe("bad_request");
    m.control.setStore("unavailable");
    expect(code(() => m.draftPr(a.id))).toBe("store_unavailable");
    expect(code(() => m.drafts())).toBe("store_unavailable"); // never an empty page
  });
  it("through the mock adapter too", async () => {
    const a = createMockAdapter({ scenario: "healthy", clock: new FakeClock(T0), tokenDelayMs: 0, latencyMs: 0 });
    made.push(a);
    const d = a.mock.repairsControl.addDraft();
    await expect(a.mock.repairs.draftMbox(d.id)).resolves.toContain("Subject: [PATCH] ");
    await expect(a.mock.repairs.draftPr(d.id)).resolves.toContain(d.id);
    await expect(a.mock.repairs.drafts({ state: "exported" })).resolves.toMatchObject({ drafts: [{ id: d.id }] });
  });
});
