// The Repairs page (os/9-evolution/README.md §14.1, §14.2, §14.5; task U2): the verdict, Needs you, the Timeline and the Changes from the
// mock, the store line, "needs a hub", the repair card, the consent text byte for byte, the thirteen display phases, the acts and when the page
// reads. The mock's `GET /repairs` holds no waiting item, so the items are written here over the mock's incidents and attempts.
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { createElement as h, type ReactElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createRepairsMock, RESTORE_HASH } from "../src/lib/api/mock/repairs";
import { ApiError } from "../src/lib/api/problem";
import type { RepairsAdapter } from "../src/lib/api/repairs";
import type { Attempt, ConsentRequired, Incident, NeedsYouItem, Proposal, RepairsStatus } from "../src/lib/api/types";
import { decideProposal } from "../src/views/agent/proposals";
import { ConsentPanel, runConsent } from "../src/views/messages/net/consent";
import { RepairsView, type RepairsViewProps } from "../src/views/settings/l9";
import {
  actionWords,
  actorText,
  askAbout,
  askMark,
  confirmWords,
  listAllChanges,
  needsHub,
  PHASES,
  phaseOf,
  repairProblem,
  repairsReader,
  proposalsFor,
  restore,
  seenText,
  stillRunning,
  storeLine,
  undoReasonText,
  verdictText,
  watchRepairs,
  type Attempter,
  type PhaseContext,
  type RepairsSource,
} from "../src/views/settings/l9/model";

afterEach(() => {
  vi.restoreAllMocks();
});

const mock = () => createRepairsMock({ publish: () => 0, loopback: () => true });
const text = (markup: string): string =>
  markup
    .replace(/<!-- -->/g, "")
    .replace(/&#x27;/g, "'")
    .replace(/&quot;/g, '"')
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&amp;/g, "&");
const html = (el: ReactElement): string => text(renderToStaticMarkup(el));

const attempt = (over: Partial<Attempt> = {}): Attempt => ({
  id: "att-000000000001",
  proposal_id: "p1",
  incident_id: "inc-000000000001",
  action: "rns.posture.set",
  target: "rns",
  state: "kept",
  probe: { name: "rnsd answers", result: "pass" },
  confirm_by: null,
  ...over,
});

const proposal = (over: Partial<Proposal> & { body?: string } = {}): Proposal => ({
  schema: 1,
  id: "p1",
  node_id: null,
  task_id: null,
  kind: "repair",
  title: "Restart the agent",
  body: JSON.stringify({ why: "The agent exited.", incident: "inc-000000000001", playbook: "repair-agent-child-exit", cause: "model_missing", actions: [] }),
  created_at: "2026-12-25T09:00:00Z",
  decision: null,
  ...over,
});

const item = (kind: NeedsYouItem["kind"], id: string, title = "A change"): NeedsYouItem => ({ kind, id, title, incident_id: "inc-000000000001" });

/** A page over the mock: its status, its incidents and its changes. */
function view(over: Partial<RepairsViewProps> = {}, m = mock()): string {
  const base: RepairsViewProps = {
    status: m.status(),
    incidents: m.incidents().incidents,
    proposals: [],
    changes: m.changes().changes,
    changesFailed: false,
    askHub: false,
    onDone: () => undefined,
  };
  return html(h(RepairsView, { ...base, ...over }));
}

describe("the sections, from the mock (§14.1)", () => {
  it("verdict, nothing waiting, one row per incident and the kept change with its Undo", () => {
    const m = mock();
    m.control.open();
    m.control.keep();
    const page = view({}, m);
    expect(page).toContain("Nothing needs repair.");
    expect(page).toContain("1 problem is open.");
    expect(page).toContain("Nothing is waiting for you.");
    expect(page).toContain("agent: child exit");
    expect(page).toContain("(layer 3)");
    expect(page).toContain("model file not found");
    expect(page).toContain("exit_is: true");
    expect(page).toContain("rns.posture.set on rns");
    expect(page).toMatch(/<button[^>]*>Undo/);
    expect(page).toContain("By itself the node only puts a change back");
  });

  it("the verdict's three sentences", () => {
    const two = [item("proposal", "a"), item("proposal", "b")];
    expect(verdictText({ verdict: "clear", needs_you: [] })).toBe("Nothing needs repair.");
    expect(verdictText({ verdict: "waiting", needs_you: two })).toBe("2 repairs are waiting for you.");
    expect(verdictText({ verdict: "waiting", needs_you: two.slice(1) })).toBe("1 repair is waiting for you.");
    expect(verdictText({ verdict: "confirm", needs_you: two })).toBe("A change is waiting for your confirmation");
  });

  it("the store line: full links to the Storage page's offer, unavailable names its reason, journal waits, open says nothing", () => {
    const m = mock();
    expect(storeLine(m.status().store)).toBeNull();
    expect(view({}, m)).not.toContain("repairs-store");
    m.control.setStore("full");
    expect(view({}, m)).toMatch(/repairs store is full[^]*href="#\/settings\/l8"/);
    m.control.setStore("unavailable", "key_mismatch");
    const gone = view({}, m);
    expect(gone).toContain("unavailable: key_mismatch");
    expect(gone).not.toContain('href="#/settings/l8"');
    m.control.setStore("journal");
    expect(view({}, m)).toContain("Repairs wait for the store.");
  });

  it("needs a hub: an open undiagnosed incident with `heal.ask_hub` off links to the switch; with it on, or unread, it does not", () => {
    const m = mock();
    m.control.open();
    const off = view({ askHub: false }, m);
    expect(off).toContain("it needs a hub");
    expect(off).toContain('href="#/settings/l9#heal.ask_hub"');
    expect(view({ askHub: true }, m)).not.toContain("needs a hub");
    expect(view({ askHub: undefined }, m)).not.toContain("needs a hub");
    const i = m.incidents().incidents[0]!;
    expect(needsHub({ ...i, diagnosis: { cause_id: "x", by: "t0", confidence: { checks_satisfied: 1000, agreement: "rule_only" } } }, false)).toBe(false);
    expect(needsHub({ ...i, state: "closed" }, false)).toBe(false);
  });
});

describe("Needs you (§14.1)", () => {
  const withItems = (items: NeedsYouItem[], m = mock(), over: Partial<RepairsViewProps> = {}): string =>
    view({ status: { ...m.status(), verdict: "waiting", needs_you: items }, ...over }, m);

  it("a repair card: cause, each action with its probe and its Not undone column, as text", () => {
    const body = JSON.stringify({
      why: "[click](http://evil.example) ‮reversed",
      incident: "inc-000000000001",
      playbook: "x",
      cause: "stack_down",
      actions: [{ action: "service.restart", service_id: "transport" }, { action: "rns.posture.set", enable_transport: true }],
    });
    const page = withItems([item("proposal", "p1")], mock(), { proposals: [proposal({ body })] });
    expect(page).toContain("Cause: ");
    expect(page).toContain("stack_down");
    expect(page).toContain("service_id: transport");
    expect(page).toContain("enable_transport: true");
    const notUndone = [...page.matchAll(/data-testid="not-undone">([^<]*)</g)].map((x) => x[1]);
    expect(notUndone).toEqual(["the restart and what the service held in memory. A restart cannot be undone", "the Reticulum restart and the links it dropped"]);
    expect(page.replace(/<[^>]*>/g, "")).toContain("Probe: the service is out of error");
    expect(page).toContain("[click](http://evil.example) reversed");
    expect(page).not.toContain('href="http');
    expect(page).not.toContain("‮");
    expect(page).toContain("Accept, with automatic undo");
    expect(actionWords({ action: "bridge.edge.set" }).notUndone).toBe("copies already relayed");
    expect(actionWords({ action: "settings.set", key: "fabric.quota.transit" }).notUndone).toContain("removes");
    expect(actionWords({ action: "component.enable" }).notUndone).toContain("acceptance");
  });

  it("a peer's fix has no accept on its row", () => {
    const page = withItems([item("proposal", "p1")], mock(), { proposals: [proposal({ kind: "fix" })] });
    expect(page).toContain("only on its full review screen");
    expect(page).toContain("their words, not checked");
    expect(page).toContain("Dismiss");
    expect(page).not.toContain("Accept, with");
  });

  it("confirm, revert_failed, revert_blocked and refused each have their controls", () => {
    const m = mock();
    m.control.open({
      attempts: [attempt({ state: "awaiting_confirm", confirm_by: "session", action: "settings.set", target: "fabric.listen_lan" })],
    });
    const confirm = withItems([item("confirm", "att-000000000001")], m);
    expect(confirm).toContain("I looked again, keep it");
    expect(confirm).toContain("It does not prove that members can still reach this hub.");
    expect(confirm).toContain("same browser session");
    expect(confirm).toContain("probe rnsd answers: pass");
    expect(confirm).not.toContain("Leave as is");
    expect(confirmWords({ target: "rns", confirm_by: "peer" }).join(" ")).not.toContain("members");
    const failed = withItems([item("revert_failed", "att-000000000001")], m);
    expect(failed).toContain("Leave as is");
    expect(failed).not.toContain(">Restore");
    const blocked = withItems([item("revert_blocked", "att-000000000001")], m);
    expect(blocked).toContain(">Restore");
    expect(blocked).toContain("Leave as is");
    const refused = withItems([item("refused", "a".repeat(64), "A fix does not apply here")], m);
    expect(refused).toContain("A fix does not apply here");
    expect(refused).not.toContain("Accept");
  });
});

describe("the consent dialog shows the node's text byte for byte (§14.1, §17.2)", () => {
  const shown = (consent: ConsentRequired): string => {
    const markup = renderToStaticMarkup(h(ConsentPanel, { consent, onConfirm: () => undefined, onCancel: () => undefined }));
    return text(/data-testid="consent-text">([^]*?)<\/pre>/.exec(markup)![1]!);
  };

  it("restore of a blocked revert, from the mock", async () => {
    const m = mock();
    m.control.setAttempt("att-000000000001", "revert_blocked");
    const asked: ConsentRequired[] = [];
    let mockText = "";
    const ask: Attempter = (call) =>
      runConsent(call, async (c) => {
        asked.push(c);
        return true;
      });
    const adapter: Pick<RepairsAdapter, "restoreAttempt"> = {
      restoreAttempt: async (id, hash) => {
        try {
          m.restoreAttempt(id, hash);
        } catch (e) {
          if (e instanceof ApiError && e.problem.consent) mockText = e.problem.consent.warning_text;
          throw e;
        }
      },
    };
    expect(await restore(ask, adapter, "att-000000000001")).toBe("done");
    expect(mockText).not.toBe("");
    expect(shown(asked[0]!)).toBe(mockText);
    expect(asked[0]!.hash).toBe(RESTORE_HASH);
    expect(m.control.attemptState("att-000000000001")).toBe("reverted");
  });

  it("a `heal_remove` accept: the text is shown as sent, and a no leaves the proposal open", async () => {
    const warning = 'This repair removes 3 stored items.\nNot undone: items "evicted" <for good>.';
    const hash = "1".repeat(64);
    const sent: (string | undefined)[] = [];
    const decide = async (_id: string, _d: string, h2?: string): Promise<Proposal> => {
      sent.push(h2);
      if (h2 !== hash) throw new ApiError({ type: "about:blank", title: "Consent required", status: 409, code: "consent_required", consent: { action: "heal_remove", subject: "p1", warning_text: warning, hash, addons: [] } });
      return proposal();
    };
    let seen = "";
    const attemptWith =
      (yes: boolean): Attempter =>
      (call) =>
        runConsent(call, async (c) => {
          seen = shown(c);
          return yes;
        });
    expect(await decideProposal({ decide }, attemptWith(false), { id: "p1", kind: "repair" }, "accepted")).toBe("cancelled");
    expect(seen).toBe(warning);
    expect(sent).toEqual([undefined]);
    expect(await decideProposal({ decide }, attemptWith(true), { id: "p1", kind: "repair" }, "accepted")).toBe("done");
    expect(sent[sent.length - 1]).toBe(hash);
  });
});

describe("the thirteen display phases (§14.2)", () => {
  const base = (): Incident => {
    const m = mock();
    return m.control.open()!;
  };
  const ctx = (over: Partial<PhaseContext> = {}): PhaseContext => ({ proposals: [], needs: [], running: false, ...over });
  const diagnosed = (cause_id: string): Incident["diagnosis"] => ({ cause_id, by: "t0", confidence: { checks_satisfied: 1000, agreement: "rule_only" } });
  const i = base();
  const open = (over: Partial<Incident>): Incident => ({ ...i, id: "inc-000000000001", ...over });
  const decided = (decision: "accepted" | "dismissed", applied?: unknown): Proposal =>
    proposal({ decision: { decision, at: "2026-12-25T10:00:00Z", ...(applied === undefined ? {} : { applied: applied as never }) } });
  const cases: [string, Incident, PhaseContext, (typeof PHASES)[number]][] = [
    ["nothing yet", open({}), ctx(), "open"],
    ["a task runs", open({}), ctx({ running: true }), "diagnosing"],
    ["an undecided proposal", open({}), ctx({ proposals: [proposal()] }), "proposed"],
    ["armed", open({ attempts: [attempt({ state: "armed" })] }), ctx(), "applying"],
    ["waiting for the confirm", open({ attempts: [attempt({ state: "awaiting_confirm" })] }), ctx(), "awaiting_confirm"],
    ["kept", open({ attempts: [attempt({ state: "kept" })] }), ctx(), "kept"],
    ["reverted", open({ attempts: [attempt({ state: "reverted" })] }), ctx(), "reverted"],
    ["revert failed", open({ attempts: [attempt({ state: "revert_failed" })] }), ctx(), "revert_failed"],
    ["revert blocked", open({ attempts: [attempt({ state: "revert_blocked" })] }), ctx(), "revert_blocked"],
    ["interrupted leaves it open", open({ attempts: [attempt({ state: "interrupted" })] }), ctx(), "open"],
    ["closed", open({ state: "closed", outcome: "fixed" }), ctx(), "resolved"],
    ["dismissed", open({ state: "closed", outcome: "dismissed" }), ctx(), "dismissed"],
    ["a person said no", open({}), ctx({ proposals: [decided("dismissed")] }), "dismissed"],
    ["the node withdrew", open({}), ctx({ proposals: [decided("dismissed", { withdrawn: true })] }), "open"],
    ["111d refused the accept", open({}), ctx({ needs: [item("refused", "p1")], proposals: [proposal()] }), "refused"],
    ["a refused fix", open({}), ctx({ needs: [item("refused", "a".repeat(64))] }), "refused"],
    ["cause unknown", open({ diagnosis: diagnosed("unknown") }), ctx(), "unable_to_diagnose"],
    ["cause known", open({ diagnosis: diagnosed("stack_down") }), ctx(), "open"],
  ];
  it.each(cases)("%s", (_name, incident, context, phase) => {
    expect(phaseOf(incident, context)).toBe(phase);
  });
  it("every phase is reached, and `refused` never by a human's no", () => {
    expect(new Set(cases.map((c) => c[3]))).toEqual(new Set(PHASES));
    expect(PHASES).toHaveLength(13);
    expect(cases.filter((c) => c[3] === "refused").every((c) => c[2].needs.some((n) => n.kind === "refused"))).toBe(true);
  });
  it("the row shows the phase and the actor of the last step", () => {
    const m = mock();
    m.control.open({ attempts: [attempt({ state: "reverted" })] });
    const page = view({}, m);
    expect(page).toContain('data-phase="reverted"');
    expect(page).toContain("last step: the node put the change back");
    expect(actorText(open({ state: "closed", outcome: "self_recovered" }), [])).toBe("nobody: it recovered by itself");
    expect(actorText(open({}), [decided("accepted")])).toBe("you decided its proposal");
    expect(actorText(open({ diagnosis: diagnosed("x") }), [])).toBe("the node's checks diagnosed it");
  });
});

describe("the changes and the acts (§7.7, §18.1)", () => {
  it("why a change cannot be undone, in the spec's words", () => {
    expect(undoReasonText({ undo_reason: "changed_since" })).toBe("changed since, cannot undo");
    expect(undoReasonText({ undo_reason: "one_shot" })).toBe("A restart cannot be undone");
    expect(undoReasonText({ undo_reason: "not_kept" })).toBe("no longer kept, cannot undo");
    const m = mock();
    m.control.keep({ undo_available: false, undo_reason: "one_shot" });
    const page = view({}, m);
    expect(page).toContain("A restart cannot be undone");
    expect(page).not.toMatch(/<button[^>]*>Undo/);
    expect(view({ changes: null, changesFailed: true })).toContain("could not be read");
  });

  it("every page of changes is read", async () => {
    const m = mock();
    for (let n = 0; n < 3; n++) m.control.keep();
    const seen: unknown[] = [];
    const all = await listAllChanges({
      changes: async (q) => {
        seen.push(q?.after_seq);
        return m.changes({ ...q, limit: 2 });
      },
    });
    expect(all).toHaveLength(3);
    expect(seen).toHaveLength(2);
  });

  it("Explain and Ask again: a task, the checks alone, a refusal in words", async () => {
    const m = mock();
    const i = m.control.open()!;
    const a: Pick<RepairsAdapter, "incidentTask"> = { incidentTask: async (id, mode) => m.incidentTask(id, mode) };
    expect(await askAbout(a, i.id, "explain")).toMatchObject({ ok: true, running: true });
    expect(await askAbout(a, i.id, "diagnose")).toMatchObject({ ok: false, running: true });
    m.control.finishTask(i.id);
    m.control.setAgent(false);
    expect(await askAbout(a, i.id, "diagnose")).toEqual({ ok: true, text: "Checked again without a model.", running: false });
    expect((await askAbout(a, i.id, "explain")).text).toBe("No local AI runs on this node.");
  });

  it("a busy node names the change only by a well-formed id, and a closed confirm window says what happens", () => {
    const err = (code: "busy" | "confirm_window_closed", detail?: string) => new ApiError({ type: "about:blank", title: "x", status: 409, code, ...(detail ? { detail } : {}) });
    expect(repairProblem(err("busy", "att-0123456789ab"))).toContain("(att-0123456789ab)");
    expect(repairProblem(err("busy", "<img src=x>"))).not.toContain("img");
    expect(repairProblem(err("confirm_window_closed"))).toContain("puts the change back");
  });
});

describe("when the page reads (§14.1: event-fed, no timer)", () => {
  it("reads on open; a proposal re-reads the verdict, an incident the changes; a reset re-reads an empty slice; no timer starts", () => {
    const timeout = vi.spyOn(globalThis, "setTimeout");
    const interval = vi.spyOn(globalThis, "setInterval");
    let listener = () => {};
    let state = { proposals: null as unknown, incidents: null as unknown, meta: {}, repairs: null as RepairsStatus | null };
    const calls: string[] = [];
    const store = {
      getState: () => state,
      subscribe: (l: () => void) => ((listener = l), () => void calls.push("off")),
      refreshRepairs: async () => void calls.push("status"),
      refreshIncidents: async () => void calls.push("incidents"),
      refreshProposals: async () => void calls.push("proposals"),
    } as unknown as RepairsSource;
    const off = watchRepairs(store, (all) => void calls.push(all ? "reload all" : "reload"));
    const next = (patch: Partial<typeof state>) => {
      calls.length = 0;
      state = { ...state, ...patch };
      listener();
      return [...calls].sort();
    };
    expect(calls.sort()).toEqual(["incidents", "proposals", "reload all", "status"]);
    expect(next({})).toEqual([]);
    expect(next({ incidents: [] })).toEqual(["reload"]);
    expect(next({ proposals: [] })).toEqual(["status"]);
    const status = mock().status();
    expect(next({ repairs: status })).toEqual(["reload"]);
    expect(next({ repairs: { ...status, open: 3 } })).toEqual([]);
    expect(next({ repairs: { ...status, needs_you: [item("confirm", "att-000000000001")] } })).toEqual(["reload"]);
    expect(next({ meta: {} })).toEqual(["reload all"]);
    expect(next({ meta: {}, repairs: null, incidents: null })).toEqual(["incidents", "reload all", "status"]);
    calls.length = 0;
    off();
    expect(calls).toEqual(["off"]);
    view();
    expect(timeout).not.toHaveBeenCalled();
    expect(interval).not.toHaveBeenCalled();
    const dir = join(__dirname, "..", "src", "views", "settings", "l9");
    for (const f of readdirSync(dir)) expect(readFileSync(join(dir, f), "utf8"), f).not.toMatch(/setTimeout|setInterval|useNow/);
  });
});

describe("what the store does not hold", () => {
  it("one pass at a time with one trailing pass; the settings only when asked for, or not read yet", async () => {
    const m = mock();
    let walks = 0;
    let settings = 0;
    let fail = true;
    const lists: unknown[] = [];
    const read = repairsReader(
      async () => ({
        changes: async (q) => (walks++, m.changes(q)),
        settings: async () => {
          settings++;
          if (fail) throw new Error("no");
          return { "heal.ask_hub": true } as never;
        },
      }),
      { changes: (l) => void lists.push(l), askHub: () => undefined },
    );
    const settle = () => new Promise((r) => setImmediate(r));
    read(true);
    for (let n = 0; n < 9; n++) read(false);
    await settle();
    expect([walks, settings, lists.length]).toEqual([2, 2, 2]);
    fail = false;
    read(false);
    await settle();
    read(false);
    await settle();
    expect([walks, settings]).toEqual([4, 3]);
    read(true);
    await settle();
    expect(settings).toBe(4);
  });
});

describe("\"diagnosing\" ends (§14.2)", () => {
  const one = { running: 1, waiting: 0 };
  const none = { running: 0, waiting: 0 };
  it("when the node counts no task, or the task wrote the record without changing what it says; a recurrence does not end it", () => {
    const i = mock().control.open()!;
    const mark = askMark(i);
    expect(stillRunning(mark, i, one)).toBe(true);
    expect(stillRunning(mark, i, { running: 0, waiting: 1 })).toBe(true);
    expect(stillRunning(mark, i, none)).toBe(false);
    const written = { ...i, last: { ...i.last, seq: i.last.seq + 1 } };
    expect(stillRunning(mark, written, one)).toBe(false);
    expect(stillRunning(mark, { ...written, count: i.count + 1 }, one)).toBe(true);
    expect(stillRunning(mark, { ...i, state: "closed" }, one)).toBe(false);
    expect(stillRunning(undefined, i, one)).toBe(false);
  });
});

describe("what a node or a clock may send", () => {
  it("a clock claim past what a date holds reads as not known", () => {
    expect(seenText(8.64e12 + 1)).toBe("time not known");
    expect(seenText(Number.MAX_SAFE_INTEGER)).toBe("time not known");
    expect(seenText(0)).not.toBe("time not known");
  });

  it("each proposals list is parsed once, however many rows ask", () => {
    const i = mock().control.open()!;
    const list = [proposal({ body: JSON.stringify({ why: "w", incident: i.id, actions: [] }) })];
    const parse = vi.spyOn(JSON, "parse");
    for (let n = 0; n < 50; n++) expect(proposalsFor({ ...i }, list)).toHaveLength(1);
    expect(parse).toHaveBeenCalledTimes(1);
  });

  it("an attempt the page cannot see says so and keeps the reach caveat; a loaded-later one offers the read", () => {
    const m = mock();
    const page = (incident_id: string | null): string =>
      view({ status: { ...m.status(), verdict: "confirm", needs_you: [{ ...item("confirm", "att-00000000000f"), incident_id }] } }, m);
    expect(page(null)).toContain("cannot show which change this is");
    expect(page(null)).toContain("It does not prove that members can still reach this hub.");
    expect(page(null)).not.toContain("Load it");
    expect(page("inc-000000000001")).toContain("Load it");
  });

  it("an expired session is not worded on the row: Explain throws it to the act's sign-in redirect", async () => {
    const gone = new ApiError({ type: "about:blank", title: "Unauthenticated", status: 401, code: "unauthenticated" });
    await expect(askAbout({ incidentTask: async () => Promise.reject(gone) }, "inc-000000000001", "explain")).rejects.toBe(gone);
  });
});

describe("the repair row's Accept is wired to the consent flow", () => {
  afterEach(() => {
    vi.doUnmock("../src/components/button");
    vi.doUnmock("../src/lib/api");
    vi.doUnmock("../src/views/messages/net/consent");
    vi.resetModules();
  });

  it("the 409's text goes to the dialog, the row renders it, and the hash is echoed", async () => {
    const warning = "This repair removes 3 stored items.";
    const hash = "2".repeat(64);
    const sent: (string | undefined)[] = [];
    let seen = "";
    const decide = async (_id: string, _d: string, h2?: string): Promise<Proposal> => {
      sent.push(h2);
      if (h2 !== hash) throw new ApiError({ type: "about:blank", title: "Consent required", status: 409, code: "consent_required", consent: { action: "heal_remove", subject: "p1", warning_text: warning, hash, addons: [] } });
      return proposal();
    };
    const attempt: Attempter = (call) =>
      runConsent(call, async (c) => {
        seen = c.warning_text;
        return true;
      });
    const clicks = new Map<unknown, () => void>();
    vi.resetModules();
    vi.doMock("../src/components/button", () => ({
      Button: (p: { children?: unknown; onClick?: () => void }) => {
        clicks.set(p.children, p.onClick!);
        return null;
      },
    }));
    vi.doMock("../src/lib/api", async (original) => ({ ...(await original<object>()), getAdapter: async () => ({ decide }), getRepairs: async () => ({}) }));
    vi.doMock("../src/views/messages/net/consent", async (original) => ({
      ...(await original<object>()),
      useConsentFlow: () => ({ dialog: h("p", null, "DIALOG-SLOT"), attempt }),
    }));
    const { NeedsSection } = await import("../src/views/settings/l9/needs");
    const page = html(h(NeedsSection, { items: [item("proposal", "p1")], proposals: [proposal()], incidents: [], onDone: () => undefined }));
    expect(page).toContain("DIALOG-SLOT");
    clicks.get("Accept, with automatic undo")!();
    await vi.waitFor(() => expect(sent).toEqual([undefined, hash]));
    expect(seen).toBe(warning);
  });
});

describe("the page is its own lazy chunk `l9`", () => {
  it("is loaded by a dynamic import and nothing imports it statically", () => {
    const root = join(__dirname, "..", "src");
    expect(readFileSync(join(root, "views", "settings", "index.tsx"), "utf8")).toContain('lazy(() => import("./l9"))');
    const statics = readdirSync(root, { recursive: true, encoding: "utf8" })
      .filter((f) => /\.tsx?$/.test(f) && !f.startsWith("views/settings/l9/"))
      .filter((f) => /^import (?!type )[^;]*?["'][^"']*(settings\/|\.\/)l9(\/[a-z]+)?["'];/m.test(readFileSync(join(root, f), "utf8")));
    expect(statics).toEqual([]);
  });
});
